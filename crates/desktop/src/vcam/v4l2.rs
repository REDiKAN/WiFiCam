//! Запись кадров в устройство v4l2loopback с меткой «WiFiCam Virtual Camera».
//!
//! Модуль загружается с `exclusive_caps=1`: программы видят устройство как камеру, только
//! пока в него пишут, поэтому без потока отправляются чёрные кадры.

use super::{I420Renderer, Output, Problem, CAMERA_NAME};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use wificam_core::convert::yuv420_len;

/// Интервал повтора кадра, если новых нет (чуть больше периода 30 к/с; новые кадры ждать не заставляют).
const REPEAT_INTERVAL: Duration = Duration::from_millis(40);
const RESCAN_INTERVAL: Duration = Duration::from_secs(2);
const DEVICE_ENV: &str = "WIFICAM_V4L2_DEVICE";

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
union FormatUnion {
    pix: PixFormat,
    raw: [u8; 200],
    _align: *const (),
}

#[repr(C)]
struct Format {
    type_: u32,
    fmt: FormatUnion,
}

/// v4l2_streamparm для OUTPUT.
#[repr(C)]
struct StreamParm {
    type_: u32,
    capability: u32,
    outputmode: u32,
    numerator: u32,
    denominator: u32,
    rest: [u32; 46],
}

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr
}
const VIDIOC_QUERYCAP: u32 = ioc(2, 0, size_of::<Capability>());
const VIDIOC_S_FMT: u32 = ioc(3, 5, size_of::<Format>());
const VIDIOC_S_PARM: u32 = ioc(3, 22, size_of::<StreamParm>());

// Значения из linux/videodev2.h (x86_64)
#[cfg(target_pointer_width = "64")]
const _: () =
    assert!(VIDIOC_QUERYCAP == 0x8068_5600 && VIDIOC_S_FMT == 0xc0d0_5605 && VIDIOC_S_PARM == 0xc0cc_5616);

const BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const FIELD_NONE: u32 = 1;
const COLORSPACE_SMPTE170M: u32 = 1;
const PIX_FMT_YUV420: u32 = u32::from_le_bytes(*b"YU12");

/// SAFETY: `req` должен соответствовать типу `T`.
unsafe fn ioctl<T>(f: &File, req: u32, arg: &mut T) -> io::Result<()> {
    if libc::ioctl(f.as_raw_fd(), req as _, arg as *mut T) < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn c_str(b: &[u8]) -> &[u8] {
    b.split(|&c| c == 0).next().unwrap_or(b)
}

struct Device {
    file: File,
    width: usize,
    height: usize,
}

enum OpenError {
    NotFound,
    Io(PathBuf, io::Error),
}

impl Device {
    fn open(want: (usize, usize), fps: u32) -> Result<Self, OpenError> {
        let (path, file) = find()?;
        let fmt = configure(&file, want, fps).map_err(|e| OpenError::Io(path.clone(), e))?;
        crate::log!("v4l2: {} {}x{}", path.display(), fmt.width, fmt.height);
        Ok(Self { file, width: fmt.width as usize, height: fmt.height as usize })
    }
}

fn open_rw(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path)
}

fn find() -> Result<(PathBuf, File), OpenError> {
    if let Some(path) = std::env::var_os(DEVICE_ENV).map(PathBuf::from) {
        return open_rw(&path).map(|f| (path.clone(), f)).map_err(|e| OpenError::Io(path, e));
    }
    let mut candidates: Vec<PathBuf> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"video"))
        .map(|e| e.path())
        .collect();
    candidates.sort();
    let mut denied = None;
    for path in candidates {
        // Имя карты доступно в sysfs без прав на само устройство.
        let name =
            Path::new("/sys/class/video4linux").join(path.file_name().unwrap_or_default()).join("name");
        if std::fs::read_to_string(name).is_ok_and(|n| n.trim() != CAMERA_NAME) {
            continue;
        }
        match open_rw(&path) {
            Ok(file) if is_ours(&file) => return Ok((path, file)),
            Ok(_) => {}
            Err(e) => denied = Some(OpenError::Io(path, e)),
        }
    }
    Err(denied.unwrap_or(OpenError::NotFound))
}

/// Чужие устройства v4l2loopback (например, OBS) не трогаем.
fn is_ours(file: &File) -> bool {
    // SAFETY: нулевая структура допустима, тип соответствует ioctl.
    let mut cap: Capability = unsafe { std::mem::zeroed() };
    unsafe { ioctl(file, VIDIOC_QUERYCAP, &mut cap) }.is_ok()
        && c_str(&cap.driver) == b"v4l2 loopback"
        && c_str(&cap.card) == CAMERA_NAME.as_bytes()
}

