//! Выходной пин: согласование формата, соединение и поток доставки кадров.
//!
//! Блокировка никогда не удерживается во время вызовов чужих COM-объектов:
//! приёмник вправе тут же обратиться к нам обратно.

use crate::enums::EnumMediaTypes;
use crate::format::{fixed_name, task_string, Format, FORMATS, FRAME_DURATION};
use crate::reader::FrameReader;
use crate::{Alive, PIN_NAME};
use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AMPROPSETID_Pin, CLSID_MemoryAllocator, FORMAT_VideoInfo, AM_MEDIA_TYPE, PIN_CATEGORY_CAPTURE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows_core::{implement, IUnknownImpl, Interface, OutRef, Ref, Result, Weak, GUID, HRESULT, PWSTR};

const SUPPORT_GET: u32 = 1;
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct Connection {
    peer: IPin,
    input: IMemInputPin,
    allocator: IMemAllocator,
}

struct Stream {
    stop: Sender<()>,
    thread: JoinHandle<()>,
    allocator: IMemAllocator,
}

struct State {
    format: Format,
    connection: Option<Connection>,
    stream: Option<Stream>,
}

#[implement(IPin, IAMStreamConfig, IKsPropertySet, Agile = false)]
pub struct Pin {
    /// Слабая ссылка: фильтр владеет пином, а приложение может удержать пин дольше фильтра.
    filter: OnceLock<Weak<IBaseFilter>>,
    state: Mutex<State>,
    _alive: Alive,
}

impl Pin {
    pub fn new() -> Self {
        Self {
            filter: OnceLock::new(),
            state: Mutex::new(State { format: FORMATS[0], connection: None, stream: None }),
            _alive: Alive::new(),
        }
    }

    pub fn set_filter(&self, filter: &IBaseFilter) -> Result<()> {
        let _ = self.filter.set(filter.downgrade()?);
        Ok(())
    }

    pub fn start_streaming(&self) {
        let mut state = self.state.lock().unwrap();
        let (Some(conn), None) = (state.connection.clone(), &state.stream) else { return };
        let (stop, stopped) = mpsc::channel();
        let allocator = conn.allocator.clone();
        let format = state.format;
        // SAFETY: IMemInputPin и IMemAllocator по правилам DirectShow вызываются из любого потока.
        struct Shared(Connection);
        unsafe impl Send for Shared {}
        let shared = Shared(conn);
        let alive = Alive::new();
        let thread = std::thread::Builder::new().name("wificam-stream".into()).spawn(move || {
            let _alive = alive;
            let shared = shared;
            deliver(&shared.0, format, &stopped);
        });
        if let Ok(thread) = thread {
            state.stream = Some(Stream { stop, thread, allocator });
        }
    }

