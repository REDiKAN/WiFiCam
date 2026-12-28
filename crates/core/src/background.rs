//! Размытие фона за человеком. Где человек, говорит маска от нейросети; здесь — только картинка.
//!
//! Фон размывается в уменьшенном кадре: на глаз разницы нет, а считать в десятки раз меньше.

use std::ops::Range;

/// Сторона квадратной картинки и маски нейросети.
pub const MASK: usize = 256;

const THREADS: usize = 4;
/// Ширина уменьшенного кадра (примерно).
const SMALL: usize = 320;

/// Точка между двумя соседями: их номера и вес второго из 256.
type Axis = Vec<(usize, usize, i32)>;

fn axis(from: usize, to: usize) -> Axis {
    (0..to)
        .map(|i| {
            let max = (from - 1) as f32;
            let at = ((i as f32 + 0.5) * from as f32 / to as f32 - 0.5).clamp(0.0, max);
            let low = at as usize;
            (low, (low + 1).min(from - 1), ((at - low as f32) * 256.0) as i32)
        })
        .collect()
}

#[derive(Default)]
pub struct Background {
    /// Размер кадра, для которого подготовлены буферы.
    size: (usize, usize),
    /// Размер уменьшенного кадра и сторона его клетки в точках цвета.
    small: (usize, usize),
    step: usize,
    /// Y, U, V уменьшенного кадра; после `blur` — размытого.
    planes: [Vec<f32>; 3],
    weight: Vec<f32>,
    scratch: Vec<f32>,
    /// Сглаженная по времени маска: 1 — человек.
    mask: Vec<f32>,
    /// Размытый фон и маска целыми числами.
    ready: [Vec<i32>; 4],
    luma: [Axis; 2],
    chroma: [Axis; 2],
}

impl Background {
    /// Начинает заново: прошлая маска к новой картинке не относится.
    pub fn reset(&mut self) {
        self.mask.clear();
    }

    /// Уменьшает кадр и готовит вход нейросети: R, G и B по очереди, от 0 до 1.
    pub fn shrink(&mut self, nv12: &[u8], w: usize, h: usize, input: &mut Vec<f32>) {
        if self.size != (w, h) {
            self.size = (w, h);
            self.step = (w.max(h) / 2 / SMALL).max(1);
            self.small = ((w / 2).div_ceil(self.step), (h / 2).div_ceil(self.step));
            self.luma = [axis(self.small.0, w), axis(self.small.1, h)];
            self.chroma = [axis(self.small.0, w / 2), axis(self.small.1, h / 2)];
            self.reset();
        }
        let (sw, sh) = self.small;
        for p in &mut self.planes {
            p.resize(sw * sh, 0.0);
        }
        let (luma, uv) = nv12.split_at(w * h);
        let step = self.step;
        for y in 0..sh {
            let rows = y * step..((y + 1) * step).min(h / 2);
            for x in 0..sw {
                let cols = x * step..((x + 1) * step).min(w / 2);
                let mut sum = [0u32; 3];
                for r in rows.clone() {
                    for row in [2 * r, 2 * r + 1] {
                        let line = &luma[row * w + 2 * cols.start..row * w + 2 * cols.end];
                        sum[0] += line.iter().map(|v| *v as u32).sum::<u32>();
                    }
                    for c in uv[r * w + 2 * cols.start..r * w + 2 * cols.end].chunks_exact(2) {
                        sum[1] += c[0] as u32;
                        sum[2] += c[1] as u32;
                    }
                }
                let n = (rows.len() * cols.len()) as f32;
                let i = y * sw + x;
                self.planes[0][i] = sum[0] as f32 / (4.0 * n);
                self.planes[1][i] = sum[1] as f32 / n;
                self.planes[2][i] = sum[2] as f32 / n;
            }
        }

        input.resize(3 * MASK * MASK, 0.0);
        let (ax, ay) = (axis(sw, MASK), axis(sh, MASK));
        for (y, &row) in ay.iter().enumerate() {
            for (x, &col) in ax.iter().enumerate() {
                let [l, u, v] = self.planes.each_ref().map(|p| sample(p, sw, col, row));
                let (l, u, v) = (1.164 * (l - 16.0), u - 128.0, v - 128.0);
                let rgb = [l + 1.596 * v, l - 0.392 * u - 0.813 * v, l + 2.017 * u];
                for (c, value) in rgb.into_iter().enumerate() {
                    input[(c * MASK + y) * MASK + x] = (value / 255.0).clamp(0.0, 1.0);
                }
            }
        }
    }

