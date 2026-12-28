//! Значок в трее: StatusNotifierItem на Linux, Shell_NotifyIcon на Windows.

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(windows)]
pub use platform::register_hotkey;
pub use platform::{available, Tray};

use wificam_core::lang::Lang;

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub lang: Lang,
    pub shutter: bool,
    pub mirror: bool,
    pub recording: bool,
    /// Есть что записывать.
    pub can_record: bool,
    /// Имя второго телефона.
    pub second: Option<String>,
    pub can_switch: bool,
    pub badge: Badge,
    pub status: String,
}

impl State {
    fn switch_label(&self) -> Option<String> {
        let name = self.second.as_ref()?;
        Some(format!("{} «{name}»", self.lang.pick("Показать", "Switch to")))
    }

    fn record_label(&self) -> &'static str {
        match self.recording {
            true => self.lang.pick("Остановить запись", "Stop recording"),
            false => self.lang.pick("Начать запись", "Start recording"),
        }
    }
}

/// Метка в углу значка.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Badge {
    #[default]
    None,
    Recording,
    Shutter,
    Paused,
}

pub const ICON_SIZE: usize = 64;

/// Значок программы (RGBA): синий квадрат с объективом.
pub fn icon() -> Vec<u8> {
    let n = ICON_SIZE as f32;
    let c = n / 2.0;
    let mut out = Vec::with_capacity(ICON_SIZE * ICON_SIZE * 4);
    // непрозрачность точки на расстоянии d от границы фигуры (внутри — отрицательное)
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let (px, py) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let radius = 14.0;
            let (qx, qy) = (px.abs() - (c - 2.0 - radius), py.abs() - (c - 2.0 - radius));
            let square = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let r = px.hypot(py);
            let mut color = [59.0, 123.0, 255.0];
            for (edge, layer) in [(20.0, [255.0; 3]), (14.0, [22.0, 27.0, 36.0]), (6.0, [76.0, 141.0, 255.0])]
            {
                let k = cover(r - edge);
                for (c, l) in color.iter_mut().zip(layer) {
                    *c += (l - *c) * k;
                }
            }
            out.extend(color.map(|v| v as u8));
            out.push((cover(square) * 255.0) as u8);
        }
    }
    out
}

/// Значок с меткой: красный круг с точкой, тёмный с крестиком или жёлтый с двумя полосами.
pub fn icon_with(badge: Badge) -> Vec<u8> {
    let mut out = icon();
    let (white, dark) = ([255.0; 3], [31.0, 41.0, 55.0]);
    let (fill, sign) = match badge {
        Badge::None => return out,
        Badge::Recording => ([229.0, 72.0, 77.0], white),
        Badge::Shutter => (dark, white),
        Badge::Paused => ([240.0, 180.0, 60.0], dark),
    };
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    for (i, p) in out.chunks_exact_mut(4).enumerate() {
        // от центра метки
        let x = (i % ICON_SIZE) as f32 + 0.5 - 43.0;
        let y = (i / ICON_SIZE) as f32 + 0.5 - 43.0;
        let r = x.hypot(y);
        let shape = match badge {
            Badge::Recording => r - 7.0,
            Badge::Shutter => {
                // расстояние до ближайшей из двух диагоналей
                let line = (x.abs() - y.abs()).abs() / std::f32::consts::SQRT_2 - 2.6;
                line.max(x.abs().max(y.abs()) - 9.0)
            }
            _ => ((x.abs() - 5.5).abs() - 3.0).max(y.abs() - 9.5),
        };
        for (edge, color) in [(21.0, white), (17.5, fill)] {
            let k = cover(r - edge);
            for (c, l) in p.iter_mut().zip(color) {
                *c = (*c as f32 + (l - *c as f32) * k) as u8;
            }
        }
        p[3] = p[3].max((cover(r - 21.0) * 255.0) as u8);
        let k = cover(shape);
        for (c, l) in p.iter_mut().zip(sign) {
            *c = (*c as f32 + (l - *c as f32) * k) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badges() {
        let px = |b, x: usize, y: usize| icon_with(b)[(y * ICON_SIZE + x) * 4..][..4].to_vec();
        assert_eq!(icon_with(Badge::None), icon());
        assert_eq!(
            (px(Badge::Recording, 43, 43), px(Badge::Recording, 43, 31)),
            (vec![255; 4], vec![229, 72, 77, 255])
        );
        assert_eq!(
            (px(Badge::Shutter, 43, 43), px(Badge::Shutter, 43, 31)),
            (vec![255; 4], vec![31, 41, 55, 255])
        );
        assert_eq!(
            (px(Badge::Paused, 48, 43), px(Badge::Paused, 43, 43)),
            (vec![31, 41, 55, 255], vec![240, 180, 60, 255])
        );
        assert_eq!(
            px(Badge::Paused, 10, 20),
            icon()[(20 * ICON_SIZE + 10) * 4..][..4],
            "остальное не меняется"
        );
    }

    #[test]
    fn icon_shape() {
        let i = super::icon();
        let px = |x: usize, y: usize| &i[(y * super::ICON_SIZE + x) * 4..][..4];
        assert_eq!((px(0, 0)[3], px(32, 4)), (0, &[59, 123, 255, 255][..]));
        assert_eq!(px(32, 15), [255; 4]);
    }
}
