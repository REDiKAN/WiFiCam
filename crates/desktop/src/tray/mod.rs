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
    pub status: &'static str,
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

#[cfg(test)]
mod tests {
    #[test]
    fn icon_shape() {
        let i = super::icon();
        let px = |x: usize, y: usize| &i[(y * super::ICON_SIZE + x) * 4..][..4];
        assert_eq!((px(0, 0)[3], px(32, 4)), (0, &[59, 123, 255, 255][..]));
        assert_eq!(px(32, 15), [255; 4]);
    }
}
