//! Проверка в настоящем графе DirectShow (работает и под Wine).

use crate::format::{Format, Media, Pixel, CHUNK_BYTES, FORMATS};
use crate::{filter, Kind, PIN_NAME};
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

/// Прогоняет граф «источник → SampleGrabber → пустой приёмник» и возвращает образцы.
fn capture(camera: &IBaseFilter, format: Media, count: usize) -> Result<Vec<Vec<u8>>> {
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
            (0..count).map(|_| rx.recv_timeout(Duration::from_secs(5)).expect("frame")).collect();
        let elapsed = started.elapsed();
        // темп реального времени: первый образец приходит сразу
        let wanted = Duration::from_nanos(format.duration() as u64 * 100) * (count as u32 - 1);
        assert!(elapsed > wanted * 8 / 10, "слишком быстро: {elapsed:?}");
        assert!(elapsed < wanted * 2 + Duration::from_millis(300), "слишком медленно: {elapsed:?}");
        control.Stop()?;
        graph.Disconnect(&out)?;
        assert!(out.ConnectedTo().is_err_and(|e| e.code() == VFW_E_NOT_CONNECTED));
        graph.RemoveFilter(camera)?;
        Ok(frames)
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
        let frames = capture(&filter::create(Kind::Camera).unwrap(), Media::Video(f), 20).unwrap();
        check(frames.last().unwrap(), f);
    }
}

#[test]
fn black_without_source() {
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    com();
    let frames = capture(&filter::create(Kind::Camera).unwrap(), Media::Video(FORMATS[1]), 10).unwrap();
    let data = frames.last().unwrap();
    let luma = 1280 * 720;
    assert!(data[..luma].iter().all(|&b| b == 16) && data[luma..].iter().all(|&b| b == 128));
}

#[test]
fn pin_and_filter_interfaces() {
    com();
    unsafe {
        let f = filter::create(Kind::Camera).unwrap();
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
            assert_eq!(Media::matching(Kind::Camera, mt), Some(Media::Video(*f)));
            assert_eq!(Media::matching(Kind::Microphone, mt), None);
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

/// Приложение-источник звука: счётчик отсчётов, чтобы были видны пропуски и повторы.
struct Sound(HANDLE, MEMORY_MAPPED_VIEW_ADDRESS, i64);

impl Sound {
    fn new() -> Self {
        unsafe {
            let name = HSTRING::from(audio::MAP_NAME);
            let size = audio::MAP_SIZE as u32;
            let map = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, &name).unwrap();
            let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, audio::MAP_SIZE);
            // запись недалеко от конца кольца: чтение должно перейти через край
            let written = audio::CAPACITY as i64 - 4000;
            view.Value.cast::<audio::AudioHeader>().write(audio::AudioHeader {
                magic: audio::MAGIC,
                rate: 48_000,
                channels: 1,
                bits: 16,
                muted: 0,
                reserved: 0,
                written,
                read: 0,
            });
            Self(map, view, written)
        }
    }

    fn push(&mut self, bytes: usize) {
        unsafe {
            let header = self.1.Value.cast::<audio::AudioHeader>();
            for i in (self.2..self.2 + bytes as i64).step_by(2) {
                let at = header.cast::<u8>().add(audio::HEADER_SIZE + i as usize % audio::CAPACITY);
                at.cast::<i16>().write((i / 2 % 30_000 + 1) as i16);
            }
            self.2 += bytes as i64;
            (&raw mut (*header).written).write_volatile(self.2);
        }
    }

    fn mute(&self, on: bool) {
        unsafe { (&raw mut (*self.1.Value.cast::<audio::AudioHeader>()).muted).write_volatile(on as i32) }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        unsafe {
            (*self.1.Value.cast::<audio::AudioHeader>()).magic = 0;
            let _ = UnmapViewOfFile(self.1);
            let _ = CloseHandle(self.0);
        }
    }
}

