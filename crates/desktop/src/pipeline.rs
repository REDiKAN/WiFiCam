//! H.264 → NV12 (поворот, зеркало) → хранилище последнего кадра для превью и виртуальной камеры.

use crate::decoder::Decoder;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use wificam_core::convert::Composer;
use wificam_core::proto::{Codec, MAX_SIZE};

/// Последний кадр. Виртуальные камеры читают его в своих потоках.
#[derive(Default)]
pub struct FrameStore {
    state: Mutex<Frame>,
    changed: Condvar,
}

#[derive(Default)]
struct Frame {
    /// Увеличивается при каждом новом кадре и при сбросе.
    id: u64,
    /// `None` — потока нет, камера отдаёт чёрный кадр.
    size: Option<(usize, usize)>,
    nv12: Vec<u8>,
}

impl FrameStore {
    /// Меняет местами `nv12` и хранимый буфер, чтобы не копировать кадр.
    pub fn publish(&self, nv12: &mut Vec<u8>, w: usize, h: usize) {
        let mut f = self.state.lock().unwrap();
        std::mem::swap(&mut f.nv12, nv12);
        f.size = Some((w, h));
        f.id += 1;
        self.changed.notify_all();
    }

    pub fn clear(&self) {
        let mut f = self.state.lock().unwrap();
        f.size = None;
        f.id += 1;
        self.changed.notify_all();
    }

    /// Ждёт кадр новее `*seen` не дольше `timeout`. `true` — кадр сменился.
    pub fn wait_newer(&self, seen: &mut u64, timeout: Duration) -> bool {
        let f = self.state.lock().unwrap();
        let (f, _) = self.changed.wait_timeout_while(f, timeout, |f| f.id == *seen).unwrap();
        std::mem::replace(seen, f.id) != f.id
    }

    /// Даёт доступ к последнему кадру: `(nv12, w, h)` или `None`, если потока нет.
    pub fn with_latest<R>(&self, f: impl FnOnce(Option<(&[u8], usize, usize)>) -> R) -> R {
        let s = self.state.lock().unwrap();
        f(s.size.map(|(w, h)| (&s.nv12[..], w, h)))
    }

    pub fn id(&self) -> u64 {
        self.state.lock().unwrap().id
    }

    pub fn size(&self) -> Option<(usize, usize)> {
        self.state.lock().unwrap().size
    }
}

#[derive(Default)]
pub struct Pipeline {
    pub frames: Arc<FrameStore>,
    mirror: AtomicBool,
    phone_rotation: AtomicI32,
    user_rotation: AtomicI32,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Номер текущей сессии: данные от уже закрытых соединений отбрасываются.
    session: u64,
    codec: Codec,
    decoder: Option<Decoder>,
    /// Заголовок потока AV1 или H.265, который ждёт ключевого кадра.
    header: Vec<u8>,
    composer: Composer,
    nv12: Vec<u8>,
    fps: FpsCounter,
}

#[derive(Default)]
struct FpsCounter {
    window: Option<(Instant, u32)>,
    value: u32,
}

impl FpsCounter {
    fn tick(&mut self) {
        let (start, count) = self.window.get_or_insert((Instant::now(), 0));
        *count += 1;
        let elapsed = start.elapsed();
        if elapsed >= Duration::from_secs(1) {
            self.value = (*count as f64 / elapsed.as_secs_f64()).round() as u32;
            self.window = Some((Instant::now(), 0));
        }
    }
}

impl Pipeline {
    pub fn mirror(&self) -> bool {
        self.mirror.load(Ordering::Relaxed)
    }
    pub fn set_mirror(&self, on: bool) {
        self.mirror.store(on, Ordering::Relaxed);
    }
    pub fn user_rotation(&self) -> i32 {
        self.user_rotation.load(Ordering::Relaxed)
    }
    pub fn set_user_rotation(&self, degrees: i32) {
        self.user_rotation.store(degrees, Ordering::Relaxed);
    }
    pub fn set_phone_rotation(&self, degrees: i32) {
        self.phone_rotation.store(degrees, Ordering::Relaxed);
    }
    /// Итоговый поворот кадра.
    pub fn rotation(&self) -> i32 {
        (self.phone_rotation.load(Ordering::Relaxed) + self.user_rotation()) % 360
    }
    pub fn fps(&self) -> u32 {
        self.inner.lock().unwrap().fps.value
    }

    /// Начинает новую сессию и убирает старый кадр. Возвращает её номер.
    pub fn reset(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.session += 1;
        inner.fps = FpsCounter::default();
        inner.header.clear();
        inner.codec = Codec::H264;
        inner.decoder = None;
        self.frames.clear();
        inner.session
    }

    /// Кодек данных, которые придут дальше.
    pub fn set_codec(&self, session: u64, codec: Codec) {
        let mut inner = self.inner.lock().unwrap();
        if session == inner.session && inner.codec != codec {
            inner.codec = codec;
            inner.decoder = None;
            inner.header.clear();
        }
    }

    /// Заголовок нового потока.
    pub fn on_config(&self, session: u64, data: &[u8]) -> Result<(), String> {
        {
            let mut inner = self.inner.lock().unwrap();
            if session == inner.session && inner.codec != Codec::H264 {
                // эти декодеры ждут заголовок в одном пакете с ключевым кадром
                inner.header = data.to_vec();
                if let Some(d) = &mut inner.decoder {
                    d.reset();
                }
                return Ok(());
            }
        }
        self.decode(session, data, false, true)
    }

    pub fn on_video(&self, session: u64, data: &[u8], keyframe: bool) -> Result<(), String> {
        self.decode(session, data, keyframe, false)
    }

    fn decode(&self, session: u64, data: &[u8], keyframe: bool, reset: bool) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        let Inner { session: current, codec, decoder, header, composer, nv12, fps } = &mut *guard;
        if session != *current {
            return Ok(());
        }
        let decoder = match decoder {
            Some(d) => d,
            None => decoder.insert(Decoder::new(*codec).map_err(|e| format!("FFmpeg: {e}"))?),
        };
        if reset {
            decoder.reset();
        }
        let joined;
        let data = if keyframe && !header.is_empty() {
            joined = [&header[..], data].concat();
            &joined
        } else {
            data
        };
        let (rotation, mirror) = (self.rotation(), self.mirror());
        decoder.decode(data, keyframe, |src, w, h| {
            if w <= MAX_SIZE.0 as usize && h <= MAX_SIZE.1 as usize {
                composer.compose(src, w, h, nv12, rotation, mirror);
                self.frames.publish(nv12, w, h);
                fps.tick();
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_store_signals_changes() {
        let s = FrameStore::default();
        let mut seen = 0;
        assert!(!s.wait_newer(&mut seen, Duration::ZERO));
        s.publish(&mut vec![1; 6], 2, 2);
        assert!(s.wait_newer(&mut seen, Duration::ZERO));
        assert!(!s.wait_newer(&mut seen, Duration::ZERO));
        assert_eq!(s.with_latest(|f| f.map(|f| (f.0[0], f.1))), Some((1, 2)));
        s.clear();
        assert!(s.wait_newer(&mut seen, Duration::ZERO));
        assert!(s.with_latest(|f| f.is_none()));
    }
}