    pub fn stop_streaming(&self) {
        let Some(stream) = self.state.lock().unwrap().stream.take() else { return };
        drop(stream.stop);
        // Decommit будит поток, ожидающий свободный буфер.
        // SAFETY: аллокатор удерживается структурой Stream.
        unsafe {
            let _ = stream.allocator.Decommit();
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !stream.thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        // Завис внутри приёмника — отпускаем: поток владеет всем, что использует.
        if stream.thread.is_finished() {
            let _ = stream.thread.join();
        }
    }

    fn format(&self) -> Format {
        self.state.lock().unwrap().format
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        self.stop_streaming();
    }
}

/// Цикл доставки: 30 к/с, пока не закрыт канал остановки.
fn deliver(conn: &Connection, format: Format, stopped: &mpsc::Receiver<()>) {
    let period = Duration::from_nanos(FRAME_DURATION as u64 * 100);
    let mut reader = FrameReader::default();
    let mut media_time = 0;
    let mut next = Instant::now();
    // SAFETY: интерфейсы живы, пока жив conn.
    unsafe {
        let _ = conn.allocator.Commit();
    }
    loop {
        if let Some(sample) = get_buffer(&conn.allocator) {
            // Ошибка приёмника (остановка, сброс) не завершает поток: граф остановит его сам.
            let _ = send_frame(&conn.input, &sample, &mut reader, format, media_time);
        }
        media_time += FRAME_DURATION;

        next += period;
        let now = Instant::now();
        if next < now {
            next = now;
        }
        match stopped.recv_timeout(next - now) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
}

fn get_buffer(allocator: &IMemAllocator) -> Option<IMediaSample> {
    let mut sample = None;
    // SAFETY: sample — корректный выходной параметр.
    unsafe { allocator.GetBuffer(&mut sample, None, None, 0).ok()? };
    sample
}

fn send_frame(
    input: &IMemInputPin,
    sample: &IMediaSample,
    reader: &mut FrameReader,
    format: Format,
    start: i64,
) -> Result<()> {
    let len = format.bytes();
    // SAFETY: буфер образца не меньше GetSize() байт, размер проверен до создания среза.
    unsafe {
        let ptr = sample.GetPointer()?;
        if ptr.is_null() || (sample.GetSize() as usize) < len {
            return Err(VFW_E_BUFFER_OVERFLOW.into());
        }
        reader.fill(std::slice::from_raw_parts_mut(ptr, len), format);
        sample.SetActualDataLength(len as i32)?;
        sample.SetTime(Some(&start), Some(&(start + FRAME_DURATION)))?;
        sample.SetSyncPoint(true)?;
        sample.SetDiscontinuity(false)?;
        sample.SetPreroll(false)?;
        input.Receive(sample)
    }
}

/// Аллокатор приёмника, а если он его не даёт — стандартный из quartz.dll.
fn negotiate_allocator(input: &IMemInputPin, format: Format) -> Result<IMemAllocator> {
    // SAFETY: обычные вызовы COM с локальными структурами.
    unsafe {
        let allocator = match input.GetAllocator() {
            Ok(a) => a,
            Err(_) => CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)?,
        };
        let mut props = allocator.GetProperties().unwrap_or_default();
        props.cbBuffer = format.bytes() as i32;
        if props.cBuffers < 2 {
            props.cBuffers = 4;
        }
        props.cbAlign = props.cbAlign.max(1);
        let _ = allocator.SetProperties(&props);
        allocator.Commit()?;
        // Версия 1.x уведомляла приёмник только о собственном аллокаторе, поэтому
        // отказ здесь не считается ошибкой соединения.
        let _ = input.NotifyAllocator(&allocator, false);
        Ok(allocator)
    }
}

impl IPin_Impl for Pin_Impl {
    fn Connect(&self, peer: Ref<IPin>, mt: *const AM_MEDIA_TYPE) -> Result<()> {
        let peer = peer.ok()?.clone();
        let current = {
            let state = self.state.lock().unwrap();
            if state.connection.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
            state.format
        };
        // SAFETY: mt — null или корректный тип от вызывающего; наш mt освобождается ниже.
        unsafe {
            if peer.QueryDirection().ok() != Some(PINDIR_INPUT) {
                return Err(VFW_E_INVALID_DIRECTION.into());
            }
            let format =
                if mt.is_null() { current } else { Format::matching(mt).ok_or(VFW_E_TYPE_NOT_ACCEPTED)? };
            let own: IPin = self.to_object().to_interface();
            let offered = format.media_type()?;
            let accepted = peer.ReceiveConnection(&own, &offered);
            CoTaskMemFree(Some(offered.pbFormat.cast()));
            accepted?;

            let connection = peer.cast::<IMemInputPin>().and_then(|input| {
                let allocator = negotiate_allocator(&input, format)?;
                Ok(Connection { peer: peer.clone(), input, allocator })
            });
            match connection {
                Ok(c) => {
                    let mut state = self.state.lock().unwrap();
                    state.connection = Some(c);
                    state.format = format;
                    Ok(())
                }
                Err(e) => {
                    let _ = peer.Disconnect();
                    Err(e)
                }
            }
        }
    }

    fn ReceiveConnection(&self, _: Ref<IPin>, _: *const AM_MEDIA_TYPE) -> Result<()> {
        Err(VFW_E_INVALID_DIRECTION.into())
    }

    fn Disconnect(&self) -> Result<()> {
        self.stop_streaming();
        let old = self.state.lock().unwrap().connection.take();
        if let Some(c) = old {
            // SAFETY: интерфейсы живы, пока жив c.
            unsafe {
                let _ = c.allocator.Decommit();
                let _ = c.peer.Disconnect();
            }
        }
        Ok(())
    }

    fn ConnectedTo(&self) -> Result<IPin> {
        let state = self.state.lock().unwrap();
        state.connection.as_ref().map(|c| c.peer.clone()).ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }

    fn ConnectionMediaType(&self, out: *mut AM_MEDIA_TYPE) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        let format = {
            let state = self.state.lock().unwrap();
            state.connection.as_ref().map(|_| state.format)
        };
        // SAFETY: write не освобождает прежнее содержимое буфера вызывающего.
        unsafe {
            match format {
                Some(f) => out.write(f.media_type()?),
                None => {
                    out.write(Default::default());
                    return Err(VFW_E_NOT_CONNECTED.into());
                }
            }
        }
        Ok(())
    }

