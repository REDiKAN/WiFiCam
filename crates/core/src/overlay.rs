//! Наложение прозрачного слоя (текст, рамка, водяной знак) на кадр NV12.

const TILE: usize = 32;

/// Слой, подготовленный к быстрому наложению: пересчитан в YUV, пустые участки пропускаются.
#[derive(Default)]
pub struct Layer {
    w: usize,
    h: usize,
    y: Vec<u8>,
    a: Vec<u8>,
    /// Пары U, V и непрозрачность для каждого блока 2×2.
    uv: Vec<[u8; 2]>,
    ca: Vec<u8>,
    tiles: Vec<(usize, usize)>,
}

fn luma([r, g, b]: [i32; 3]) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

fn chroma([r, g, b]: [i32; 3]) -> [u8; 2] {
    [
        (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8,
        (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8,
    ]
}

fn mix(below: u8, above: u8, alpha: u8) -> u8 {
    let (b, a, k) = (below as u32, above as u32, alpha as u32);
    ((b * (255 - k) + a * k + 127) / 255) as u8
}

impl Layer {
    /// `rgba` — изображение `w`×`h` (чётные размеры) без предумноженной прозрачности.
    pub fn new(rgba: &[u8], w: usize, h: usize) -> Self {
        assert!(w % 2 == 0 && h % 2 == 0 && rgba.len() == w * h * 4);
        let px = |x: usize, y: usize| -> [i32; 4] {
            let i = (y * w + x) * 4;
            std::array::from_fn(|c| rgba[i + c] as i32)
        };
        let mut l = Self { w, h, ..Self::default() };
        for ty in (0..h).step_by(TILE) {
            for tx in (0..w).step_by(TILE) {
                let xs = tx..(tx + TILE).min(w);
                if (ty..(ty + TILE).min(h)).any(|y| xs.clone().any(|x| px(x, y)[3] != 0)) {
                    l.tiles.push((tx, ty));
                }
            }
        }
        if l.tiles.is_empty() {
            return l;
        }
        l.y = vec![0; w * h];
        l.a = vec![0; w * h];
        l.uv = vec![[0; 2]; w * h / 4];
        l.ca = vec![0; w * h / 4];
        for &(tx, ty) in &l.tiles {
            for y in (ty..(ty + TILE).min(h)).step_by(2) {
                for x in (tx..(tx + TILE).min(w)).step_by(2) {
                    let (mut sum, mut alpha) = ([0; 3], 0);
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let [r, g, b, a] = px(x + dx, y + dy);
                        let i = (y + dy) * w + x + dx;
                        l.y[i] = luma([r, g, b]);
                        l.a[i] = a as u8;
                        // цвет прозрачных точек не должен попадать в средний
                        sum = [sum[0] + r * a, sum[1] + g * a, sum[2] + b * a];
                        alpha += a;
                    }
                    if alpha > 0 {
                        let i = y / 2 * (w / 2) + x / 2;
                        l.uv[i] = chroma(sum.map(|c| c / alpha));
                        l.ca[i] = ((alpha + 2) / 4) as u8;
                    }
                }
            }
        }
        l
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// Накладывает слой на кадр того же размера.
    pub fn blend(&self, nv12: &mut [u8]) {
        self.blend_at(nv12, self.size(), (0, 0));
    }

    /// Накладывает слой на кадр `frame` левым верхним углом в точку `at` (чётную); слой должен помещаться.
    pub fn blend_at(&self, nv12: &mut [u8], frame: (usize, usize), at: (usize, usize)) {
        let (w, h) = (self.w, self.h);
        assert!(at.0 + w <= frame.0 && at.1 + h <= frame.1 && at.0 % 2 == 0 && at.1 % 2 == 0);
        assert_eq!(nv12.len(), frame.0 * frame.1 * 3 / 2);
        let (luma, chroma) = nv12.split_at_mut(frame.0 * frame.1);
        for &(tx, ty) in &self.tiles {
            let (right, bottom) = ((tx + TILE).min(w), (ty + TILE).min(h));
            for y in ty..bottom {
                let row = y * w + tx..y * w + right;
                let start = (at.1 + y) * frame.0 + at.0 + tx;
                let dst = &mut luma[start..start + row.len()];
                for ((d, s), a) in dst.iter_mut().zip(&self.y[row.clone()]).zip(&self.a[row]) {
                    *d = mix(*d, *s, *a);
                }
            }
            for y in ty / 2..bottom / 2 {
                let row = y * (w / 2) + tx / 2..y * (w / 2) + right / 2;
                let start = (at.1 / 2 + y) * frame.0 + at.0 + tx;
                let dst = &mut chroma[start..start + row.len() * 2];
                for ((d, s), a) in dst.chunks_exact_mut(2).zip(&self.uv[row.clone()]).zip(&self.ca[row]) {
                    d[0] = mix(d[0], s[0], *a);
                    d[1] = mix(d[1], s[1], *a);
                }
            }
        }
    }
}

/// Убирает цвет.
pub fn grayscale(nv12: &mut [u8], w: usize, h: usize) {
    nv12[w * h..].fill(128);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blends_only_visible_pixels() {
        let (w, h) = (70, 40);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 10..12 {
            for x in 66..68 {
                rgba[(y * w + x) * 4..][..4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        rgba[0..4].copy_from_slice(&[255, 0, 0, 128]);
        let layer = Layer::new(&rgba, w, h);
        assert_eq!(layer.tiles, [(0, 0), (64, 0)]);
        let mut f = vec![16u8; w * h];
        f.resize(w * h * 3 / 2, 128);
        let before = f.clone();
        layer.blend(&mut f);
        assert_eq!(f[10 * w + 66], 235);
        assert_eq!(f[10 * w + 68], 16);
        assert_eq!(f[0], 49); // половина между 16 и 82
        assert!(f[w * h + 1] > 135, "красный виден в V");
        // остальное не изменилось
        let changed = f.iter().zip(&before).filter(|(a, b)| a != b).count();
        assert_eq!(changed, 1 + 4 + 2);
        grayscale(&mut f, w, h);
        assert!(f[w * h..].iter().all(|v| *v == 128));
    }

    #[test]
    fn empty_layer_is_free() {
        let l = Layer::new(&[0; 64 * 64 * 4], 64, 64);
        let mut f = vec![7; 64 * 64 * 3 / 2];
        l.blend(&mut f);
        assert!(l.tiles.is_empty() && f.iter().all(|v| *v == 7) && l.size() == (64, 64));
    }
}
