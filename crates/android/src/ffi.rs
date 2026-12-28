//! Безопасные обёртки над Camera2 NDK. Каждый тип владеет своим объектом и освобождает его.

use ndk::native_window::NativeWindow;
use ndk_sys::*;
use std::collections::HashMap;
use std::ffi::{c_int, c_void, CStr, CString};
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{LazyLock, Mutex};

#[link(name = "camera2ndk")]
extern "C" {}

pub type Tag = acamera_metadata_tag;

#[derive(Debug)]
pub struct CameraError(pub &'static str, pub camera_status_t);

impl std::fmt::Display for CameraError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} ({})", self.0, self.1 .0)
    }
}

type Result<T> = std::result::Result<T, CameraError>;

fn check(what: &'static str, s: camera_status_t) -> Result<()> {
    if s == camera_status_t::ACAMERA_OK {
        Ok(())
    } else {
        Err(CameraError(what, s))
    }
}

/// Вызывает функцию NDK, возвращающую указатель через выходной параметр.
fn create<T>(what: &'static str, f: impl FnOnce(*mut *mut T) -> camera_status_t) -> Result<NonNull<T>> {
    let mut p = ptr::null_mut();
    check(what, f(&mut p))?;
    NonNull::new(p).ok_or(CameraError(what, camera_status_t::ACAMERA_ERROR_UNKNOWN))
}

/// Камера отключена системой (`None`) или сообщила об ошибке (`Some(код)`).
pub struct DeviceLost {
    pub session: usize,
    pub error: Option<i32>,
}

/// Получатели событий камеры. В NDK передаётся не указатель, а номер сессии, поэтому
/// запоздалый обратный вызов не может обратиться к освобождённой памяти.
static LISTENERS: LazyLock<Mutex<HashMap<usize, Sender<DeviceLost>>>> = LazyLock::new(Default::default);

fn notify(context: *mut c_void, error: Option<i32>) {
    let session = context as usize;
    if let Some(tx) = LISTENERS.lock().unwrap().get(&session) {
        let _ = tx.send(DeviceLost { session, error });
    }
}

unsafe extern "C" fn on_disconnected(context: *mut c_void, _: *mut ACameraDevice) {
    notify(context, None);
}

unsafe extern "C" fn on_error(context: *mut c_void, _: *mut ACameraDevice, error: c_int) {
    notify(context, Some(error));
}

/// Что камера выбрала для последнего кадра: выдержка (нс), ISO и расстояние фокуса (биты f32).
/// Камера всегда одна, поэтому хватает общих значений.
static LAST_SHUTTER: AtomicI64 = AtomicI64::new(0);
static LAST_ISO: AtomicI32 = AtomicI32::new(0);
static LAST_FOCUS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, Default)]
pub struct Measured {
    pub shutter_ns: Option<i64>,
    pub iso: Option<i32>,
    pub focus: f32,
}

pub fn measured() -> Measured {
    Measured {
        shutter_ns: Some(LAST_SHUTTER.load(Ordering::Relaxed)).filter(|v| *v > 0),
        iso: Some(LAST_ISO.load(Ordering::Relaxed)).filter(|v| *v > 0),
        focus: f32::from_bits(LAST_FOCUS.load(Ordering::Relaxed)),
    }
}

pub fn forget_measured() {
    LAST_SHUTTER.store(0, Ordering::Relaxed);
    LAST_ISO.store(0, Ordering::Relaxed);
    LAST_FOCUS.store(0, Ordering::Relaxed);
}

unsafe extern "C" fn on_captured(
    _: *mut c_void,
    _: *mut ACameraCaptureSession,
    _: *mut ACaptureRequest,
    result: *const ACameraMetadata,
) {
    let Some(result) = NonNull::new(result.cast_mut()) else { return };
    // SAFETY: результат принадлежит NDK и действителен до выхода из функции, освобождать его нельзя.
    let m = ManuallyDrop::new(Metadata(result));
    if let Some(&v) = m.i64s(Tag::ACAMERA_SENSOR_EXPOSURE_TIME).first() {
        LAST_SHUTTER.store(v, Ordering::Relaxed);
    }
    if let Some(&v) = m.i32s(Tag::ACAMERA_SENSOR_SENSITIVITY).first() {
        LAST_ISO.store(v, Ordering::Relaxed);
    }
    if let Some(&v) = m.f32s(Tag::ACAMERA_LENS_FOCUS_DISTANCE).first() {
        LAST_FOCUS.store(v.to_bits(), Ordering::Relaxed);
    }
}

