//! Видео → NV12 (поворот, зеркало, размытие фона, оверлеи) → хранилище последнего кадра для превью и виртуальной камеры.

use crate::audio::Audio;
use crate::blur::Blur;
use crate::decoder::Decoder;
use crate::overlay::{Overlay, OverlaySettings};
use crate::recorder::Recorder;
use crate::settings::BlurMode;
use crate::shutter::{Screen, ShutterSettings};
use crate::stats::Counters;
use crate::voice::SignalgramSettings;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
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

    /// Обменивается кадрами с другим хранилищем; читатели обоих сразу видят новый.
    fn swap(&self, other: &Self) {
        let (mut a, mut b) = (self.state.lock().unwrap(), other.state.lock().unwrap());
        let (a, b) = (&mut *a, &mut *b);
        std::mem::swap(&mut a.nv12, &mut b.nv12);
        std::mem::swap(&mut a.size, &mut b.size);
        a.id += 1;
        b.id += 1;
        self.changed.notify_all();
        other.changed.notify_all();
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
    /// Куда попадают кадры: у телефона в эфире — туда, откуда их берёт виртуальная камера.
    frames: Mutex<Arc<FrameStore>>,
    pub audio: Audio,
    pub recorder: Recorder,
    mirror: AtomicBool,
    /// С какого момента вместо картинки показывается экран шторки; поток при этом не прерывается.
    shutter: Mutex<Option<Instant>>,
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
    blur: Blur,
    overlay: Overlay,
    screen: Screen,
    counters: Counters,
    delay: Delay,
}

/// Отставание кадров: насколько время доставки больше наименьшего замеченного.
#[derive(Default)]
struct Delay {
    /// (время прихода, наименьшая разница между приходом и съёмкой в мс).
    base: Option<(Instant, f64)>,
    start: Option<Instant>,
}

impl Delay {
    fn measure(&mut self, now: Instant, pts_us: i64) -> f64 {
        let start = *self.start.get_or_insert(now);
        let raw = (now - start).as_secs_f64() * 1000.0 - pts_us as f64 / 1000.0;
        // часы телефона и ПК расходятся, поэтому минимум понемногу забывается
        let base = match self.base {
            Some((at, base)) => raw.min(base + (now - at).as_secs_f64()),
            None => raw,
        };
        self.base = Some((now, base));
        raw - base
    }
}

impl Pipeline {
    pub fn frames(&self) -> Arc<FrameStore> {
        self.frames.lock().unwrap().clone()
    }

    /// Меняется выходами с другим телефоном: виртуальная камера и микрофон переходят к нему.
    pub fn swap_output(&self, other: &Self) {
        // пока держим `inner`, ни один кадр не попадёт в чужое хранилище
        let _busy = (self.inner.lock().unwrap(), other.inner.lock().unwrap());
        let (mut a, mut b) = (self.frames.lock().unwrap(), other.frames.lock().unwrap());
        a.swap(&b);
        std::mem::swap(&mut *a, &mut *b);
        self.audio.swap_output(&other.audio);
    }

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
    pub fn counters(&self) -> Counters {
        self.inner.lock().unwrap().counters
    }
    /// Кодек, которым сейчас приходит видео.
    pub fn codec(&self) -> Codec {
        self.inner.lock().unwrap().codec
    }
    pub fn set_overlay(&self, settings: &OverlaySettings) {
        self.inner.lock().unwrap().overlay.set(settings);
    }
    pub fn set_signalgram(&self, settings: &SignalgramSettings) {
        self.inner.lock().unwrap().overlay.set_signalgram(settings);
    }
    pub fn set_shutter_screen(&self, settings: &ShutterSettings) {
        self.inner.lock().unwrap().screen.set(settings);
    }

    pub fn set_blur(&self, mode: BlurMode) {
        self.inner.lock().unwrap().blur.set(mode);
    }

    pub fn shutter(&self) -> bool {
        self.closed_at().is_some()
    }
    /// Когда закрыли шторку.
    pub fn closed_at(&self) -> Option<Instant> {
        *self.shutter.lock().unwrap()
    }
    pub fn set_shutter(&self, closed: bool) {
        self.close_at(closed.then(|| self.closed_at().unwrap_or_else(Instant::now)));
    }
    /// Шторка как у другого телефона: таймер на ней идёт дальше.
    pub fn copy_shutter(&self, other: &Self) {
        self.close_at(other.closed_at());
    }
    fn close_at(&self, since: Option<Instant>) {
        *self.shutter.lock().unwrap() = since;
        // не дожидаясь следующего кадра; блокировка — чтобы его не опередил уже почти готовый
        let mut guard = self.inner.lock().unwrap();
        let Inner { nv12, screen, .. } = &mut *guard;
        if let (Some(since), Some((w, h))) = (since, self.frames().size()) {
            screen.render(nv12, w, h, since.elapsed());
            self.frames().publish(nv12, w, h);
        }
    }

    /// Начинает новую сессию и убирает старый кадр. Возвращает её номер.
    pub fn reset(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        // номера не повторяются и у разных телефонов
        static SESSIONS: AtomicU64 = AtomicU64::new(1);
        inner.session = SESSIONS.fetch_add(1, Ordering::Relaxed);
        inner.counters = Counters::default();
        inner.delay = Delay::default();
        inner.header.clear();
        inner.codec = Codec::H264;
        inner.decoder = None;
        inner.blur.reset();
        self.frames().clear();
        self.audio.reset(inner.session);
        self.recorder.reset();
        inner.session
    }

    /// Кодек данных, которые придут дальше.
    pub fn set_codec(&self, session: u64, codec: Codec) {
        let mut inner = self.inner.lock().unwrap();
        if session == inner.session && inner.codec != codec {
            inner.codec = codec;
            inner.decoder = None;
            inner.header.clear();
            self.recorder.set_codec(codec);
        }
    }