    fn QueryPinInfo(&self, info: *mut PIN_INFO) -> Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let filter = self.filter.get().and_then(|w| w.upgrade());
        // SAFETY: info проверен; ссылка на фильтр переходит вызывающему.
        unsafe {
            info.write(PIN_INFO {
                pFilter: ManuallyDrop::new(filter),
                dir: PINDIR_OUTPUT,
                achName: fixed_name(PIN_NAME),
            });
        }
        Ok(())
    }

    fn QueryDirection(&self) -> Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }

    fn QueryId(&self) -> Result<PWSTR> {
        task_string(PIN_NAME)
    }

    fn QueryAccept(&self, mt: *const AM_MEDIA_TYPE) -> HRESULT {
        // SAFETY: указатель от COM: null либо корректный тип.
        if unsafe { Format::matching(mt) }.is_some() {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn EnumMediaTypes(&self) -> Result<IEnumMediaTypes> {
        Ok(EnumMediaTypes::create(self.format()))
    }

    fn QueryInternalConnections(&self, _: OutRef<IPin>, count: *mut u32) -> Result<()> {
        // SAFETY: необязательный выходной параметр.
        unsafe {
            if let Some(count) = count.as_mut() {
                *count = 0;
            }
        }
        Ok(())
    }

    fn EndOfStream(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }
    fn BeginFlush(&self) -> Result<()> {
        Ok(())
    }
    fn EndFlush(&self) -> Result<()> {
        Ok(())
    }
    fn NewSegment(&self, _: i64, _: i64, _: f64) -> Result<()> {
        Ok(())
    }
}

impl IAMStreamConfig_Impl for Pin_Impl {
    fn SetFormat(&self, mt: *const AM_MEDIA_TYPE) -> Result<()> {
        // SAFETY: указатель от COM: null либо корректный тип.
        let format = unsafe { Format::matching(mt) }.ok_or(VFW_E_TYPE_NOT_ACCEPTED)?;
        let mut state = self.state.lock().unwrap();
        // Буферы уже согласованы: при живом соединении сменить формат нельзя.
        if state.connection.is_some() && state.format != format {
            return Err(VFW_E_ALREADY_CONNECTED.into());
        }
        state.format = format;
        Ok(())
    }

    fn GetFormat(&self) -> Result<*mut AM_MEDIA_TYPE> {
        self.format().alloc_media_type()
    }

    fn GetNumberOfCapabilities(&self, count: *mut i32, size: *mut i32) -> Result<()> {
        if count.is_null() || size.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: указатели проверены.
        unsafe {
            *count = FORMATS.len() as i32;
            *size = size_of::<VIDEO_STREAM_CONFIG_CAPS>() as i32;
        }
        Ok(())
    }

    fn GetStreamCaps(&self, index: i32, mt: *mut *mut AM_MEDIA_TYPE, caps: *mut u8) -> Result<()> {
        if mt.is_null() || caps.is_null() {
            return Err(E_POINTER.into());
        }
        let format = usize::try_from(index).ok().and_then(|i| FORMATS.get(i)).ok_or(S_FALSE)?;
        let size = SIZE { cx: format.width, cy: format.height };
        let bits_per_second = format.bytes() as i64 * 30 * 8;
        let clamp = |v: i64| v.min(i32::MAX as i64) as i32;
        // SAFETY: вызывающий выделил буфер размера из GetNumberOfCapabilities.
        unsafe {
            *mt = format.alloc_media_type()?;
            caps.cast::<VIDEO_STREAM_CONFIG_CAPS>().write_unaligned(VIDEO_STREAM_CONFIG_CAPS {
                guid: FORMAT_VideoInfo,
                InputSize: size,
                MinCroppingSize: size,
                MaxCroppingSize: size,
                CropGranularityX: 1,
                CropGranularityY: 1,
                CropAlignX: 1,
                CropAlignY: 1,
                MinOutputSize: size,
                MaxOutputSize: size,
                OutputGranularityX: 1,
                OutputGranularityY: 1,
                MinFrameInterval: FRAME_DURATION,
                MaxFrameInterval: FRAME_DURATION,
                MinBitsPerSecond: clamp(bits_per_second / 2),
                MaxBitsPerSecond: clamp(bits_per_second * 2),
                ..Default::default()
            });
        }
        Ok(())
    }
}

/// Нужен ffmpeg и другим приложениям, чтобы опознать пин как видеозахват.
impl IKsPropertySet_Impl for Pin_Impl {
    fn Set(&self, _: *const GUID, _: u32, _: *const c_void, _: u32, _: *const c_void, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Get(
        &self,
        set: *const GUID,
        id: u32,
        _: *const c_void,
        _: u32,
        data: *mut c_void,
        len: u32,
        returned: *mut u32,
    ) -> Result<()> {
        check_property(set, id)?;
        let size = size_of::<GUID>() as u32;
        // SAFETY: длина буфера проверяется перед записью.
        unsafe {
            if let Some(returned) = returned.as_mut() {
                *returned = size;
            }
            if data.is_null() {
                return Ok(());
            }
            if len < size {
                return Err(E_UNEXPECTED.into());
            }
            data.cast::<GUID>().write_unaligned(PIN_CATEGORY_CAPTURE);
        }
        Ok(())
    }

    fn QuerySupported(&self, set: *const GUID, id: u32) -> Result<u32> {
        check_property(set, id)?;
        Ok(SUPPORT_GET)
    }
}

fn check_property(set: *const GUID, id: u32) -> Result<()> {
    // SAFETY: указатель от COM, null проверяется.
    if unsafe { set.as_ref() } != Some(&AMPROPSETID_Pin) {
        return Err(E_PROP_SET_UNSUPPORTED.into());
    }
    if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
        return Err(E_PROP_ID_UNSUPPORTED.into());
    }
    Ok(())
}