fn samples(chunks: &[Vec<u8>]) -> Vec<i16> {
    chunks
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>()
        .chunks(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

/// Звук идёт подряд, без пропусков и повторов.
fn check_sound(microphone: &IBaseFilter) {
    let (tx, rx) = mpsc::channel::<()>();
    let feeder = std::thread::spawn(move || {
        let mut sound = Sound::new();
        // запас побольше: под нагрузкой потоки просыпаются неравномерно
        sound.push(CHUNK_BYTES * 6);
        let start = Instant::now();
        let mut n = 0;
        while rx.try_recv() == Err(mpsc::TryRecvError::Empty) {
            while start.elapsed().as_millis() / 20 > n {
                sound.push(CHUNK_BYTES);
                n += 1;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    std::thread::sleep(Duration::from_millis(50));
    let chunks = capture(microphone, Media::Audio, 40).unwrap();
    drop(tx);
    feeder.join().unwrap();
    assert!(chunks.iter().all(|c| c.len() == CHUNK_BYTES));
    let all = samples(&chunks);
    let sound: Vec<i16> = all.iter().copied().skip_while(|s| *s == 0).collect();
    assert!(sound.len() > all.len() / 2, "{} of {}", sound.len(), all.len());
    let breaks = sound.windows(2).filter(|w| w[1] as i32 != w[0] as i32 % 30_000 + 1).count();
    assert!(breaks <= 1, "{breaks} разрывов");
}

#[test]
fn microphone_in_graph() {
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    com();
    check_sound(&filter::create(Kind::Microphone).unwrap());
    // без приложения — тишина в том же темпе
    let quiet = capture(&filter::create(Kind::Microphone).unwrap(), Media::Audio, 10).unwrap();
    assert!(quiet.iter().flatten().all(|b| *b == 0));
}

#[test]
fn sound_buffering() {
    use crate::reader::AudioReader;
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let mut sound = Sound::new();
    let mut r = AudioReader::default();
    let mut read = || {
        let mut b = vec![1; CHUNK_BYTES];
        r.fill(&mut b);
        samples(&[b])
    };
    read(); // подключился к живому краю
    sound.push(CHUNK_BYTES * 2);
    assert!(read().iter().all(|s| *s == 0), "запас ещё не накоплен");
    sound.push(CHUNK_BYTES);
    let first = (0..3).map(|_| read()).collect::<Vec<_>>().concat();
    assert!(first.windows(2).all(|w| w[1] == w[0] + 1) && first[0] != 0);
    assert!(read().iter().all(|s| *s == 0));
    // отставший читатель догоняет
    sound.push(CHUNK_BYTES * 20);
    let start = sound.2 - CHUNK_BYTES as i64 * 3;
    assert_eq!(read()[0], (start / 2 % 30_000 + 1) as i16);
    sound.mute(true);
    assert!(read().iter().all(|s| *s == 0));
}

#[test]
fn microphone_interfaces() {
    com();
    unsafe {
        let f = filter::create(Kind::Microphone).unwrap();
        assert_eq!(f.cast::<IPersist>().unwrap().GetClassID(), Ok(Kind::Microphone.clsid()));
        let config: IAMStreamConfig = pin(&f, PINDIR_OUTPUT).cast().unwrap();
        let (mut count, mut size) = (0, 0);
        config.GetNumberOfCapabilities(&mut count, &mut size).unwrap();
        assert_eq!((count, size as usize), (1, size_of::<AUDIO_STREAM_CONFIG_CAPS>()));
        let mut mt = std::ptr::null_mut();
        let mut caps = AUDIO_STREAM_CONFIG_CAPS::default();
        config.GetStreamCaps(0, &mut mt, (&raw mut caps).cast()).unwrap();
        assert_eq!((caps.MaximumChannels, caps.MaximumSampleFrequency), (1, 48_000));
        assert_eq!(Media::matching(Kind::Microphone, mt), Some(Media::Audio));
        assert_eq!(Media::matching(Kind::Camera, mt), None);
        config.SetFormat(mt).unwrap();
        CoTaskMemFree(Some((*mt).pbFormat.cast()));
        CoTaskMemFree(Some(mt.cast()));
    }
}

/// Находит устройства так же, как другие программы: по имени в списке нужной категории.
fn registered(kind: Kind) -> IBaseFilter {
    let category = match kind {
        Kind::Camera => CLSID_VideoInputDeviceCategory,
        Kind::Microphone => CLSID_AudioInputDeviceCategory,
    };
    unsafe {
        let devices: ICreateDevEnum =
            CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER).unwrap();
        let mut list = None;
        devices.CreateClassEnumerator(&category, &mut list, 0).unwrap();
        let list = list.expect("no devices");
        let mut item = [None];
        while list.Next(&mut item, None) == S_OK {
            let moniker: IMoniker = item[0].take().unwrap();
            let bag: IPropertyBag = moniker.BindToStorage(None, None).unwrap();
            let mut name = VARIANT::default();
            bag.Read(w!("FriendlyName"), &mut name, None).unwrap();
            if name.to_string() == kind.name() {
                return moniker.BindToObject(None, None).unwrap();
            }
        }
    }
    panic!("{} не найден", kind.name());
}

#[test]
#[ignore = "сначала зарегистрируйте DLL: regsvr32 WiFiCamVirtualCam.dll"]
fn registered_devices() {
    let _guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    com();
    let _source = Source::new(1280, 720);
    let frames = capture(&registered(Kind::Camera), Media::Video(FORMATS[1]), 10).unwrap();
    check(frames.last().unwrap(), FORMATS[1]);
    check_sound(&registered(Kind::Microphone));
}