    /// Новая маска от нейросети (1 — человек), `MASK`×`MASK`.
    pub fn set_mask(&mut self, new: &[f32]) {
        let (sw, sh) = self.small;
        let (ax, ay) = (axis(MASK, sw), axis(MASK, sh));
        let first = self.mask.len() != sw * sh;
        self.mask.resize(sw * sh, 0.0);
        for (y, &row) in ay.iter().enumerate() {
            for (x, &col) in ax.iter().enumerate() {
                // неуверенные края делаются чётче
                let t = ((sample(new, MASK, col, row) - 0.25) / 0.5).clamp(0.0, 1.0);
                let new = t * t * (3.0 - 2.0 * t);
                let old = &mut self.mask[y * sw + x];
                // мелкое дрожание сглаживается, настоящее движение видно сразу
                let speed = if first { 1.0 } else { (0.4 + (new - *old).abs()).min(1.0) };
                *old += (new - *old) * speed;
            }
        }
    }

    /// Размывает фон кадра, который был передан в `shrink`. Без маски размывается всё.
    /// `strength` — радиус в тысячных ширины кадра.
    pub fn blur(&mut self, nv12: &mut [u8], strength: usize) {
        let ((w, h), (sw, sh)) = (self.size, self.small);
        self.mask.resize(sw * sh, 0.0);
        let radius = (sw.max(sh) * strength / 1000).max(1);
        // человек в размытие не попадает, иначе вокруг него был бы ореол
        self.weight.clear();
        self.weight.extend(self.mask.iter().map(|m| 1.0 - m + 0.001));
        for p in &mut self.planes {
            p.iter_mut().zip(&self.weight).for_each(|(v, w)| *v *= w);
        }
        self.scratch.resize(sw * sh, 0.0);
        let [y, u, v] = &mut self.planes;
        for p in [y, u, v, &mut self.weight] {
            // три прохода почти неотличимы от гауссова размытия
            for _ in 0..3 {
                box_blur(p, &mut self.scratch, sw, sh, radius);
            }
        }
        for (ready, p) in self.ready.iter_mut().zip(&self.planes) {
            ready.clear();
            ready.extend(p.iter().zip(&self.weight).map(|(v, w)| (v / w * 256.0) as i32));
        }
        self.ready[3].clear();
        self.ready[3].extend(self.mask.iter().map(|m| (m * 256.0) as i32));

        let [y, u, v, mask] = &self.ready;
        let (luma, uv) = nv12.split_at_mut(w * h);
        let (lx, ly) = (&self.luma[0], &self.luma[1]);
        let (cx, cy) = (&self.chroma[0], &self.chroma[1]);
        let rows = (h / 2).div_ceil(THREADS);
        std::thread::scope(|s| {
            let parts = luma.chunks_mut(2 * rows * w).zip(uv.chunks_mut(rows * w));
            for (n, (luma, uv)) in parts.enumerate() {
                s.spawn(move || {
                    let first = n * rows;
                    mix::<1>(luma, w, sw, [y], mask, lx, &ly[2 * first..]);
                    mix::<2>(uv, w, sw, [u, v], mask, cx, &cy[first..]);
                });
            }
        });
    }
}

fn sample(
    p: &[f32],
    stride: usize,
    (x0, x1, wx): (usize, usize, i32),
    (y0, y1, wy): (usize, usize, i32),
) -> f32 {
    let (wx, wy) = (wx as f32 / 256.0, wy as f32 / 256.0);
    let row = |y: usize| p[y * stride + x0] * (1.0 - wx) + p[y * stride + x1] * wx;
    row(y0) * (1.0 - wy) + row(y1) * wy
}

