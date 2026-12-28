//! Звук с телефона: AAC → PCM → виртуальный микрофон.

use crate::decoder::AudioDecoder;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wificam_core::proto::{adts, parse_audio_config, AUDIO_RATE};

/// Тишина на индикаторе уровня, дБ.
pub const SILENCE_DB: f32 = -60.0;
/// Без новых данных дольше этого звук считается прерванным.
const STALE: Duration = Duration::from_millis(1200);

const fn ms(n: usize) -> usize {
    AUDIO_RATE as usize / 1000 * n
}
/// Запас, с которого начинается воспроизведение: скрывает неравномерность Wi-Fi.
const TARGET: usize = ms(60);
/// Больший запас означает лишнюю задержку: часы телефона и ПК идут с разной скоростью.
const LIMIT: usize = ms(200);

/// PCM (s16, 48 кГц, моно) между сетью и виртуальным микрофоном.
#[derive(Default)]
pub struct AudioBuffer(Mutex<Queue>);

#[derive(Default)]
struct Queue {
    samples: VecDeque<i16>,
    playing: bool,
}

impl AudioBuffer {
    pub fn push(&self, samples: &[i16]) {
        let mut q = self.0.lock().unwrap();
        q.samples.extend(samples);
        if q.samples.len() > LIMIT {
            let extra = q.samples.len() - TARGET;
            q.samples.drain(..extra);
        }
    }

    fn clear(&self) {
        *self.0.lock().unwrap() = Queue::default();
    }

    /// Заполняет `out`; чего не хватает — тишина.
    #[cfg_attr(not(feature = "pipewire"), allow(dead_code))]
    pub fn pull(&self, out: &mut [i16]) {
        let mut q = self.0.lock().unwrap();
        q.playing |= q.samples.len() >= TARGET;
        let n = if q.playing { q.samples.len().min(out.len()) } else { 0 };
        for (o, s) in out.iter_mut().zip(q.samples.drain(..n)) {
            *o = s;
        }
        out[n..].fill(0);
        if n < out.len() {
            q.playing = false; // снова накопить запас
        }
    }

    /// Забирает всё, что накопилось.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn take(&self) -> Vec<i16> {
        self.0.lock().unwrap().samples.drain(..).collect()
    }
}

#[derive(Default)]
struct State {
    session: u64,
    format: Option<(u32, u8)>,
    decoder: Option<AudioDecoder>,
    pcm: Vec<i16>,
    level: f32,
    last: Option<Instant>,
    muted: bool,
}

#[derive(Default)]
pub struct Audio {
    buffer: Mutex<Arc<AudioBuffer>>,
    state: Mutex<State>,
}

/// Уровень сигнала в дБ относительно максимума.
fn level_db(samples: &[i16]) -> f32 {
    let power =
        samples.iter().map(|s| (*s as f64 / 32768.0).powi(2)).sum::<f64>() / samples.len().max(1) as f64;
    ((10.0 * power.max(1e-9).log10()) as f32).max(SILENCE_DB)
}

impl Audio {
    pub fn buffer(&self) -> Arc<AudioBuffer> {
        self.buffer.lock().unwrap().clone()
    }

    pub fn swap_output(&self, other: &Self) {
        let _busy = (self.state.lock().unwrap(), other.state.lock().unwrap());
        let (mut a, mut b) = (self.buffer.lock().unwrap(), other.buffer.lock().unwrap());
        a.clear();
        b.clear();
        std::mem::swap(&mut *a, &mut *b);
    }

    /// Новая сессия: звук прежнего соединения больше не принимается.
    pub fn reset(&self, session: u64) {
        let mut s = self.state.lock().unwrap();
        *s = State { session, muted: s.muted, ..State::default() };
        self.buffer().clear();
    }

    /// Телефон при этом тоже выключает микрофон, но уже отправленное нужно отбросить.
    pub fn set_muted(&self, muted: bool) {
        self.state.lock().unwrap().muted = muted;
        if muted {
            self.buffer().clear();
        }
    }

    pub fn muted(&self) -> bool {
        self.state.lock().unwrap().muted
    }

    pub fn on_config(&self, session: u64, payload: &[u8]) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        if s.session != session {
            return Ok(());
        }
        s.format = parse_audio_config(payload).filter(|f| f.0 == AUDIO_RATE);
        s.decoder = Some(AudioDecoder::new().map_err(|e| format!("FFmpeg: {e}"))?);
        if s.format.is_none() {
            return Err("unsupported audio format".into());
        }
        Ok(())
    }

    /// `frame` — AAC без заголовка.
    pub fn on_audio(&self, session: u64, frame: &[u8]) {
        let mut guard = self.state.lock().unwrap();
        let s = &mut *guard;
        let (Some((rate, channels)), Some(decoder)) = (s.format, &mut s.decoder) else { return };
        if s.session != session || s.muted {
            return;
        }
        let Some(data) = adts(frame, rate, channels) else { return };
        s.pcm.clear();
        decoder.decode(&data, channels, &mut s.pcm);
        if s.pcm.is_empty() {
            return;
        }
        let now = level_db(&s.pcm);
        let before = if s.last.is_some() { s.level } else { SILENCE_DB };
        // растёт быстро, спадает плавно
        let k = if now > before { 0.55 } else { 0.2 };
        s.level = before + (now - before) * k;
        s.last = Some(Instant::now());
        self.buffer().push(&s.pcm);
    }

    /// Уровень в дБ; `None` — звук не идёт.
    pub fn level(&self) -> Option<f32> {
        let s = self.state.lock().unwrap();
        s.last.filter(|t| !s.muted && t.elapsed() < STALE).map(|_| s.level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_keeps_latency_bounded() {
        let b = AudioBuffer::default();
        let mut out = vec![1; ms(20)];
        b.push(&vec![5; ms(50)]);
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0), "запас ещё не накоплен");
        b.push(&vec![6; ms(20)]);
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 5));
        for _ in 0..50 {
            b.push(&vec![7; ms(20)]);
        }
        assert!(b.0.lock().unwrap().samples.len() <= LIMIT);
        // опустел: остаток, затем тишина до нового запаса
        let mut all = vec![1; ms(300)];
        b.pull(&mut all);
        assert_eq!((all[0], all[ms(299)]), (7, 0));
        b.push(&vec![8; ms(20)]);
        b.pull(&mut out);
        assert_eq!(out[0], 0);
        assert_eq!(b.take().len(), ms(20));
    }

    #[test]
    fn levels() {
        assert_eq!(level_db(&[0; 480]), SILENCE_DB);
        assert!((level_db(&[i16::MAX; 480])).abs() < 0.1);
        assert!((level_db(&[3277; 480]) + 20.0).abs() < 0.1);
        let a = Audio::default();
        a.reset(3);
        assert!(a.on_config(2, &[]).is_ok(), "чужая сессия");
        a.on_audio(3, &[1, 2, 3]);
        assert_eq!(a.level(), None);
    }
}
