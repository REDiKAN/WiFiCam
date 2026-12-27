//! Проверка в настоящем графе DirectShow (работает и под Wine).

use crate::format::{Format, Pixel, FORMATS};
use crate::{filter, FILTER_NAME, PIN_NAME};
use std::ffi::c_void;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};
use wificam_core::shm::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, S_OK};
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::KernelStreaming::IKsPropertySet;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Variant::VARIANT;
use windows_core::{
    implement, interface, w, IUnknown, IUnknown_Vtbl, Interface, Result, GUID, HRESULT, HSTRING,
};

const SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

#[interface("6b652fff-11fe-4fce-92ad-0266b5d7c78f")]
unsafe trait ISampleGrabber: IUnknown {
    fn SetOneShot(&self, on: i32) -> HRESULT;
    fn SetMediaType(&self, mt: *const AM_MEDIA_TYPE) -> HRESULT;
    fn GetConnectedMediaType(&self, mt: *mut AM_MEDIA_TYPE) -> HRESULT;
    fn SetBufferSamples(&self, on: i32) -> HRESULT;
    fn GetCurrentBuffer(&self, size: *mut i32, buffer: *mut i32) -> HRESULT;
    fn GetCurrentSample(&self, sample: *mut *mut c_void) -> HRESULT;
    fn SetCallback(&self, callback: Option<ISampleGrabberCB>, method: i32) -> HRESULT;
}

#[interface("0579154a-2b53-4994-b0d0-e773148eff85")]
unsafe trait ISampleGrabberCB: IUnknown {
    fn SampleCB(&self, time: f64, sample: *mut c_void) -> HRESULT;
    fn BufferCB(&self, time: f64, buffer: *const u8, len: i32) -> HRESULT;
}

#[implement(ISampleGrabberCB)]
struct Receiver(mpsc::Sender<Vec<u8>>);

impl ISampleGrabberCB_Impl for Receiver_Impl {
    unsafe fn SampleCB(&self, _: f64, _: *mut c_void) -> HRESULT {
        S_OK
    }
    unsafe fn BufferCB(&self, _: f64, buffer: *const u8, len: i32) -> HRESULT {
        let _ = self.0.send(std::slice::from_raw_parts(buffer, len as usize).to_vec());
        S_OK
    }
}

/// Разделяемая память одна на процесс, поэтому тесты с ней идут по очереди.
static SHARED: Mutex<()> = Mutex::new(());

/// Приложение-источник: кадр, где яркость растёт слева направо, U = 90, V = 160.
struct Source(HANDLE, MEMORY_MAPPED_VIEW_ADDRESS);

impl Source {
    fn new(w: usize, h: usize) -> Self {
        unsafe {
            let map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                MAP_SIZE as u32,
                &HSTRING::from(MAP_NAME),
            )
            .unwrap();
            let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, MAP_SIZE);
            let mut frame: Vec<u8> = (0..w * h).map(|i| luma(i % w, w)).collect();
            frame.extend([90, 160].repeat(w * h / 4));
            let header = view.Value.cast::<FrameHeader>();
            header.write(FrameHeader {
                seq: 2,
                width: w as i32,
                height: h as i32,
                active: 1,
                reserved: 0,
                timestamp_us: 0,
            });
            header.cast::<u8>().add(HEADER_SIZE).copy_from(frame.as_ptr(), frame.len());
            Self(map, view)
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            (*self.1.Value.cast::<FrameHeader>()).active = 0;
            let _ = UnmapViewOfFile(self.1);
            let _ = CloseHandle(self.0);
        }
    }
}

fn luma(x: usize, w: usize) -> u8 {
    (20 + x * 200 / w) as u8
}

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn pin(f: &IBaseFilter, direction: PIN_DIRECTION) -> IPin {
    unsafe {
        let list = f.EnumPins().unwrap();
        let mut item = [None];
        while list.Next(&mut item, None) == S_OK {
            let pin: IPin = item[0].take().unwrap();
            if pin.QueryDirection() == Ok(direction) {
                return pin;
            }
        }
    }
    panic!("no such pin");
}

/// Прогоняет граф «камера → SampleGrabber → пустой приёмник» и возвращает последний кадр.
fn capture(camera: &IBaseFilter, format: Format) -> Result<Vec<u8>> {
    unsafe {
        let graph: IGraphBuilder = CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER)?;
        let grabber: IBaseFilter = CoCreateInstance(&SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER)?;
        let sink: IBaseFilter = CoCreateInstance(&NULL_RENDERER, None, CLSCTX_INPROC_SERVER)?;
        graph.AddFilter(camera, w!("camera"))?;
        graph.AddFilter(&grabber, w!("grabber"))?;
        graph.AddFilter(&sink, w!("sink"))?;
        let samples: ISampleGrabber = grabber.cast()?;
        let (tx, rx) = mpsc::channel();
        samples.SetCallback(Some(Receiver(tx).into()), 1).ok()?;

        let out = pin(camera, PINDIR_OUTPUT);
        let mt = format.media_type()?;
        out.cast::<IAMStreamConfig>()?.SetFormat(&mt)?;
        let (input, output) = (pin(&grabber, PINDIR_INPUT), pin(&grabber, PINDIR_OUTPUT));
        graph.ConnectDirect(&out, &input, Some(&mt))?;
        graph.ConnectDirect(&output, &pin(&sink, PINDIR_INPUT), None)?;

        let control: IMediaControl = graph.cast()?;
        control.Run()?;
        let started = Instant::now();
        let frames: Vec<_> =
            (0..10).map(|_| rx.recv_timeout(Duration::from_secs(5)).expect("frame")).collect();
        let elapsed = started.elapsed();
        assert!(elapsed > Duration::from_millis(250), "слишком быстро: {elapsed:?}");
        control.Stop()?;
        graph.Disconnect(&out)?;
        assert!(out.ConnectedTo().is_err_and(|e| e.code() == VFW_E_NOT_CONNECTED));
        graph.RemoveFilter(camera)?;
        Ok(frames.into_iter().last().unwrap())
    }
}

