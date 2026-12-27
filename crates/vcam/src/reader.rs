//! Чтение последнего кадра и звука из разделяемой памяти.

use crate::format::{Format, Pixel, AUDIO_RATE};
use std::ptr;
use std::sync::atomic::{fence, Ordering};
use std::time::Duration;
use wificam_core::convert::{fill_black, fill_black_yuy2, nv12_to_i420, nv12_to_yuy2, Scaler};
use wificam_core::shm::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::*;
use windows_core::HSTRING;

struct View {
    map: HANDLE,
    addr: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl View {
    fn open(name: &str, size: usize) -> Option<Self> {
        // SAFETY: обычные вызовы WinAPI; дескриптор закрывается и при неудаче.
        unsafe {
            let map = OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(name)).ok()?;
            let addr = MapViewOfFile(map, FILE_MAP_READ, 0, 0, size);
            if addr.Value.is_null() {
                let _ = CloseHandle(map);
                return None;
            }
            Some(Self { map, addr })
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: получены в open(), освобождаются один раз.
        unsafe {
            let _ = UnmapViewOfFile(self.addr);
            let _ = CloseHandle(self.map);
        }
    }
}

#[derive(Default)]
pub struct FrameReader {
    view: Option<View>,
    frame: Vec<u8>,
    scaler: Scaler,
    scaled: Vec<u8>,
}

impl FrameReader {
    /// Записывает в `dst` (ровно `format.bytes()`) текущий кадр или чёрный.
    pub fn fill(&mut self, dst: &mut [u8], format: Format) {
        let (w, h) = (format.width as usize, format.height as usize);
        let Some((sw, sh)) = self.read() else {
            match format.pixel {
                Pixel::Yuy2 => fill_black_yuy2(dst),
                _ => fill_black(dst, w * h),
            }
            return;
        };
        let nv12 = if (sw, sh) == (w, h) {
            &self.frame
        } else {
            self.scaler.fit(&self.frame, sw, sh, &mut self.scaled, w, h);
            &self.scaled
        };
        match format.pixel {
            Pixel::Nv12 => dst.copy_from_slice(&nv12[..dst.len()]),
            Pixel::I420 => nv12_to_i420(nv12, w, h, dst),
            Pixel::Yuy2 => nv12_to_yuy2(nv12, w, h, dst),
        }
    }

    /// Копирует согласованный кадр в `self.frame`; `None`, если источник не передаёт видео.
    fn read(&mut self) -> Option<(usize, usize)> {
        if self.view.is_none() {
            self.view = View::open(MAP_NAME, MAP_SIZE);
        }
        let hdr = self.view.as_ref()?.addr.Value as *const FrameHeader;
        for _ in 0..20 {
            // SAFETY: отображение размером MAP_SIZE живо; размеры кадра проверяются до
            // копирования, а целостность данных — сравнением seq (писатель в другом процессе).
            unsafe {
                let before = ptr::read_volatile(ptr::addr_of!((*hdr).seq));
                if before & 1 == 0 {
                    fence(Ordering::SeqCst);
                    let w = ptr::read_volatile(ptr::addr_of!((*hdr).width));
                    let h = ptr::read_volatile(ptr::addr_of!((*hdr).height));
                    let active = ptr::read_volatile(ptr::addr_of!((*hdr).active));
                    if active == 0 || !(2..=1920).contains(&w) || !(2..=1080).contains(&h) || (w | h) & 1 != 0
                    {
                        return None;
                    }
                    let (w, h) = (w as usize, h as usize);
                    self.frame.resize(w * h * 3 / 2, 0);
                    ptr::copy_nonoverlapping(
                        hdr.cast::<u8>().add(HEADER_SIZE),
                        self.frame.as_mut_ptr(),
                        self.frame.len(),
                    );
                    fence(Ordering::SeqCst);
                    if ptr::read_volatile(ptr::addr_of!((*hdr).seq)) == before {
                        return Some((w, h));
                    }
                }
            }
            // писатель как раз копирует кадр (доли миллисекунды)
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }
}

/// Запас, с которого начинается звук: скрывает неравномерность Wi-Fi.
const TARGET_LAG: i64 = AUDIO_RATE as i64 * 2 * 60 / 1000;
/// Больший запас — лишняя задержка.
const MAX_LAG: i64 = AUDIO_RATE as i64 * 2 * 200 / 1000;

/// Место чтения у каждого читателя своё, поэтому микрофон можно открыть в нескольких программах.
#[derive(Default)]
pub struct AudioReader {
    view: Option<View>,
    pos: i64,
    playing: bool,
}

impl AudioReader {
    /// Заполняет `dst` звуком; чего не хватает — тишина.
    pub fn fill(&mut self, dst: &mut [u8]) {
        let n = self.read(dst).unwrap_or(0);
        dst[n..].fill(0);
        self.playing = n == dst.len(); // иначе снова накопить запас
    }

    fn read(&mut self, dst: &mut [u8]) -> Option<usize> {
        let opened = self.view.is_none();
        if opened {
            self.view = View::open(audio::MAP_NAME, audio::MAP_SIZE);
        }
        let hdr = self.view.as_ref()?.addr.Value as *const audio::AudioHeader;
        // SAFETY: отображение размером MAP_SIZE живо; позиция берётся по модулю размера кольца.
        unsafe {
            let magic = ptr::read_volatile(ptr::addr_of!((*hdr).magic));
            let muted = ptr::read_volatile(ptr::addr_of!((*hdr).muted));
            let written = ptr::read_volatile(ptr::addr_of!((*hdr).written));
            // новый читатель начинает с живого края, а не со старого звука
            if opened || magic != audio::MAGIC || muted != 0 || written < self.pos {
                self.pos = written.max(0);
                return None;
            }
            fence(Ordering::SeqCst);
            if written - self.pos > MAX_LAG {
                self.pos = written - TARGET_LAG;
            }
            let ready = written - self.pos;
            if !self.playing && ready < TARGET_LAG {
                return None;
            }
            let n = (ready as usize).min(dst.len()) & !1;
            let ring = hdr.cast::<u8>().add(audio::HEADER_SIZE);
            let at = self.pos as usize % audio::CAPACITY;
            let first = n.min(audio::CAPACITY - at);
            ptr::copy_nonoverlapping(ring.add(at), dst.as_mut_ptr(), first);
            ptr::copy_nonoverlapping(ring, dst.as_mut_ptr().add(first), n - first);
            self.pos += n as i64;
            Some(n)
        }
    }
}