/// Среднее по квадрату со стороной `2 * r + 1`; за краем — крайние точки.
fn box_blur(p: &mut [f32], tmp: &mut [f32], w: usize, h: usize, r: usize) {
    let k = 1.0 / (2 * r + 1) as f32;
    for (src, dst) in p.chunks_exact(w).zip(tmp.chunks_exact_mut(w)) {
        let at = |i: isize| src[i.clamp(0, w as isize - 1) as usize];
        let mut sum: f32 = window(r).map(at).sum();
        for (x, out) in dst.iter_mut().enumerate() {
            *out = sum * k;
            let x = x as isize;
            sum += at(x + 1 + r as isize) - at(x - r as isize);
        }
    }
    let line = |i: isize| {
        let i = i.clamp(0, h as isize - 1) as usize;
        i * w..(i + 1) * w
    };
    let mut sum = vec![0.0; w];
    for i in window(r) {
        sum.iter_mut().zip(&tmp[line(i)]).for_each(|(s, v)| *s += v);
    }
    for (y, dst) in p.chunks_exact_mut(w).enumerate() {
        let y = y as isize;
        dst.iter_mut().zip(&sum).for_each(|(d, s)| *d = s * k);
        let (add, remove) = (&tmp[line(y + 1 + r as isize)], &tmp[line(y - r as isize)]);
        sum.iter_mut().zip(add.iter().zip(remove)).for_each(|(s, (a, b))| *s += a - b);
    }
}

fn window(r: usize) -> Range<isize> {
    -(r as isize)..r as isize + 1
}

/// Смешивает строки кадра с увеличенным фоном. `N` — цветов в точке.
fn mix<const N: usize>(
    dst: &mut [u8],
    stride: usize,
    sw: usize,
    back: [&Vec<i32>; N],
    mask: &[i32],
    ax: &Axis,
    ay: &[(usize, usize, i32)],
) {
    let mut line = vec![[0i32; 3]; sw];
    for (row, &(y0, y1, wy)) in dst.chunks_exact_mut(stride).zip(ay) {
        let between = |p: &[i32], x: usize| (p[y0 * sw + x] * (256 - wy) + p[y1 * sw + x] * wy) >> 8;
        for (x, cell) in line.iter_mut().enumerate() {
            for (c, p) in back.iter().enumerate() {
                cell[c] = between(p, x);
            }
            cell[2] = between(mask, x);
        }
        for (px, &(x0, x1, wx)) in row.chunks_exact_mut(N).zip(ax) {
            let (a, b) = (&line[x0], &line[x1]);
            let get = |c: usize| (a[c] * (256 - wx) + b[c] * wx) >> 8;
            let m = get(2);
            for (c, v) in px.iter_mut().enumerate() {
                *v = ((*v as i32 * 256 * m + get(c) * (256 - m)) >> 16) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Полосатый кадр: слева «человек», справа фон.
    fn frame(w: usize, h: usize) -> Vec<u8> {
        let mut f = vec![128u8; w * h * 3 / 2];
        for (i, v) in f[..w * h].iter_mut().enumerate() {
            *v = if (i % w / 8) % 2 == 0 { 40 } else { 200 };
        }
        f
    }

    #[test]
    fn only_the_background_is_blurred() {
        // и размеры, которые не делятся на шаг нацело
        for (w, h) in [(1920, 1080), (1278, 718), (640, 480), (720, 1280), (320, 180), (64, 36)] {
            let original = frame(w, h);
            let mut b = Background::default();
            let mut input = Vec::new();
            b.shrink(&original, w, h, &mut input);
            assert_eq!(input.len(), 3 * MASK * MASK);
            assert!(input.iter().all(|v| (0.0..=1.0).contains(v)));
            let mask: Vec<f32> = (0..MASK * MASK).map(|i| (i % MASK < MASK / 2) as u8 as f32).collect();
            b.set_mask(&mask);
            let mut f = original.clone();
            b.blur(&mut f, 35);
            for y in [0, h / 2, h - 1] {
                let row = y * w..(y + 1) * w;
                let (new, old) = (&f[row.clone()], &original[row]);
                assert_eq!(new[..w * 2 / 5], old[..w * 2 / 5], "{w}x{h}");
                let back = &new[w * 7 / 10..w * 9 / 10];
                let (min, max) = (back.iter().min().unwrap(), back.iter().max().unwrap());
                // в крошечном кадре радиус округляется до одной точки
                assert!(max - min < 60 || w < 100, "{w}x{h}: {min}..{max}");
            }
            assert!(f[w * h..].iter().all(|v| (126..=129).contains(v)), "серый остался серым");
        }
    }

    /// Нет маски — нельзя показать и комнату.
    #[test]
    fn everything_is_blurred_without_a_mask() {
        let (w, h) = (640, 480);
        let mut f = frame(w, h);
        let mut b = Background::default();
        b.shrink(&f, w, h, &mut Vec::new());
        b.blur(&mut f, 35);
        let row = &f[240 * w + 60..240 * w + 580];
        assert!(row.iter().max().unwrap() - row.iter().min().unwrap() < 60);
    }
}
