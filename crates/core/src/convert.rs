//! Преобразования кадров. Внутренний формат — упакованный NV12 (Y w×h, затем UV w×h/2).
//!
//! Поворот — по часовой стрелке, зеркало применяется к итоговому изображению. При 90°/270°
//! вертикальная картинка вписывается в исходный кадр w×h с чёрными полями.

use crate::geometry::normalize_rotation;

/// Байтов в кадре 4:2:0.
pub const fn yuv420_len(w: usize, h: usize) -> usize {
    w * h * 3 / 2
}

/// Декодированный кадр 4:2:0 с произвольным шагом строк.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    I420 { y: &'a [u8], u: &'a [u8], v: &'a [u8], ys: usize, us: usize, vs: usize },
    Nv12 { y: &'a [u8], uv: &'a [u8], ys: usize, uvs: usize },
}

const TILE: usize = 32;

/// Отражение плоскости из пикселей по N байт (поворот на 180° = оба отражения).
fn flip<const N: usize>(
    get: impl Fn(usize, usize) -> [u8; N],
    (w, h): (usize, usize),
    dst: &mut [u8],
    flip_h: bool,
    flip_v: bool,
) {
    for (row, line) in dst.chunks_exact_mut(w * N).take(h).enumerate() {
        let sy = if flip_v { h - 1 - row } else { row };
        if flip_h {
            for (x, px) in line.chunks_exact_mut(N).enumerate() {
                px.copy_from_slice(&get(w - 1 - x, sy));
            }
        } else {
            for (x, px) in line.chunks_exact_mut(N).enumerate() {
                px.copy_from_slice(&get(x, sy));
            }
        }
    }
}

/// Поворот плоскости sw×sh на 90°/270° тайлами; результат имеет размер sh×sw.
fn rotate<const N: usize>(
    get: impl Fn(usize, usize) -> [u8; N],
    (sw, sh): (usize, usize),
    dst: &mut [u8],
    rotation: i32,
    mirror: bool,
) {
    let (dw, dh) = (sh, sw);
    // 90° без зеркала и 270° с зеркалом читают столбец снизу вверх
    let bottom_up = (rotation == 90) != mirror;
    for ty in (0..dh).step_by(TILE) {
        for tx in (0..dw).step_by(TILE) {
            let x_end = (tx + TILE).min(dw);
            for dy in ty..(ty + TILE).min(dh) {
                let sx = if rotation == 90 { dy } else { sw - 1 - dy };
                let line = &mut dst[(dy * dw + tx) * N..(dy * dw + x_end) * N];
                for (i, px) in line.chunks_exact_mut(N).enumerate() {
                    let dx = tx + i;
                    let sy = if bottom_up { sh - 1 - dx } else { dx };
                    px.copy_from_slice(&get(sx, sy));
                }
            }
        }
    }
}

/// Кадр декодера → NV12 с поворотом и зеркалом. Хранит рабочий буфер между кадрами.
#[derive(Default)]
pub struct Composer {
    scratch: Vec<u8>,
    scaler: Scaler,
}

impl Composer {
    /// `w` и `h` — чётные размеры исходного кадра; `dst` получает кадр того же размера.
    pub fn compose(
        &mut self,
        src: Source,
        w: usize,
        h: usize,
        dst: &mut Vec<u8>,
        rotation: i32,
        mirror: bool,
    ) {
        assert!(w >= 2 && h >= 2 && w % 2 == 0 && h % 2 == 0, "bad frame size {w}x{h}");
        dst.resize(yuv420_len(w, h), 0);
        let rotation = normalize_rotation(rotation);
        if rotation == 0 || rotation == 180 {
            let flip_v = rotation == 180;
            let flip_h = mirror != flip_v;
            let (dy, duv) = dst.split_at_mut(w * h);
            let half = (w / 2, h / 2);
            match src {
                Source::I420 { y, u, v, ys, us, vs } => {
                    flip_luma(y, ys, w, h, dy, flip_h, flip_v);
                    flip(|x, r| [u[r * us + x], v[r * vs + x]], half, duv, flip_h, flip_v);
                }
                Source::Nv12 { y, uv, ys, uvs } => {
                    flip_luma(y, ys, w, h, dy, flip_h, flip_v);
                    flip(|x, r| [uv[r * uvs + 2 * x], uv[r * uvs + 2 * x + 1]], half, duv, flip_h, flip_v);
                }
            }
            return;
        }

        self.scratch.resize(yuv420_len(w, h), 0);
        let (ry, ruv) = self.scratch.split_at_mut(w * h);
        let half = (w / 2, h / 2);
        match src {
            Source::I420 { y, u, v, ys, us, vs } => {
                rotate(|x, r| [y[r * ys + x]], (w, h), ry, rotation, mirror);
                rotate(|x, r| [u[r * us + x], v[r * vs + x]], half, ruv, rotation, mirror);
            }
            Source::Nv12 { y, uv, ys, uvs } => {
                rotate(|x, r| [y[r * ys + x]], (w, h), ry, rotation, mirror);
                rotate(|x, r| [uv[r * uvs + 2 * x], uv[r * uvs + 2 * x + 1]], half, ruv, rotation, mirror);
            }
        }
        self.scaler.fit(&self.scratch, h, w, dst, w, h);
    }
}