unsafe extern "C" fn on_session_state(_: *mut c_void, _: *mut ACameraCaptureSession) {}

pub struct Manager(NonNull<ACameraManager>);

impl Manager {
    pub fn new() -> Option<Self> {
        // SAFETY: без предусловий.
        NonNull::new(unsafe { ACameraManager_create() }).map(Self)
    }

    pub fn camera_ids(&self) -> Vec<CString> {
        // SAFETY: список действителен до deleteCameraIdList, строки копируются.
        unsafe {
            let Ok(list) = create("getCameraIdList", |p| ACameraManager_getCameraIdList(self.0.as_ptr(), p))
            else {
                return Vec::new();
            };
            let l = list.as_ref();
            let ids =
                (0..l.numCameras as usize).map(|i| CStr::from_ptr(*l.cameraIds.add(i)).to_owned()).collect();
            ACameraManager_deleteCameraIdList(list.as_ptr());
            ids
        }
    }

    pub fn characteristics(&self, id: &CStr) -> Result<Metadata> {
        // SAFETY: id — корректная строка; результат освобождает Metadata.
        create("getCameraCharacteristics", |p| unsafe {
            ACameraManager_getCameraCharacteristics(self.0.as_ptr(), id.as_ptr(), p)
        })
        .map(Metadata)
    }

    /// Открывает камеру. `session` — уникальный номер для событий [`DeviceLost`].
    pub fn open(&self, id: &CStr, session: usize, tx: Sender<DeviceLost>) -> Result<Device> {
        LISTENERS.lock().unwrap().insert(session, tx);
        let listener = Listener(session);
        let mut callbacks = ACameraDevice_StateCallbacks {
            context: session as *mut c_void,
            onDisconnected: Some(on_disconnected),
            onError: Some(on_error),
        };
        // SAFETY: NDK копирует структуру обратных вызовов.
        let ptr = create("openCamera", |p| unsafe {
            ACameraManager_openCamera(self.0.as_ptr(), id.as_ptr(), &mut callbacks, p)
        })?;
        Ok(Device { ptr, _listener: listener })
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        unsafe { ACameraManager_delete(self.0.as_ptr()) }
    }
}

struct Listener(usize);

impl Drop for Listener {
    fn drop(&mut self) {
        LISTENERS.lock().unwrap().remove(&self.0);
    }
}

pub struct Metadata(NonNull<ACameraMetadata>);

impl Metadata {
    /// Значения тега; пустой срез, если тега нет или у него другой тип.
    fn get<T>(&self, tag: Tag, kind: u32, data: impl Fn(&ACameraMetadata_const_entry) -> *const T) -> &[T] {
        // SAFETY: данные принадлежат self и живут столько же; тип элементов проверен.
        unsafe {
            let mut e: ACameraMetadata_const_entry = std::mem::zeroed();
            let s = ACameraMetadata_getConstEntry(self.0.as_ptr(), tag.0, &mut e);
            if s != camera_status_t::ACAMERA_OK || e.count == 0 || e.type_ as u32 != kind {
                return &[];
            }
            std::slice::from_raw_parts(data(&e), e.count as usize)
        }
    }

