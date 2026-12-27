//! Передача кадров DirectShow-фильтру через разделяемую память (Windows).

use super::{Output, Problem};
use std::ptr;
use std::sync::atomic::{fence, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wificam_core::convert::Scaler;
use wificam_core::shm::*;
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::*;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

const MAX_W: usize = 1920;
const MAX_H: usize = 1080;

struct Writer {
    map: HANDLE,
    event: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    seq: i64,
}

impl Writer {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: обычные вызовы WinAPI; размер отображения — MAP_SIZE.
        unsafe {
            let map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                MAP_SIZE as u32,
                &HSTRING::from(MAP_NAME),
            )?;
            let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, MAP_SIZE);
            if view.Value.is_null() {
                let e = windows::core::Error::from_thread();
                let _ = CloseHandle(map);
                return Err(e);
            }
            let event = CreateEventW(None, false, false, &HSTRING::from(EVENT_NAME)).unwrap_or_default();
            let mut w = Self { map, event, view, seq: 0 };
            w.publish(None);
            Ok(w)
        }
    }

    /// Публикует кадр; `None` — поток остановлен, фильтр отдаёт чёрный кадр.
    fn publish(&mut self, frame: Option<(&[u8], usize, usize)>) {
        let hdr = self.view.Value as *mut FrameHeader;
        // SAFETY: отображение принадлежит Writer и больше HEADER_SIZE + длины кадра;
        // единственный писатель — этот поток, читатели проверяют seq.
        unsafe {
            let seq = AtomicI64::from_ptr(ptr::addr_of_mut!((*hdr).seq));
            seq.store(self.seq + 1, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            match frame {
                Some((data, w, h)) => {
                    let data = &data[..(w * h * 3 / 2).min(MAX_FRAME_BYTES)];
                    ptr::write_volatile(ptr::addr_of_mut!((*hdr).width), w as i32);
                    ptr::write_volatile(ptr::addr_of_mut!((*hdr).height), h as i32);
                    ptr::write_volatile(ptr::addr_of_mut!((*hdr).active), 1);
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                    ptr::write_volatile(ptr::addr_of_mut!((*hdr).timestamp_us), now.as_micros() as i64);
                    ptr::copy_nonoverlapping(data.as_ptr(), hdr.cast::<u8>().add(HEADER_SIZE), data.len());
                }
                None => ptr::write_volatile(ptr::addr_of_mut!((*hdr).active), 0),
            }
            fence(Ordering::SeqCst);
            self.seq += 2;
            seq.store(self.seq, Ordering::Release);
            if !self.event.is_invalid() {
                let _ = SetEvent(self.event);
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.publish(None);
        // SAFETY: дескрипторы получены в new() и закрываются один раз.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.map);
            if !self.event.is_invalid() {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

pub fn run(out: &Arc<Output>) {
    let mut writer = match Writer::new() {
        Ok(w) => w,
        Err(e) => {
            out.set_problem(Some(Problem::Other(e.to_string())));
            return;
        }
    };
    let mut seen = 0;
    let mut checked: Option<Instant> = None;
    let (mut scaler, mut scaled) = (Scaler::default(), Vec::new());
    while !out.stopped() {
        // камеру могли установить или удалить кнопкой в приложении
        if checked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            checked = Some(Instant::now());
            out.set_problem((!filter_registered()).then_some(Problem::NotSetUp));
        }
        if out.frames.wait_newer(&mut seen, Duration::from_millis(250)) {
            out.frames.with_latest(|f| match f {
                // фильтр и формат памяти общие с версией 1.x и рассчитаны на 1080p
                Some((src, w, h)) if w > MAX_W || h > MAX_H => {
                    scaler.fit(src, w, h, &mut scaled, MAX_W, MAX_H);
                    writer.publish(Some((&scaled, MAX_W, MAX_H)));
                }
                f => writer.publish(f),
            });
        }
    }
}

fn filter_registered() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::*;
    const CLSID: &str = "{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}";
    [
        format!("CLSID\\{{860BB310-5D01-11d0-BD3B-00A0C911CE86}}\\Instance\\{CLSID}"),
        format!("CLSID\\{CLSID}\\InprocServer32"),
    ]
    .iter()
    .all(|key| {
        let mut hkey = HKEY::default();
        // SAFETY: hkey закрывается сразу после успешного открытия.
        unsafe {
            let ok =
                RegOpenKeyExW(HKEY_CLASSES_ROOT, &HSTRING::from(key.as_str()), None, KEY_READ, &mut hkey);
            if ok == ERROR_SUCCESS {
                let _ = RegCloseKey(hkey);
            }
            ok == ERROR_SUCCESS
        }
    })
}
