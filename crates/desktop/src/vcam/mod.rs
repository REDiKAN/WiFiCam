//! Виртуальные камеры: v4l2loopback и PipeWire на Linux, DirectShow-фильтр на Windows.

use crate::audio::AudioBuffer;
use crate::pipeline::FrameStore;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use wificam_core::convert::{fill_black, nv12_to_i420, yuv420_len, Scaler};

#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod pipewire;
#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod pw_mic;
#[cfg(all(target_os = "linux", feature = "pipewire"))]
pub use pw_mic::format_param;
#[cfg(windows)]
mod shm;
#[cfg(target_os = "linux")]
mod v4l2;

#[cfg(target_os = "linux")]
pub const CAMERA_NAME: &str = "WiFiCam Virtual Camera";
/// Имя виртуального микрофона в программах.
pub const MIC_NAME: &str = "WiFiCam Virtual Microphone";

#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    /// Камеры нет в системе — исправляется кнопкой в приложении.
    NotSetUp,
    /// В камеру уже пишет другая программа, обычно второе окно WiFiCam.
    #[cfg_attr(windows, allow(dead_code))]
    Busy,
    Other(String),
}

/// Общее для всех виртуальных камер: кадры, желаемый размер, признак остановки.
pub struct Output {
    frames: Arc<FrameStore>,
    #[cfg_attr(not(any(windows, feature = "pipewire")), allow(dead_code))]
    audio: Arc<AudioBuffer>,
    microphone: AtomicBool,
    size: [AtomicU32; 2],
    fps: AtomicU32,
    stop: AtomicBool,
    /// Проблема, из-за которой камеру не видят программы.
    problem: Mutex<Option<Problem>>,
}

impl Output {
    fn new(frames: Arc<FrameStore>, audio: Arc<AudioBuffer>, size: (u32, u32)) -> Arc<Self> {
        Arc::new(Self {
            frames,
            audio,
            microphone: false.into(),
            size: [size.0.into(), size.1.into()],
            fps: 30.into(),
            stop: AtomicBool::new(false),
            problem: Mutex::new(None),
        })
    }

    pub fn set_size(&self, (w, h): (u32, u32)) {
        self.size[0].store(w, Ordering::Relaxed);
        self.size[1].store(h, Ordering::Relaxed);
    }

    /// Нужен ли виртуальный микрофон.
    pub fn set_microphone(&self, on: bool) {
        self.microphone.store(on, Ordering::Relaxed);
    }

    #[cfg_attr(not(any(windows, feature = "pipewire")), allow(dead_code))]
    fn microphone(&self) -> bool {
        self.microphone.load(Ordering::Relaxed)
    }

    pub fn set_fps(&self, fps: u32) {
        self.fps.store(fps, Ordering::Relaxed);
    }

    #[cfg(target_os = "linux")]
    fn fps(&self) -> u32 {
        self.fps.load(Ordering::Relaxed).max(1)
    }

    #[cfg(target_os = "linux")]
    fn size(&self) -> (usize, usize) {
        (self.size[0].load(Ordering::Relaxed) as usize, self.size[1].load(Ordering::Relaxed) as usize)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Пауза, которая прерывается остановкой.
    #[cfg(target_os = "linux")]
    fn sleep(&self, time: Duration) {
        let end = Instant::now() + time;
        while !self.stopped() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn problem(&self) -> Option<Problem> {
        self.problem.lock().unwrap().clone()
    }

    fn set_problem(&self, p: Option<Problem>) {
        let mut cur = self.problem.lock().unwrap();
        if *cur != p {
            if let Some(p) = &p {
                crate::log!("virtual camera: {p:?}");
            }
            *cur = p;
        }
    }
}

/// Запущенные виртуальные камеры; при уничтожении останавливаются и отдают чёрный кадр.
pub struct Cameras {
    pub output: Arc<Output>,
    threads: Vec<JoinHandle<()>>,
}

impl Cameras {
    pub fn start(frames: Arc<FrameStore>, audio: Arc<AudioBuffer>, size: (u32, u32)) -> Self {
        let output = Output::new(frames, audio, size);
        let backends: &[(&str, fn(&Arc<Output>))] = &[
            #[cfg(target_os = "linux")]
            ("v4l2", v4l2::run),
            #[cfg(all(target_os = "linux", feature = "pipewire"))]
            ("pipewire", pipewire::run),
            #[cfg(all(target_os = "linux", feature = "pipewire"))]
            ("microphone", pw_mic::run),
            #[cfg(windows)]
            ("shm", shm::run),
            #[cfg(windows)]
            ("microphone", shm::run_microphone),
        ];
        let threads = backends
            .iter()
            .map(|&(name, run)| {
                let out = output.clone();
                thread::Builder::new()
                    .name(name.into())
                    .spawn(move || run(&out))
                    .expect("spawn camera thread")
            })
            .collect();
        Self { output, threads }
    }
}

impl Drop for Cameras {
    fn drop(&mut self) {
        self.output.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Готовит кадр I420 заданного размера; без потока — чёрный.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct I420Renderer {
    scaler: Scaler,
    nv12: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl I420Renderer {
    fn render(&mut self, frames: &FrameStore, w: usize, h: usize, dst: &mut [u8]) {
        let has_frame = frames.with_latest(|f| match f {
            Some((src, sw, sh)) => {
                // под блокировкой только копирование/масштабирование
                self.scaler.fit(src, sw, sh, &mut self.nv12, w, h);
                true
            }
            None => false,
        });
        if has_frame {
            nv12_to_i420(&self.nv12, w, h, dst);
        } else {
            fill_black(&mut dst[..yuv420_len(w, h)], w * h);
        }
    }
}