fn check(data: &[u8], f: Format) {
    let (w, h) = (f.width as usize, f.height as usize);
    assert_eq!(data.len(), f.bytes(), "{f:?}");
    let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
    let x = w / 4 * 3;
    let row = h / 2;
    let (y, u, v) = match f.pixel {
        Pixel::Nv12 => (data[row * w + x], data[w * h], data[w * h + 1]),
        Pixel::I420 => (data[row * w + x], data[w * h], data[w * h * 5 / 4]),
        Pixel::Yuy2 => (data[(row * w + x) * 2], data[1], data[3]),
    };
    assert!(near(y, luma(x, w)) && near(u, 90) && near(v, 160), "{f:?}: {y} {u} {v}");
}

#[test]
fn every_format_in_graph() {
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    com();
    let _source = Source::new(1920, 1080);
    for f in FORMATS {
        check(&capture(&filter::create().unwrap(), f).unwrap(), f);
    }
}

#[test]
fn black_without_source() {
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    com();
    let data = capture(&filter::create().unwrap(), FORMATS[1]).unwrap();
    let luma = 1280 * 720;
    assert!(data[..luma].iter().all(|&b| b == 16) && data[luma..].iter().all(|&b| b == 128));
}

#[test]
fn pin_and_filter_interfaces() {
    com();
    unsafe {
        let f = filter::create().unwrap();
        assert!(f.FindPin(w!("Output")).is_ok() && f.FindPin(w!("Input")).is_err());
        let pin = self::pin(&f, PINDIR_OUTPUT);
        assert!(f.cast::<IMediaFilter>().is_ok() && f.cast::<IPersist>().is_ok());

        let mut info = PIN_INFO::default();
        pin.QueryPinInfo(&mut info).unwrap();
        assert_eq!(std::mem::ManuallyDrop::take(&mut info.pFilter).as_ref(), Some(&f));
        assert!(String::from_utf16_lossy(&info.achName).starts_with(PIN_NAME));

        let config: IAMStreamConfig = pin.cast().unwrap();
        let (mut count, mut size) = (0, 0);
        config.GetNumberOfCapabilities(&mut count, &mut size).unwrap();
        assert_eq!((count, size as usize), (6, size_of::<VIDEO_STREAM_CONFIG_CAPS>()));
        for (i, f) in FORMATS.iter().enumerate() {
            let mut mt = std::ptr::null_mut();
            let mut caps = VIDEO_STREAM_CONFIG_CAPS::default();
            config.GetStreamCaps(i as i32, &mut mt, (&raw mut caps).cast()).unwrap();
            assert_eq!(Format::matching(mt), Some(*f));
            assert_eq!(caps.MaxOutputSize.cx, f.width);
            CoTaskMemFree(Some((*mt).pbFormat.cast()));
            CoTaskMemFree(Some(mt.cast()));
        }

        let props: IKsPropertySet = pin.cast().unwrap();
        let (mut category, mut len) = (GUID::zeroed(), 0);
        props
            .Get(
                &AMPROPSETID_Pin,
                AMPROPERTY_PIN_CATEGORY.0 as u32,
                std::ptr::null(),
                0,
                (&raw mut category).cast::<c_void>(),
                size_of::<GUID>() as u32,
                &mut len,
            )
            .unwrap();
        assert_eq!((category, len), (PIN_CATEGORY_CAPTURE, 16));

        // пин, переживший фильтр, остаётся безопасным
        drop(f);
        pin.QueryPinInfo(&mut info).unwrap();
        assert!(info.pFilter.is_none());
    }
}

/// Находит камеру так же, как Discord: по имени в списке устройств видеозахвата.
#[test]
#[ignore = "сначала зарегистрируйте DLL: regsvr32 WiFiCamVirtualCam.dll"]
fn registered_camera() {
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    com();
    let _source = Source::new(1280, 720);
    unsafe {
        let devices: ICreateDevEnum =
            CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER).unwrap();
        let mut list = None;
        devices.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut list, 0).unwrap();
        let list = list.expect("no video devices");
        let mut item = [None];
        while list.Next(&mut item, None) == S_OK {
            let moniker: IMoniker = item[0].take().unwrap();
            let bag: IPropertyBag = moniker.BindToStorage(None, None).unwrap();
            let mut name = VARIANT::default();
            bag.Read(w!("FriendlyName"), &mut name, None).unwrap();
            if name.to_string() == FILTER_NAME {
                let camera: IBaseFilter = moniker.BindToObject(None, None).unwrap();
                check(&capture(&camera, FORMATS[1]).unwrap(), FORMATS[1]);
                return;
            }
        }
    }
    panic!("камера не найдена");
}