fn flip_luma(y: &[u8], stride: usize, w: usize, h: usize, dst: &mut [u8], flip_h: bool, flip_v: bool) {
    for (row, line) in dst.chunks_exact_mut(w).take(h).enumerate() {
        let sy = if flip_v { h - 1 - row } else { row };
        line.copy_from_slice(&y[sy * stride..sy * stride + w]);
        if flip_h {
            line.reverse();
        }
    }
}

/// Билинейная выборка по одной оси: (индекс 0, индекс 1, вес второго из 256).
type Axis = Vec<(usize, usize, i32)>;

fn build_axis(src_len: usize, dst_len: usize) -> Axis {
    (0..dst_len)
        .map(|i| {
            let pos =
                ((i as f64 + 0.5) * src_len as f64 / dst_len as f64 - 0.5).clamp(0.0, (src_len - 1) as f64);
            let i0 = pos as usize;
            (i0, (i0 + 1).min(src_len - 1), ((pos - i0 as f64) * 256.0).round() as i32)
        })
        .collect()
}

/// Билинейное масштабирование NV12 с сохранением пропорций и чёрными полями.
#[derive(Default)]
pub struct Scaler {
    key: (usize, usize, usize, usize),
    axes: [Axis; 4],
}

impl Scaler {
    /// Вписывает NV12 sw×sh в кадр dw×dh. Все размеры чётные.
    pub fn fit(&mut self, src: &[u8], sw: usize, sh: usize, dst: &mut Vec<u8>, dw: usize, dh: usize) {
        dst.resize(yuv420_len(dw, dh), 0);
        if (sw, sh) == (dw, dh) {
            dst.copy_from_slice(&src[..yuv420_len(sw, sh)]);
            return;
        }
        let scale = (dw as f64 / sw as f64).min(dh as f64 / sh as f64);
        let even = |v: f64, max: usize| (((v / 2.0).round() as usize) * 2).clamp(2, max);
        let (fw, fh) = (even(sw as f64 * scale, dw), even(sh as f64 * scale, dh));
        let (x0, y0) = (((dw - fw) / 2) & !1, ((dh - fh) / 2) & !1);

        let key = (sw, sh, fw, fh);
        if self.key != key {
            self.axes = [
                build_axis(sw, fw),
                build_axis(sh, fh),
                build_axis(sw / 2, fw / 2),
                build_axis(sh / 2, fh / 2),
            ];
            self.key = key;
        }
        if (fw, fh) != (dw, dh) {
            fill_black(dst, dw * dh);
        }
        let (sy, suv) = src.split_at(sw * sh);
        let (dy, duv) = dst.split_at_mut(dw * dh);
        let [ax, ay, cx, cy] = &self.axes;
        scale_plane::<1>(sy, sw, dy, dw, (x0, y0), ax, ay);
        scale_plane::<2>(suv, sw, duv, dw, (x0, y0 / 2), cx, cy);
    }
}

/// `offset` — (байт в строке, строка) левого верхнего угла результата.
fn scale_plane<const N: usize>(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    offset: (usize, usize),
    ax: &Axis,
    ay: &Axis,
) {
    for (row, &(sy0, sy1, wy)) in ay.iter().enumerate() {
        let r0 = &src[sy0 * src_stride..(sy0 + 1) * src_stride];
        let r1 = &src[sy1 * src_stride..(sy1 + 1) * src_stride];
        let start = (offset.1 + row) * dst_stride + offset.0;
        let line = &mut dst[start..start + ax.len() * N];
        for (px, &(sx0, sx1, wx)) in line.chunks_exact_mut(N).zip(ax) {
            for (c, out) in px.iter_mut().enumerate() {
                let (i0, i1) = (sx0 * N + c, sx1 * N + c);
                let a = r0[i0] as i32 * (256 - wx) + r0[i1] as i32 * wx;
                let b = r1[i0] as i32 * (256 - wx) + r1[i1] as i32 * wx;
                *out = ((a * (256 - wy) + b * wy + 32768) >> 16) as u8;
            }
        }
    }
}

