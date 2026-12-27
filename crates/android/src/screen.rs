//! Экран статуса: несколько строк текста, нарисованных прямо в окно.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;
use std::mem::MaybeUninit;

pub type Color = [u8; 3];

pub const BACKGROUND: Color = [0x0E, 0x11, 0x17];

pub struct Line {
    pub text: String,
    /// Размер в dp.
    pub size: f32,
    pub color: Color,
    /// Отступ сверху в dp.
    pub gap: f32,
    pub bold: bool,
    /// Кнопка: белый текст на прямоугольнике цвета `color`.
    pub button: Option<Button>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Disconnect,
    Allow,
    Deny,
    /// Забыть сопряжённые компьютеры.
    Forget,
}

/// Прямоугольник кнопки в пикселях окна: левый верхний и правый нижний углы.
pub type Area = [f32; 4];

/// Поля кнопки вокруг текста, dp.
const BUTTON_PADDING: (f32, f32) = (28.0, 12.0);

pub struct Screen {
    font: Option<FontVec>,
}

impl Screen {
    pub fn new() -> Self {
        let font = load_font();
        if font.is_none() {
            log::error!("no usable system font");
        }
        Self { font }
    }

    /// Рисует строки по центру окна и возвращает места кнопок. `scale` — пикселей в dp.
    pub fn draw(
        &self,
        window: &NativeWindow,
        scale: f32,
        lines: &[Line],
    ) -> std::io::Result<Vec<(Button, Area)>> {
        window.set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM))?;
        let mut guard = window.lock(None)?;
        let (w, h, stride) = (guard.width(), guard.height(), guard.stride());
        let Some(bytes) = guard.bytes() else { return Ok(Vec::new()) };
        let px = |c: Color| [c[0], c[1], c[2], 255].map(MaybeUninit::new);
        for p in bytes.chunks_exact_mut(4) {
            p.copy_from_slice(&px(BACKGROUND));
        }
        let Some(font) = &self.font else { return Ok(Vec::new()) };

        let max_width = w as f32 - 64.0 * scale;
        let rows: Vec<(f32, &Line, String)> = lines
            .iter()
            .flat_map(|l| {
                wrap(font, l.size * scale, &l.text, max_width)
                    .into_iter()
                    .enumerate()
                    .map(move |(i, t)| (if i == 0 { l.gap * scale } else { 0.0 }, l, t))
            })
            .collect();
        let pad_y = |l: &Line| if l.button.is_some() { BUTTON_PADDING.1 * scale } else { 0.0 };
        let total: f32 =
            rows.iter().map(|(gap, l, _)| gap + line_height(font, l.size * scale) + 2.0 * pad_y(l)).sum();
        let mut buttons = Vec::new();
        let mut y = ((h as f32 - total) / 2.0).max(0.0);
        for (gap, line, text) in &rows {
            let size = line.size * scale;
            y += gap + pad_y(line);
            let baseline = y + font.as_scaled(size).ascent();
            let x = (w as f32 - text_width(font, size, text)) / 2.0;
            if let Some(button) = line.button {
                let (px_x, px_y) = (BUTTON_PADDING.0 * scale, pad_y(line));
                let right = x + text_width(font, size, text) + px_x;
                let area = [x - px_x, y - px_y, right, y + line_height(font, size) + px_y];
                fill_rounded(area, 10.0 * scale, w, h, |px_x, px_y| {
                    let i = (px_y * stride + px_x) * 4;
                    bytes[i..i + 4].copy_from_slice(&px(line.color));
                });
                buttons.push((button, area));
            }
            let color = if line.button.is_some() { [0xFF; 3] } else { line.color };
            // системный шрифт обычный, жирность имитируется сдвигом на долю пикселя
            let passes = if line.bold { 2 } else { 1 };
            for pass in 0..passes {
                let x = x + pass as f32 * size / 30.0;
                glyphs(font, size, text, x, baseline, |gx, gy, coverage| {
                    if gx < 0 || gy < 0 || gx as usize >= w || gy as usize >= h {
                        return;
                    }
                    let i = (gy as usize * stride + gx as usize) * 4;
                    for (c, target) in color.iter().enumerate() {
                        // SAFETY: буфер полностью закрашен фоном выше.
                        let old = unsafe { bytes[i + c].assume_init() } as f32;
                        let new = old + (*target as f32 - old) * coverage.min(1.0);
                        bytes[i + c] = MaybeUninit::new(new as u8);
                    }
                });
            }
            y += line_height(font, size) + pad_y(line);
        }
        Ok(buttons)
    }
}

/// Пиксели прямоугольника со скруглёнными углами, которые попадают в окно.
fn fill_rounded(area: Area, radius: f32, w: usize, h: usize, mut put: impl FnMut(usize, usize)) {
    let [left, top, right, bottom] = area;
    for y in top.max(0.0) as usize..(bottom.max(0.0) as usize).min(h) {
        for x in left.max(0.0) as usize..(right.max(0.0) as usize).min(w) {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = (left + radius - fx).max(fx - (right - radius)).max(0.0);
            let dy = (top + radius - fy).max(fy - (bottom - radius)).max(0.0);
            if dx * dx + dy * dy <= radius * radius {
                put(x, y);
            }
        }
    }
}

/// Системный шрифт с кириллицей.
fn load_font() -> Option<FontVec> {
    let usable = |path: &std::path::Path| {
        let font = FontVec::try_from_vec(std::fs::read(path).ok()?).ok()?;
        ['W', 'Ж', 'я'].iter().all(|&c| font.glyph_id(c).0 != 0).then_some(font)
    };
    let dir = std::path::Path::new("/system/fonts");
    ["Roboto-Regular.ttf", "RobotoStatic-Regular.ttf", "NotoSans-Regular.ttf", "DroidSans.ttf"]
        .iter()
        .find_map(|n| usable(&dir.join(n)))
        .or_else(|| {
            let mut all: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
            all.sort();
            all.iter().filter(|p| p.extension().is_some_and(|e| e == "ttf")).find_map(|p| usable(p))
        })
}

fn line_height(font: &FontVec, size: f32) -> f32 {
    let f = font.as_scaled(size);
    f.height() + f.line_gap()
}

fn text_width(font: &FontVec, size: f32, text: &str) -> f32 {
    let f = font.as_scaled(size);
    let mut prev = None;
    text.chars()
        .map(|c| {
            let id = f.glyph_id(c);
            let kern = prev.replace(id).map_or(0.0, |p| f.kern(p, id));
            kern + f.h_advance(id)
        })
        .sum()
}

fn wrap(font: &FontVec, size: f32, text: &str, max_width: f32) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if !line.is_empty() && text_width(font, size, &candidate) > max_width {
                out.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = candidate;
            }
        }
        out.push(line);
    }
    out
}

fn glyphs(font: &FontVec, size: f32, text: &str, mut x: f32, y: f32, mut put: impl FnMut(i32, i32, f32)) {
    let f = font.as_scaled(size);
    let mut prev = None;
    for c in text.chars() {
        let id = f.glyph_id(c);
        x += prev.replace(id).map_or(0.0, |p| f.kern(p, id));
        let glyph = id.with_scale_and_position(PxScale::from(size), ab_glyph::point(x, y));
        if let Some(outline) = font.outline_glyph(glyph) {
            let origin = outline.px_bounds().min;
            outline.draw(|gx, gy, cov| put(origin.x as i32 + gx as i32, origin.y as i32 + gy as i32, cov));
        }
        x += f.h_advance(id);
    }
}