    pub fn u8s(&self, tag: Tag) -> &[u8] {
        self.get(tag, 0, |e| unsafe { e.data.u8_ })
    }
    pub fn i32s(&self, tag: Tag) -> &[i32] {
        self.get(tag, 1, |e| unsafe { e.data.i32_ })
    }
    pub fn f32s(&self, tag: Tag) -> &[f32] {
        self.get(tag, 2, |e| unsafe { e.data.f })
    }
    pub fn i64s(&self, tag: Tag) -> &[i64] {
        self.get(tag, 3, |e| unsafe { e.data.i64_ })
    }
    pub fn rational(&self, tag: Tag) -> Option<f64> {
        let r = self.get(tag, 5, |e| unsafe { e.data.r }).first()?;
        (r.denominator != 0).then(|| r.numerator as f64 / r.denominator as f64)
    }
}

impl Drop for Metadata {
    fn drop(&mut self) {
        unsafe { ACameraMetadata_free(self.0.as_ptr()) }
    }
}

pub struct Device {
    ptr: NonNull<ACameraDevice>,
    _listener: Listener,
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { ACameraDevice_close(self.ptr.as_ptr()) };
    }
}

macro_rules! owned {
    ($name:ident, $t:ty, $free:path) => {
        struct $name(NonNull<$t>);
        impl Drop for $name {
            fn drop(&mut self) {
                // SAFETY: указатель получен от парной функции создания.
                unsafe { $free(self.0.as_ptr()) }
            }
        }
    };
}
owned!(CaptureSession, ACameraCaptureSession, ACameraCaptureSession_close);
owned!(Request, ACaptureRequest, ACaptureRequest_free);
owned!(Target, ACameraOutputTarget, ACameraOutputTarget_free);
owned!(Container, ACaptureSessionOutputContainer, ACaptureSessionOutputContainer_free);
owned!(Output, ACaptureSessionOutput, ACaptureSessionOutput_free);

#[derive(Clone, Copy, Debug)]
pub struct Sensor {
    pub iso: i32,
    pub shutter_ns: i64,
    pub frame_ns: i64,
}

/// Открытая камера, снимающая в одну поверхность. Порядок полей — порядок освобождения.
pub struct Capture {
    session: Option<CaptureSession>,
    request: Request,
    _target: Target,
    _container: Container,
    _output: Output,
    device: Device,
    window: NativeWindow,
}

impl Capture {
    pub fn new(device: Device, window: NativeWindow) -> Result<Self> {
        let win = window.ptr().as_ptr();
        // SAFETY: все объекты живут в Capture до закрытия сессии и устройства.
        unsafe {
            let output = Output(create("output", |p| ACaptureSessionOutput_create(win, p))?);
            let container = Container(create("container", |p| ACaptureSessionOutputContainer_create(p))?);
            check("container", ACaptureSessionOutputContainer_add(container.0.as_ptr(), output.0.as_ptr()))?;
            let target = Target(create("target", |p| ACameraOutputTarget_create(win, p))?);
            let request = Request(create("request", |p| {
                ACameraDevice_createCaptureRequest(
                    device.ptr.as_ptr(),
                    ACameraDevice_request_template::TEMPLATE_RECORD,
                    p,
                )
            })?);
            check("target", ACaptureRequest_addTarget(request.0.as_ptr(), target.0.as_ptr()))?;
            Ok(Self {
                session: None,
                request,
                _target: target,
                _container: container,
                _output: output,
                device,
                window,
            })
        }
    }

    pub fn set_u8(&mut self, tag: Tag, v: u32) -> Result<()> {
        let v = v as u8;
        // SAFETY: данные копируются в запрос (здесь и ниже).
        check("setEntry", unsafe { ACaptureRequest_setEntry_u8(self.request.0.as_ptr(), tag.0, 1, &v) })
    }
    pub fn set_i32s(&mut self, tag: Tag, v: &[i32]) -> Result<()> {
        check("setEntry", unsafe {
            ACaptureRequest_setEntry_i32(self.request.0.as_ptr(), tag.0, v.len() as u32, v.as_ptr())
        })
    }
    pub fn set_i64(&mut self, tag: Tag, v: i64) -> Result<()> {
        check("setEntry", unsafe { ACaptureRequest_setEntry_i64(self.request.0.as_ptr(), tag.0, 1, &v) })
    }
    pub fn set_f32(&mut self, tag: Tag, v: f32) -> Result<()> {
        check("setEntry", unsafe { ACaptureRequest_setEntry_float(self.request.0.as_ptr(), tag.0, 1, &v) })
    }