/// Чёрный кадр 4:2:0 (ограниченный диапазон); подходит и для NV12, и для I420.
pub fn fill_black(dst: &mut [u8], luma_len: usize) {
    let (y, c) = dst.split_at_mut(luma_len);
    y.fill(16);
    c.fill(128);
}

pub fn fill_black_yuy2(dst: &mut [u8]) {
    for px in dst.chunks_exact_mut(2) {
        px.copy_from_slice(&[16, 128]);
    }
}

/// NV12 → I420 (Y, U, V подряд).
pub fn nv12_to_i420(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let ysize = w * h;
    dst[..ysize].copy_from_slice(&src[..ysize]);
    let (u, v) = dst[ysize..yuv420_len(w, h)].split_at_mut(ysize / 4);
    for ((uv, u), v) in src[ysize..yuv420_len(w, h)].chunks_exact(2).zip(u).zip(v) {
        *u = uv[0];
        *v = uv[1];
    }
}

/// NV12 → YUY2 (Y0 U Y1 V).
pub fn nv12_to_yuy2(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let (y, uv) = src.split_at(w * h);
    for (row, line) in dst.chunks_exact_mut(w * 2).take(h).enumerate() {
        let yr = &y[row * w..(row + 1) * w];
        let cr = &uv[row / 2 * w..(row / 2 + 1) * w];
        for ((px, y), c) in line.chunks_exact_mut(4).zip(yr.chunks_exact(2)).zip(cr.chunks_exact(2)) {
            px.copy_from_slice(&[y[0], c[0], y[1], c[1]]);
        }
    }
}