/// Устанавливает I420. Драйвер может вернуть другой размер, если устройство уже читают.
fn configure(file: &File, (w, h): (usize, usize), fps: u32) -> io::Result<PixFormat> {
    let pix = PixFormat {
        width: w as u32,
        height: h as u32,
        pixelformat: PIX_FMT_YUV420,
        field: FIELD_NONE,
        bytesperline: w as u32,
        sizeimage: yuv420_len(w, h) as u32,
        colorspace: COLORSPACE_SMPTE170M,
        ..Default::default()
    };
    let mut fmt = Format { type_: BUF_TYPE_VIDEO_OUTPUT, fmt: FormatUnion { raw: [0; 200] } };
    fmt.fmt.pix = pix;
    // SAFETY: типы соответствуют ioctl; объединение полностью инициализировано.
    let got = unsafe {
        ioctl(file, VIDIOC_S_FMT, &mut fmt)?;
        fmt.fmt.pix
    };
    let (gw, gh) = (got.width as usize, got.height as usize);
    if got.pixelformat != PIX_FMT_YUV420 || gw < 2 || gh < 2 || gw % 2 != 0 || gh % 2 != 0 {
        return Err(io::Error::other("the device is locked to another format"));
    }
    let mut parm = StreamParm {
        type_: BUF_TYPE_VIDEO_OUTPUT,
        capability: 0,
        outputmode: 0,
        numerator: 1,
        denominator: fps,
        rest: [0; 46],
    };
    // SAFETY: тип соответствует ioctl. Частота — лишь подсказка, ошибка не важна.
    let _ = unsafe { ioctl(file, VIDIOC_S_PARM, &mut parm) };
    Ok(got)
}

pub fn run(out: &Arc<Output>) {
    let mut renderer = I420Renderer::default();
    let mut buf = Vec::new();
    while !out.stopped() {
        let want = (out.size(), out.fps());
        let mut dev = match Device::open(want.0, want.1) {
            Ok(d) => d,
            Err(e) => {
                out.set_problem(Some(explain(e)));
                out.sleep(RESCAN_INTERVAL);
                continue;
            }
        };
        out.set_problem(None);
        buf.resize(yuv420_len(dev.width, dev.height), 0);
        let mut seen = 0;
        // Новое разрешение в настройках — открываем устройство заново.
        while !out.stopped() && (out.size(), out.fps()) == want {
            out.frames.wait_newer(&mut seen, REPEAT_INTERVAL);
            renderer.render(&out.frames, dev.width, dev.height, &mut buf);
            match dev.file.write(&buf) {
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(e) => {
                    crate::log!("v4l2 write: {e}");
                    out.sleep(RESCAN_INTERVAL);
                    break;
                }
            }
        }
    }
}

fn explain(e: OpenError) -> Problem {
    match e {
        OpenError::NotFound => Problem::NotSetUp,
        // так v4l2loopback отвечает второму писателю
        OpenError::Io(_, e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::EBUSY)) => Problem::Busy,
        OpenError::Io(p, e) => Problem::Other(format!("{}: {e}", p.display())),
    }
}

#[cfg(test)]
mod tests {
    use crate::pipeline::FrameStore;
    use crate::vcam::Cameras;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// Читает камеру через ffmpeg, как это сделала бы любая программа.
    fn capture(w: usize, h: usize) -> (Vec<u8>, f64) {
        let device = std::env::var("WIFICAM_TEST_DEVICE").unwrap_or("/dev/video0".into());
        let started = Instant::now();
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "v4l2", "-i", &device, "-frames:v", "60"])
            .args(["-fps_mode", "passthrough", "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let len = w * h * 3 / 2;
        assert_eq!(out.stdout.len(), len * 60, "{w}x{h}");
        (out.stdout[len * 59..].to_vec(), started.elapsed().as_secs_f64())
    }

    #[test]
    #[ignore = "нужно устройство v4l2loopback"]
    fn live_v4l2_device() {
        let frames = Arc::new(FrameStore::default());
        let cameras = Cameras::start(frames.clone(), Default::default(), (1280, 720));
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(cameras.output.problem(), None);

        // без потока — чёрный кадр, и камера уже видна программам
        let (black, _) = capture(1280, 720);
        assert!(black[..1280 * 720].iter().all(|&b| b == 16));

        // смена разрешения, затем кадр с телефона
        cameras.output.set_size((1920, 1080));
        std::thread::sleep(Duration::from_secs(1));
        let feed = std::thread::spawn({
            let frames = frames.clone();
            move || {
                for _ in 0..240 {
                    let mut nv12 = vec![200u8; 1920 * 1080];
                    nv12.extend([90u8, 160].repeat(1920 * 1080 / 4));
                    frames.publish(&mut nv12, 1920, 1080);
                    std::thread::sleep(Duration::from_micros(33_333));
                }
            }
        });
        let (f, seconds) = capture(1920, 1080);
        let luma = 1920 * 1080;
        assert_eq!((f[0], f[luma], f[luma * 5 / 4]), (200, 90, 160));
        println!("60 frames in {seconds:.2} s");
        assert!(seconds > 1.6 && seconds < 4.0);
        feed.join().unwrap();
    }
}
