//! Сигналограмма голоса: анализ звука и рисование. Числа и вид — как в версии 1.8.

use crate::overlay::Layer;
use std::ops::Range;

pub const RATE: u32 = 16_000;
const BANDS: usize = 20;
const WAVE: usize = 96;
/// Отсчётов в окне спектра.
const WINDOW: usize = 512;
/// Уровни обновляются каждые 20 мс.
const CHUNK: usize = RATE as usize / 50;
const THREADS: usize = 4;

/// Что рисовать. Всё, кроме волны, от 0 до 1.
#[derive(Clone, Copy, Debug)]
pub struct Levels {
    pub bands: [f32; BANDS],
    pub wave: [f32; WAVE],
    pub level: f32,
}

/// Тишина.
impl Default for Levels {
    fn default() -> Self {
        Self { bands: [0.0; BANDS], wave: [0.0; WAVE], level: 0.0 }
    }
}

/// Считает уровни по звуку с микрофона (`RATE`, моно).
#[derive(Default)]
pub struct Analyzer {
    levels: Levels,
    /// Ещё не обработанное и последнее окно.
    fresh: Vec<f32>,
    tail: Vec<f32>,
}

fn follow(value: &mut f32, target: f32, attack: f32, decay: f32) {
    *value += (target - *value) * if target > *value { attack } else { decay };
}

impl Analyzer {
    /// `None` — для новых уровней звука ещё мало.
    pub fn push(&mut self, samples: impl IntoIterator<Item = i16>) -> Option<Levels> {
        self.fresh.extend(samples.into_iter().map(|s| s as f32 / 32768.0));
        let mut changed = false;
        while self.fresh.len() >= CHUNK {
            let chunk: Vec<f32> = self.fresh.drain(..CHUNK).collect();
            self.analyze(&chunk);
            changed = true;
        }
        changed.then_some(self.levels)
    }

    fn analyze(&mut self, chunk: &[f32]) {
        let l = &mut self.levels;
        let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
        follow(&mut l.level, (rms * 3.5).min(1.0), 0.65, 0.12);

        self.tail.extend(chunk);
        let extra = self.tail.len().saturating_sub(WINDOW);
        self.tail.drain(..extra);
        if self.tail.len() >= WAVE {
            l.wave.copy_from_slice(&self.tail[self.tail.len() - WAVE..]);
        }
        if self.tail.len() < WINDOW {
            return;
        }
        for (i, band) in l.bands.iter_mut().enumerate() {
            // алгоритм Гёрцеля: сила одной частоты; шкала логарифмическая, от 80 Гц до 6 кГц
            let frequency = 80.0 * 75f64.powf(i as f64 / (BANDS - 1) as f64);
            let k = 2.0 * (std::f64::consts::TAU * frequency / RATE as f64).cos();
            let (mut s1, mut s2) = (0.0, 0.0);
            for (n, s) in self.tail.iter().enumerate() {
                let hann = 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / (WINDOW - 1) as f64).cos();
                (s1, s2) = (*s as f64 * hann + k * s1 - s2, s1);
            }
            let power = (s1 * s1 + s2 * s2 - k * s1 * s2).max(0.0);
            let db = 20.0 * (4.0 * power.sqrt() / WINDOW as f64 + 1e-9).log10();
            follow(band, ((db + 62.0) / 52.0).clamp(0.0, 1.0) as f32, 0.65, 0.16);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Столбики спектра.
    Bars,
    Wave,
    /// Столбики по кругу.
    Pulse,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub kind: Kind,
    /// Центр, проценты кадра.
    pub x: f64,
    pub y: f64,
    /// Проценты ширины кадра.
    pub size: f64,
    /// Градусы по часовой стрелке.
    pub rotation: f64,
    /// Полупрозрачная тёмная подложка.
    pub backdrop: bool,
    pub colors: [[u8; 3]; 2],
}

type Color = [f32; 3];

/// Точка изображения: цвет, умноженный на непрозрачность, и она сама.
#[derive(Default)]
struct Pixel([f32; 4]);

impl Pixel {
    /// Кладёт сверху фигуру; `distance` — расстояние до её края, внутри отрицательное.
    fn put(&mut self, color: Color, alpha: f32, distance: f32) {
        let a = alpha * (0.5 - distance).clamp(0.0, 1.0);
        if a > 0.0 {
            for (p, c) in self.0.iter_mut().zip([color[0], color[1], color[2], 255.0]) {
                *p = *p * (1.0 - a) + c * a;
            }
        }
    }