    /// Заголовок нового потока.
    /// `announced` — телефон сам сообщил кодек; иначе он определяется по заголовку.
    pub fn on_config(&self, session: u64, data: &[u8], announced: bool) -> Result<(), String> {
        if !announced {
            self.set_codec(session, Codec::detect(data));
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if session == inner.session {
                inner.delay = Delay::default(); // у новой камеры может быть другое начало отсчёта
                self.recorder.set_header(data);
            }
            if session == inner.session && inner.codec != Codec::H264 {
                // эти декодеры ждут заголовок в одном пакете с ключевым кадром
                inner.header = data.to_vec();
                if let Some(d) = &mut inner.decoder {
                    d.reset();
                }
                return Ok(());
            }
        }
        self.decode(session, data, false, true, None)
    }

    /// Размер кадров, которые придут дальше; нулевой — ещё неизвестен.
    pub fn set_stream_size(&self, session: u64, w: u32, h: u32) {
        if session == self.inner.lock().unwrap().session {
            self.recorder.set_size((w > 0 && h > 0).then_some((w, h)));
        }
    }

    /// `frame` — AAC без заголовка.
    pub fn on_audio(&self, session: u64, frame: &[u8], pts_us: i64) {
        if session == self.inner.lock().unwrap().session && !self.audio.muted() {
            self.recorder.audio(frame, pts_us);
        }
        self.audio.on_audio(session, frame);
    }

    pub fn on_video(&self, session: u64, data: &[u8], keyframe: bool, pts_us: i64) -> Result<(), String> {
        self.decode(session, data, keyframe, false, Some(pts_us))
    }

    fn decode(
        &self,
        session: u64,
        data: &[u8],
        keyframe: bool,
        reset: bool,
        pts_us: Option<i64>,
    ) -> Result<(), String> {
        let started = Instant::now();
        let mut guard = self.inner.lock().unwrap();
        let Inner {
            session: current,
            codec,
            decoder,
            header,
            composer,
            nv12,
            blur,
            overlay,
            screen,
            counters,
            delay,
        } = &mut *guard;
        if session != *current {
            return Ok(());
        }
        counters.bytes += data.len() as u64;
        if let Some(pts) = pts_us {
            counters.delay_ms = delay.measure(started, pts);
            // до декодера: для записи он не нужен
            match self.shutter() {
                true => self.recorder.skip_video(),
                false => self.recorder.video(data, keyframe, pts, self.rotation()),
            }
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
                if let Some(since) = self.closed_at() {
                    screen.render(nv12, w, h, since.elapsed());
                } else {
                    composer.compose(src, w, h, nv12, rotation, mirror);
                    blur.apply(nv12, w, h, (rotation, mirror));
                    overlay.apply(nv12, w, h);
                }
                self.frames().publish(nv12, w, h);
                counters.frames += 1;
            }
        });
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        counters.decode_ms += (ms - counters.decode_ms) * 0.1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_grows_with_congestion() {
        let mut d = Delay::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(d.measure(at(0), 5_000_000), 0.0);
        assert!((d.measure(at(130), 5_100_000) - 30.0).abs() < 1.0);
        assert!(d.measure(at(190), 5_200_000).abs() < 1.0, "доставка стала быстрее");
        assert!((d.measure(at(990), 5_500_000) - 500.0).abs() < 3.0);
    }

    #[test]
    fn shutter_blacks_out_at_once() {
        let p = Pipeline::default();
        p.set_shutter(true); // кадра ещё нет
        assert!(p.frames().with_latest(|f| f.is_none()));
        p.set_shutter(false);
        p.frames().publish(&mut vec![200; 24], 4, 4);
        p.set_shutter(true);
        assert!(p.frames().with_latest(|f| f.unwrap().0[..16].iter().all(|y| *y == 16)));
    }

    #[test]
    fn shutter_shows_its_screen() {
        let p = Pipeline::default();
        p.set_shutter_screen(&ShutterSettings { show_timer: true, ..Default::default() });
        p.frames().publish(&mut vec![200; 320 * 180 * 3 / 2], 320, 180);
        p.set_shutter(true);
        let light =
            |p: &Pipeline| p.frames().with_latest(|f| f.unwrap().0.iter().filter(|y| **y > 180).count());
        assert!((50..5000).contains(&light(&p)), "{}", light(&p));
        // повторное закрытие и переход к другому телефону не сбрасывают таймер
        let since = p.closed_at();
        p.set_shutter(true);
        let other = Pipeline::default();
        other.copy_shutter(&p);
        assert!(since.is_some() && p.closed_at() == since && other.closed_at() == since);
        p.set_shutter(false);
        p.set_shutter(true);
        assert_ne!(p.closed_at(), since);
    }

    #[test]
    fn output_moves_to_the_other_phone() {
        let (a, b) = (Pipeline::default(), Pipeline::default());
        let (camera, microphone) = (a.frames(), a.audio.buffer());
        a.frames().publish(&mut vec![1; 6], 2, 2);
        b.frames().publish(&mut vec![2; 6], 2, 2);
        let shown = || camera.with_latest(|f| f.unwrap().0[0]);
        let mut seen = camera.id();
        a.swap_output(&b);
        assert!(camera.wait_newer(&mut seen, Duration::ZERO) && shown() == 2);
        a.frames().publish(&mut vec![3; 6], 2, 2); // телефон в запасе камеру не трогает
        assert_eq!(shown(), 2);
        b.frames().publish(&mut vec![4; 6], 2, 2);
        assert_eq!(shown(), 4);
        assert!(Arc::ptr_eq(&microphone, &b.audio.buffer()));
        assert_ne!(a.reset(), b.reset());
    }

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