/// NV12 → RGBA dw×dh методом ближайшего соседа (превью).
pub fn nv12_to_rgba_scaled(src: &[u8], sw: usize, sh: usize, dst: &mut Vec<u8>, dw: usize, dh: usize) {
    dst.resize(dw * dh * 4, 0);
    let (luma, chroma) = src.split_at(sw * sh);
    for (y, line) in dst.chunks_exact_mut(dw * 4).enumerate() {
        let sy = y * sh / dh;
        let yr = &luma[sy * sw..(sy + 1) * sw];
        let cr = &chroma[sy / 2 * sw..(sy / 2 + 1) * sw];
        for (x, px) in line.chunks_exact_mut(4).enumerate() {
            let sx = x * sw / dw;
            let c = 298 * (yr[sx] as i32 - 16) + 128;
            let d = cr[sx & !1] as i32 - 128;
            let e = cr[sx | 1] as i32 - 128;
            let clamp = |v: i32| (v >> 8).clamp(0, 255) as u8;
            px.copy_from_slice(&[clamp(c + 409 * e), clamp(c - 100 * d - 208 * e), clamp(c + 516 * d), 255]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Кадр I420 с уникальными значениями; шаг строк больше ширины.
    struct Frame {
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
    }
    const PAD: usize = 3;

    fn frame(w: usize, h: usize) -> Frame {
        let plane = |w: usize, h: usize, base: usize| {
            (0..(w + PAD) * h).map(|i| (base + i % (w + PAD) + (i / (w + PAD)) * 16) as u8).collect()
        };
        Frame { y: plane(w, h, 0), u: plane(w / 2, h / 2, 100), v: plane(w / 2, h / 2, 200) }
    }

    fn i420(f: &Frame, w: usize) -> Source<'_> {
        Source::I420 { y: &f.y, u: &f.u, v: &f.v, ys: w + PAD, us: w / 2 + PAD, vs: w / 2 + PAD }
    }

    #[test]
    fn identity_and_flips() {
        let (w, h) = (4, 4);
        let f = frame(w, h);
        let mut c = Composer::default();
        let mut out = Vec::new();
        c.compose(i420(&f, w), w, h, &mut out, 0, false);
        assert_eq!(&out[..8], &[0, 1, 2, 3, 16, 17, 18, 19]);
        assert_eq!(&out[16..20], &[100, 200, 101, 201]);
        c.compose(i420(&f, w), w, h, &mut out, 0, true);
        assert_eq!(&out[..4], &[3, 2, 1, 0]);
        assert_eq!(&out[16..20], &[101, 201, 100, 200]);
        c.compose(i420(&f, w), w, h, &mut out, 180, false);
        assert_eq!(&out[..4], &[51, 50, 49, 48]);
        c.compose(i420(&f, w), w, h, &mut out, 180, true);
        assert_eq!(&out[..4], &[48, 49, 50, 51]);
    }

    #[test]
    fn quarter_turns() {
        // квадратный кадр: масштабирования нет, поворот виден точно
        let (w, h) = (4, 4);
        let f = frame(w, h);
        let mut c = Composer::default();
        let mut out = Vec::new();
        let mut first_row = |rot, mirror| {
            c.compose(i420(&f, w), w, h, &mut out, rot, mirror);
            (out[..4].to_vec(), out[16..20].to_vec())
        };
        assert_eq!(first_row(90, false), (vec![48, 32, 16, 0], vec![116, 216, 100, 200]));
        assert_eq!(first_row(90, true), (vec![0, 16, 32, 48], vec![100, 200, 116, 216]));
        assert_eq!(first_row(270, false), (vec![3, 19, 35, 51], vec![101, 201, 117, 217]));
        assert_eq!(first_row(270, true), (vec![51, 35, 19, 3], vec![117, 217, 101, 201]));
    }

    #[test]
    fn nv12_source_equals_i420_source() {
        let (w, h) = (64, 36);
        let f = frame(w, h);
        let (mut a, mut b, mut packed) = (Vec::new(), Vec::new(), Vec::new());
        let mut c = Composer::default();
        c.compose(i420(&f, w), w, h, &mut packed, 0, false);
        let (y, uv) = packed.split_at(w * h);
        for rot in [0, 90, 180, 270] {
            for mirror in [false, true] {
                c.compose(i420(&f, w), w, h, &mut a, rot, mirror);
                c.compose(Source::Nv12 { y, uv, ys: w, uvs: w }, w, h, &mut b, rot, mirror);
                assert!(a == b, "rot {rot} mirror {mirror}");
            }
        }
    }

    #[test]
    fn portrait_is_letterboxed() {
        let (w, h) = (1920, 1080);
        let y = vec![200u8; w * h];
        let uv = vec![90u8; w * h / 2];
        let mut out = Vec::new();
        Composer::default().compose(
            Source::Nv12 { y: &y, uv: &uv, ys: w, uvs: w },
            w,
            h,
            &mut out,
            90,
            false,
        );
        let mid = h / 2 * w;
        assert_eq!((out[mid], out[mid + w / 2], out[mid + w - 1]), (16, 200, 16));
        let content = out[mid..mid + w].iter().filter(|&&p| p == 200).count();
        assert!((606..=608).contains(&content), "{content}");
        let cmid = w * h + h / 4 * w;
        assert_eq!((out[cmid], out[cmid + w / 2]), (128, 90));
    }

    #[test]
    fn scaling_flat_frame_keeps_colour() {
        let mut src = vec![77u8; yuv420_len(1280, 720)];
        src[1280 * 720..].fill(140);
        let mut out = Vec::new();
        Scaler::default().fit(&src, 1280, 720, &mut out, 1920, 1080);
        assert!(out[..1920 * 1080].iter().all(|&v| v == 77));
        assert!(out[1920 * 1080..].iter().all(|&v| v == 140));
    }

    #[test]
    fn packed_formats() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8, 50, 60, 51, 61];
        let mut i = [0; 12];
        nv12_to_i420(&src, 4, 2, &mut i);
        assert_eq!(i, [1, 2, 3, 4, 5, 6, 7, 8, 50, 51, 60, 61]);
        let mut y = [0; 16];
        nv12_to_yuy2(&src, 4, 2, &mut y);
        assert_eq!(y, [1, 50, 2, 60, 3, 51, 4, 61, 5, 50, 6, 60, 7, 51, 8, 61]);
    }

    #[test]
    fn preview_colours() {
        let mut out = Vec::new();
        nv12_to_rgba_scaled(&[16, 16, 16, 16, 128, 128], 2, 2, &mut out, 1, 1);
        assert_eq!(out, [0, 0, 0, 255]);
        nv12_to_rgba_scaled(&[235, 235, 235, 235, 128, 128], 2, 2, &mut out, 1, 1);
        assert_eq!(out, [255, 255, 255, 255]);
        nv12_to_rgba_scaled(&[81, 81, 81, 81, 90, 240], 2, 2, &mut out, 1, 1); // красный
        assert!(out[0] > 250 && out[1] < 5 && out[2] < 5, "{out:?}");
    }
}