    fn rgba(&self) -> [u8; 4] {
        let [r, g, b, a] = self.0;
        let k = if a > 0.0 { 255.0 / a } else { 0.0 };
        [r * k, g * k, b * k, a].map(|v| v.round() as u8)
    }
}

const WHITE: Color = [255.0; 3];
const BLACK: Color = [0.0; 3];
const SHADE: f32 = 100.0 / 255.0;

/// Быстрее `f32::hypot`, а его точность здесь не нужна.
fn length(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn box_distance(x: f32, y: f32, half: (f32, f32), radius: f32) -> f32 {
    let r = radius.min(half.0).min(half.1);
    let (dx, dy) = (x.abs() - half.0 + r, y.abs() - half.1 + r);
    length(dx.max(0.0), dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

fn segment_distance((x, y): (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    length(x - a.0 - t * dx, y - a.1 - t * dy)
}

/// Размеры и цвета одной сигналограммы; координаты — от её центра, без поворота.
struct Painter<'a> {
    kind: Kind,
    levels: &'a Levels,
    w: f32,
    h: f32,
    pad: f32,
    backdrop: bool,
    colors: [Color; 2],
}

impl Painter<'_> {
    fn pixel(&self, x: f32, y: f32) -> Pixel {
        match self.kind {
            Kind::Bars => self.bars(x, y),
            Kind::Wave => self.wave(x, y),
            Kind::Pulse => self.pulse(x, y),
        }
    }

    fn plate(&self, x: f32, y: f32, radius: f32) -> Pixel {
        let mut p = Pixel::default();
        if self.backdrop {
            let half = (self.w / 2.0 + self.pad, self.h / 2.0 + self.pad);
            p.put(BLACK, SHADE, box_distance(x, y, half, radius));
        }
        p
    }

    fn bars(&self, x: f32, y: f32) -> Pixel {
        let (w, h) = (self.w, self.h);
        let mut p = self.plate(x, y, h * 0.22);
        let slot = w / BANDS as f32;
        let width = (slot * 0.62).max(2.0);
        let i = ((x + w / 2.0) / slot).clamp(0.0, (BANDS - 1) as f32) as usize;
        let low = (h * 0.035).max(2.0);
        let height = low + (h - low) * self.levels.bands[i];
        let center = (-w / 2.0 + (i as f32 + 0.5) * slot, (h - height) / 2.0);
        let t = (y / h + 0.5).clamp(0.0, 1.0);
        let [top, bottom] = self.colors;
        let color = std::array::from_fn(|c| top[c] + (bottom[c] - top[c]) * t);
        p.put(color, 1.0, box_distance(x - center.0, y - center.1, (width / 2.0, height / 2.0), width / 2.0));
        p
    }

    fn wave(&self, x: f32, y: f32) -> Pixel {
        let (w, h) = (self.w, self.h);
        let mut p = self.plate(x, y, h * 0.30);
        let [line, glow] = self.colors;
        p.put(line, 70.0 / 255.0, box_distance(x, y, (w / 2.0, (h * 0.0075).max(0.5)), 0.0));
        let step = w / (WAVE - 1) as f32;
        let point = |i: usize| {
            let v = (self.levels.wave[i] * 2.8).clamp(-1.0, 1.0);
            (i as f32 * step - w / 2.0, -v * h * 0.44)
        };
        let half = (h * 0.0275).max(1.0);
        // точки идут слева направо, поэтому далёкие отрезки можно не смотреть
        let reach = half * 2.4 + 1.0;
        let index = |x: f32| ((x + w / 2.0) / step).clamp(0.0, (WAVE - 2) as f32) as usize;
        let near = index(x - reach)..=index(x + reach);
        let d = near.map(|i| segment_distance((x, y), point(i), point(i + 1))).fold(f32::MAX, f32::min);
        p.put(glow, 80.0 / 255.0, d - half * 2.4);
        p.put(line, 1.0, d - half);
        p
    }

    fn pulse(&self, x: f32, y: f32) -> Pixel {
        let r = self.w / 2.0;
        let d = length(x, y);
        let mut p = Pixel::default();
        if self.backdrop {
            p.put(BLACK, SHADE, d - r);
        }
        let ring = |radius: f32, width: f32| (d - radius).abs() - width / 2.0;
        let inner = r * 0.5;
        p.put(WHITE, 85.0 / 255.0, ring(inner, (r * 0.02).max(1.0)));
        // от верхней точки по часовой стрелке
        let at = (x.atan2(-y) / std::f32::consts::TAU).rem_euclid(1.0) * BANDS as f32;
        for i in [at.floor() as usize % BANDS, at.ceil() as usize % BANDS] {
            let (sin, cos) = (std::f32::consts::TAU * i as f32 / BANDS as f32).sin_cos();
            let end = inner + r * (0.05 + 0.36 * self.levels.bands[i]);
            let line = segment_distance((x, y), (inner * sin, -inner * cos), (end * sin, -end * cos));
            p.put(self.colors[i % 2], 1.0, line - (r * 0.05).max(1.0));
        }
        let core = r * (0.20 + 0.10 * self.levels.level);
        p.put(self.colors[0], 205.0 / 255.0, d - core);
        p.put(WHITE, 235.0 / 255.0, ring(core, (r * 0.025).max(1.5)));
        p
    }
}

/// Чётные границы, в которые попадает отрезок; `None` — он за кадром.
fn even(center: f32, half: f32, size: usize) -> Option<Range<usize>> {
    let from = ((center - half).max(0.0) as usize) & !1;
    let to = (((center + half).max(0.0).ceil() as usize + 1) & !1).min(size);
    (from < to).then_some(from..to)
}

/// Рисует сигналограмму для кадра `w`×`h`. Возвращает слой и место его левого верхнего угла;
/// `None` — она целиком за кадром.
pub fn draw(look: &Look, levels: &Levels, w: usize, h: usize) -> Option<(Layer, (usize, usize))> {
    let width = (look.size as f32 / 100.0 * w as f32).max(16.0);
    let (sw, sh) = match look.kind {
        Kind::Bars => (width, (width * 0.32).max(16.0)),
        Kind::Wave => (width, (width * 0.28).max(16.0)),
        Kind::Pulse => (width / 2.0, width / 2.0),
    };
    let painter = Painter {
        kind: look.kind,
        levels,
        w: sw,
        h: sh,
        pad: (sw * 0.025).max(5.0),
        backdrop: look.backdrop,
        colors: look.colors.map(|c| c.map(f32::from)),
    };
    let (sin, cos) = (look.rotation as f32).to_radians().sin_cos();
    let center = (look.x as f32 / 100.0 * w as f32, look.y as f32 / 100.0 * h as f32);
    let half = (sw / 2.0 + painter.pad + 1.0, sh / 2.0 + painter.pad + 1.0);
    let xs = even(center.0, half.0 * cos.abs() + half.1 * sin.abs(), w)?;
    let ys = even(center.1, half.0 * sin.abs() + half.1 * cos.abs(), h)?;

    let mut rgba = vec![0; xs.len() * ys.len() * 4];
    let rows = ys.len().div_ceil(THREADS);
    std::thread::scope(|s| {
        for (n, part) in rgba.chunks_mut(rows * xs.len() * 4).enumerate() {
            let (painter, xs, top) = (&painter, xs.clone(), ys.start + n * rows);
            s.spawn(move || {
                for (y, line) in part.chunks_mut(xs.len() * 4).enumerate() {
                    let dy = (top + y) as f32 + 0.5 - center.1;
                    for (x, px) in xs.clone().zip(line.chunks_mut(4)) {
                        let dx = x as f32 + 0.5 - center.0;
                        let p = painter.pixel(dx * cos + dy * sin, dy * cos - dx * sin);
                        px.copy_from_slice(&p.rgba());
                    }
                }
            });
        }
    });
    Some((Layer::new(&rgba, xs.len(), ys.len()), (xs.start, ys.start)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frequency: f32, volume: f32) -> impl Iterator<Item = i16> {
        let step = std::f32::consts::TAU * frequency / RATE as f32;
        (0..RATE as usize).map(move |i| ((i as f32 * step).sin() * volume * 32767.0) as i16)
    }

    #[test]
    fn tone_lights_up_its_band() {
        let mut a = Analyzer::default();
        assert!(a.push([0; 100]).is_none(), "меньше 20 мс");
        let l = a.push(tone(1000.0, 0.5)).unwrap();
        let loudest = (0..BANDS).max_by(|a, b| l.bands[*a].total_cmp(&l.bands[*b])).unwrap();
        // 80 · 75^(11/19) ≈ 975 Гц
        assert_eq!(loudest, 11, "{:?}", l.bands);
        assert!(l.bands[11] > 0.9 && l.bands[2] < 0.2 && l.level > 0.9, "{l:?}");
        assert!(l.wave.iter().any(|v| *v > 0.4) && l.wave.iter().any(|v| *v < -0.4));
        let l = a.push([0; RATE as usize * 2]).unwrap();
        assert!(l.level < 0.01 && l.bands.iter().all(|b| *b < 0.01), "затихло");
    }

    fn look(kind: Kind) -> Look {
        let colors = [[255, 0, 0], [0, 0, 255]];
        Look { kind, x: 50.0, y: 50.0, size: 40.0, rotation: 0.0, backdrop: false, colors }
    }

    /// Яркость кадра, на который наложена сигналограмма.
    fn render(look: Look, levels: &Levels) -> Vec<u8> {
        let (w, h) = (640, 360);
        let mut f = vec![16; w * h];
        f.resize(w * h * 3 / 2, 128);
        if let Some((layer, at)) = draw(&look, levels, w, h) {
            layer.blend_at(&mut f, (w, h), at);
        }
        f.truncate(w * h);
        f
    }

    fn painted(f: &[u8]) -> usize {
        f.iter().filter(|v| **v != 16).count()
    }

    #[test]
    fn draws_louder_as_bigger() {
        let quiet = Levels::default();
        let loud =
            Levels { bands: [1.0; BANDS], level: 1.0, wave: std::array::from_fn(|i| (i % 7) as f32 / 9.0) };
        for kind in [Kind::Bars, Kind::Wave, Kind::Pulse] {
            let (a, b) = (painted(&render(look(kind), &quiet)), painted(&render(look(kind), &loud)));
            assert!(a > 100 && b > a * 5 / 4, "{kind:?}: {a} {b}");
        }
        // столбики во всю высоту: 40 % ширины, 32 % от неё в высоту
        let f = render(look(Kind::Bars), &loud);
        let columns: Vec<_> = (0..640).filter(|x| (0..360).any(|y| f[y * 640 + x] != 16)).collect();
        assert!((192..200).contains(&columns[0]) && (440..448).contains(columns.last().unwrap()));
    }

    #[test]
    fn rotates_and_stays_in_the_frame() {
        let loud = Levels { bands: [1.0; BANDS], ..Levels::default() };
        let upright = render(Look { rotation: 90.0, ..look(Kind::Bars) }, &loud);
        let rows: Vec<_> =
            (0..360).filter(|y| upright[y * 640..(y + 1) * 640].iter().any(|v| *v != 16)).collect();
        assert!((52..60).contains(&rows[0]) && (300..308).contains(rows.last().unwrap()), "{rows:?}");
        // громкий столбик растёт от низа, после поворота на 90° — от левого края
        let mut one = Levels::default();
        one.bands[0] = 0.5;
        let f = render(Look { rotation: 90.0, ..look(Kind::Bars) }, &one);
        let left =
            |x: std::ops::Range<usize>| (0..360).any(|y| f[y * 640..][x.clone()].iter().any(|v| *v != 16));
        assert!(left(280..300) && !left(330..400));
        for (x, y) in [(0.0, 0.0), (100.0, 100.0), (0.0, 100.0)] {
            for rotation in [0.0, 33.0, 250.0] {
                let l = Look { x, y, rotation, size: 100.0, backdrop: true, ..look(Kind::Wave) };
                assert!(painted(&render(l, &loud)) > 0);
            }
        }
    }

    #[test]
    fn backdrop_can_be_removed() {
        let f =
            |backdrop| draw(&Look { backdrop, ..look(Kind::Pulse) }, &Levels::default(), 640, 360).unwrap();
        let bright = |layer: Layer| {
            let mut f = vec![200; 640 * 360 * 3 / 2];
            layer.blend_at(&mut f, (640, 360), (0, 0));
            f.iter().take(640 * 360).filter(|v| (120..140).contains(*v)).count()
        };
        assert!(bright(f(true).0) > 1000 && bright(f(false).0) < 300);
    }
}