    /// Выдержка, ISO и длительность кадра, которые сейчас записаны в запросе.
    pub fn sensor(&self) -> Option<Sensor> {
        let entry = |tag: Tag, kind: u32| {
            // SAFETY: запрос жив, данные читаются сразу; тип и количество проверены.
            unsafe {
                let mut e: ACameraMetadata_const_entry = std::mem::zeroed();
                let s = ACaptureRequest_getConstEntry(self.request.0.as_ptr(), tag.0, &mut e);
                (s == camera_status_t::ACAMERA_OK && e.count > 0 && e.type_ as u32 == kind).then_some(e)
            }
        };
        let i64_ = |tag| entry(tag, 3).map(|e| unsafe { *e.data.i64_ });
        Some(Sensor {
            iso: entry(Tag::ACAMERA_SENSOR_SENSITIVITY, 1).map(|e| unsafe { *e.data.i32_ })?,
            shutter_ns: i64_(Tag::ACAMERA_SENSOR_EXPOSURE_TIME)?,
            frame_ns: i64_(Tag::ACAMERA_SENSOR_FRAME_DURATION)?,
        })
    }

    pub fn set_sensor(&mut self, s: Sensor) -> Result<()> {
        self.set_i32s(Tag::ACAMERA_SENSOR_SENSITIVITY, &[s.iso])?;
        self.set_i64(Tag::ACAMERA_SENSOR_EXPOSURE_TIME, s.shutter_ns)?;
        self.set_i64(Tag::ACAMERA_SENSOR_FRAME_DURATION, s.frame_ns)
    }

    /// Создаёт сессию и запускает повторяющийся запрос.
    pub fn start(&mut self) -> Result<()> {
        let callbacks = ACameraCaptureSession_stateCallbacks {
            context: ptr::null_mut(),
            onClosed: Some(on_session_state),
            onReady: Some(on_session_state),
            onActive: Some(on_session_state),
        };
        // SAFETY: NDK копирует структуру обратных вызовов.
        let s = create("createCaptureSession", |p| unsafe {
            ACameraDevice_createCaptureSession(
                self.device.ptr.as_ptr(),
                self._container.0.as_ptr(),
                &callbacks,
                p,
            )
        })?;
        self.session = Some(CaptureSession(s));
        self.apply()
    }

    /// Применяет изменения запроса ко всем следующим кадрам.
    pub fn apply(&mut self) -> Result<()> {
        let mut callbacks = ACameraCaptureSession_captureCallbacks {
            context: ptr::null_mut(),
            onCaptureStarted: None,
            onCaptureProgressed: None,
            onCaptureCompleted: Some(on_captured),
            onCaptureFailed: None,
            onCaptureSequenceCompleted: None,
            onCaptureSequenceAborted: None,
            onCaptureBufferLost: None,
        };
        // SAFETY: NDK копирует структуру обратных вызовов.
        self.submit("setRepeatingRequest", |s, r| unsafe {
            ACameraCaptureSession_setRepeatingRequest(s, &mut callbacks, 1, r, ptr::null_mut())
        })
    }

    /// Применяет текущий запрос к одному кадру (триггер автофокуса).
    pub fn capture_once(&mut self) -> Result<()> {
        self.submit("capture", |s, r| unsafe {
            ACameraCaptureSession_capture(s, ptr::null_mut(), 1, r, ptr::null_mut())
        })
    }

    fn submit(
        &mut self,
        what: &'static str,
        f: impl FnOnce(*mut ACameraCaptureSession, *mut *mut ACaptureRequest) -> camera_status_t,
    ) -> Result<()> {
        let Some(s) = &self.session else {
            return Err(CameraError(what, camera_status_t::ACAMERA_ERROR_SESSION_CLOSED));
        };
        let mut r = self.request.0.as_ptr();
        check(what, f(s.0.as_ptr(), &mut r))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        log::debug!("closing camera, window {:?}", self.window.ptr());
    }
}
