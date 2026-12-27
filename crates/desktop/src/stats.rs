//! Статистика потока и подстройка битрейта под Wi-Fi.

use std::time::{Duration, Instant};

/// Счётчики, которые ведёт поток приёма.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counters {
    pub frames: u64,
    pub bytes: u64,
    /// Декодирование и обработка кадра, мс.
    pub decode_ms: f64,
    /// На сколько кадры отстают от самой быстрой доставки, мс. Растёт, когда Wi-Fi не успевает.
    pub delay_ms: f64,
}

const WINDOW: Duration = Duration::from_secs(1);
/// Меньшее отставание — обычная неравномерность Wi-Fi.
const DELAYED_MS: f64 = 150.0;
/// Очередь кадров уже заметна глазу, даже если их частота почти не упала.
const QUEUED_MS: f64 = 600.0;

#[derive(Debug, Default)]
pub struct Stats {
    last: Option<(Instant, Counters)>,
    pub fps: f64,
    /// Бит/с.
    pub bitrate: f64,
    pub decode_ms: f64,
    pub delay_ms: f64,
}

impl Stats {
    /// `true` — прошла секунда, и значения обновились.
    pub fn sample(&mut self, now: Instant, c: Counters) -> bool {
        let Some((start, old)) = self.last else {
            self.last = Some((now, c));
            return false;
        };
        let time = now - start;
        if time < WINDOW {
            return false;
        }
        let seconds = time.as_secs_f64();
        self.fps = c.frames.saturating_sub(old.frames) as f64 / seconds;
        let rate = c.bytes.saturating_sub(old.bytes) as f64 * 8.0 / seconds;
        self.bitrate = if self.bitrate > 0.0 { (self.bitrate + rate) / 2.0 } else { rate };
        (self.decode_ms, self.delay_ms) = (c.decode_ms, c.delay_ms);
        self.last = Some((now, c));
        true
    }

    /// Не успевает ли сеть. Одной низкой частоты мало: в темноте камера и сама снимает реже.
    pub fn congested(&self) -> bool {
        self.fps == 0.0 || self.delay_ms > DELAYED_MS
    }

    /// Доля недоставленных кадров, %.
    pub fn loss(&self, expected: f64) -> f64 {
        if expected <= 0.0 || !self.congested() {
            return 0.0;
        }
        ((expected - self.fps - 1.5) / expected * 100.0).clamp(0.0, 100.0)
    }
}

const MIN_BITRATE: u32 = 800_000;
const WARM_UP: Duration = Duration::from_secs(3);

/// Снижает битрейт, когда сеть не успевает, и возвращает его обратно.
#[derive(Debug)]
pub struct Adaptive {
    started: Instant,
    changed: Instant,
    low: u32,
    good: u32,
    /// Текущий битрейт, если он ниже выбранного.
    reduced: Option<u32>,
}

impl Adaptive {
    pub fn new(now: Instant) -> Self {
        Self { started: now, changed: now, low: 0, good: 0, reduced: None }
    }

    pub fn bitrate(&self, configured: u32) -> u32 {
        self.reduced.map_or(configured, |r| r.min(configured))
    }

    /// Вызывается раз в секунду; возвращает битрейт, который нужно отправить телефону.
    pub fn step(&mut self, now: Instant, stats: &Stats, expected: f64, configured: u32) -> Option<u32> {
        if now - self.started < WARM_UP {
            return None;
        }
        let low = stats.congested() && (stats.fps < expected * 0.82 || stats.delay_ms > QUEUED_MS);
        let good = !stats.congested();
        self.low = if low { self.low + 1 } else { 0 };
        self.good = if good { self.good + 1 } else { 0 };
        let since = now - self.changed;
        let current = self.bitrate(configured);
        let next = if self.low >= 2 && since >= Duration::from_secs(3) {
            (current / 10 * 7).max(MIN_BITRATE).min(configured)
        } else if self.reduced.is_some() && self.good >= 5 && since >= Duration::from_secs(4) {
            (current / 4 * 5).min(configured)
        } else {
            return None;
        };
        (self.low, self.good) = (0, 0);
        self.reduced = (next < configured).then_some(next);
        self.changed = now;
        (next != current).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_a_second() {
        let t = Instant::now();
        let mut s = Stats::default();
        assert!(!s.sample(t, Counters::default()));
        let c = Counters { frames: 30, bytes: 750_000, decode_ms: 4.0, delay_ms: 10.0 };
        assert!(!s.sample(t + WINDOW / 2, c));
        assert!(s.sample(t + WINDOW, c));
        assert_eq!((s.fps, s.bitrate, s.loss(30.0)), (30.0, 6e6, 0.0));
        // темнота: камера снимает реже, но кадры приходят вовремя
        s.fps = 15.0;
        assert_eq!(s.loss(30.0), 0.0);
        s.delay_ms = 400.0;
        assert_eq!(s.loss(30.0), 45.0);
    }

    fn run(a: &mut Adaptive, t: &mut Instant, seconds: u32, fps: f64, delay_ms: f64) -> Vec<u32> {
        let stats = Stats { fps, delay_ms, ..Default::default() };
        (0..seconds)
            .filter_map(|_| {
                *t += WINDOW;
                a.step(*t, &stats, 30.0, 6_000_000)
            })
            .collect()
    }

    #[test]
    fn follows_the_network() {
        let mut t = Instant::now();
        let mut a = Adaptive::new(t);
        assert!(run(&mut a, &mut t, 10, 30.0, 5.0).is_empty());
        assert!(run(&mut a, &mut t, 10, 14.0, 20.0).is_empty(), "темнота — не проблема сети");
        let down = run(&mut a, &mut t, 60, 12.0, 700.0);
        assert_eq!(down[..2], [4_200_000, 2_940_000]);
        assert_eq!((down.last(), a.bitrate(6_000_000)), (Some(&MIN_BITRATE), MIN_BITRATE));
        assert!(run(&mut Adaptive::new(t), &mut t.clone(), 8, 27.0, 300.0).is_empty());
        assert!(!run(&mut Adaptive::new(t), &mut t.clone(), 8, 27.0, 900.0).is_empty(), "задержка растёт");
        let up = run(&mut a, &mut t, 120, 30.0, 5.0);
        assert_eq!((up[0], up.last()), (1_000_000, Some(&6_000_000)));
        assert!(run(&mut a, &mut t, 20, 30.0, 5.0).is_empty());
        // выбранный битрейт ниже предела не повышается
        assert_eq!(a.step(t, &Stats::default(), 30.0, 500_000), None);
    }

    #[test]
    fn waits_for_the_stream_to_settle() {
        let mut t = Instant::now();
        let mut a = Adaptive::new(t);
        assert!(run(&mut a, &mut t, 2, 0.0, 0.0).is_empty());
    }
}
