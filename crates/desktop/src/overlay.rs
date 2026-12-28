//! Оверлеи: часы, имя, рамка, водяной знак. Рисуются на ПК поверх готового кадра.
//! Координаты — проценты кадра, размеры заданы для высоты 1080.

use crate::settings::choice;
use crate::voice::{Graph, SignalgramSettings};
use ab_glyph::{Font, FontVec, PxScale, PxScaleFont, ScaleFont};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use wificam_core::overlay::{grayscale, Layer};

choice!(ClockMode {
    #[default]
    Off = "off",
    Time = "time",
    Date = "date",
    DateTime = "datetime",
});

choice!(FrameMode {
    #[default]
    None = "none",
    Thin = "frame1",
    Double = "frame2",
    Corners = "frame3",
    Custom = "custom",
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OverlaySettings {
    pub clock_mode: ClockMode,
    pub clock_x: f64,
    pub clock_y: f64,
    pub show_name: bool,
    pub name_text: String,
    pub show_surname: bool,
    pub surname_text: String,
    pub show_title: bool,
    pub title_text: String,
    pub name_x: f64,
    pub name_y: f64,
    pub frame_mode: FrameMode,
    pub custom_frame_path: String,
    pub show_watermark_image: bool,
    pub watermark_image_path: String,
    pub watermark_image_x: f64,
    pub watermark_image_y: f64,
    /// Проценты ширины кадра.
    pub watermark_image_width: f64,
    pub show_watermark_text: bool,
    pub watermark_text_value: String,
    pub watermark_text_x: f64,
    pub watermark_text_y: f64,
    pub black_and_white: bool,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            clock_mode: ClockMode::Off,
            clock_x: 2.0,
            clock_y: 2.0,
            show_name: false,
            name_text: String::new(),
            show_surname: false,
            surname_text: String::new(),
            show_title: false,
            title_text: String::new(),
            name_x: 2.0,
            name_y: 70.0,
            frame_mode: FrameMode::None,
            custom_frame_path: String::new(),
            show_watermark_image: false,
            watermark_image_path: String::new(),
            watermark_image_x: 82.0,
            watermark_image_y: 78.0,
            watermark_image_width: 15.0,
            show_watermark_text: false,
            watermark_text_value: String::new(),
            watermark_text_x: 74.0,
            watermark_text_y: 5.0,
            black_and_white: false,
        }
    }
}

impl OverlaySettings {
    pub fn normalize(&mut self) {
        for v in [
            &mut self.clock_x,
            &mut self.clock_y,
            &mut self.name_x,
            &mut self.name_y,
            &mut self.watermark_image_x,
            &mut self.watermark_image_y,
            &mut self.watermark_text_x,
            &mut self.watermark_text_y,
        ] {
            *v = v.clamp(0.0, 100.0);
        }
        self.watermark_image_width = self.watermark_image_width.clamp(3.0, 100.0);
    }

    /// Есть ли что рисовать: без оверлеев кадр не трогается.
    fn draws(&self) -> bool {
        self.clock_mode != ClockMode::Off
            || self.show_name
            || self.show_surname
            || self.show_title
            || self.frame_mode != FrameMode::None
            || self.show_watermark_image
            || self.show_watermark_text
    }
}

fn clock_text(mode: ClockMode) -> String {
    let format = match mode {
        ClockMode::Off => return String::new(),
        ClockMode::Time => "%H:%M:%S",
        ClockMode::Date => "%d.%m.%Y",
        ClockMode::DateTime => "%H:%M:%S  %d.%m.%Y",
    };
    chrono::Local::now().format(format).to_string()
}

struct Fonts {
    regular: FontVec,
    bold: FontVec,
    mono: FontVec,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Face {
    Regular,
    Bold,
    /// Все знаки одной ширины.
    Mono,
}

impl Face {
    fn font(self) -> &'static FontVec {
        match self {
            Face::Regular => &FONTS.regular,
            Face::Bold => &FONTS.bold,
            Face::Mono => &FONTS.mono,
        }
    }

    fn sized(self, size: f32) -> PxScaleFont<&'static FontVec> {
        let font = self.font();
        // размер шрифта — это em, а ab_glyph считает высоту строки
        let em = font.units_per_em().unwrap_or(1000.0);
        font.as_scaled(PxScale::from(size * font.height_unscaled() / em))
    }
}

pub fn line_height(face: Face, size: f32) -> f32 {
    face.sized(size).height()
}

pub fn text_width(text: &str, face: Face, size: f32) -> f32 {
    let font = face.sized(size);
    let mut last = None;
    text.chars()
        .map(|c| {
            let id = font.glyph_id(c);
            last.replace(id).map_or(0.0, |l| font.kern(l, id)) + font.h_advance(id)
        })
        .sum()
}

/// Системный шрифт без засечек; если его нет — тот, что встроен в интерфейс.
static FONTS: LazyLock<Fonts> = LazyLock::new(|| {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let load = |names: &[&'static str], generic, weight| {
        for family in names.iter().map(|n| fontdb::Family::Name(n)).chain([generic]) {
            let query = fontdb::Query { families: &[family], weight, ..Default::default() };
            let font = db.query(&query).and_then(|id| {
                db.with_face_data(id, |data, i| FontVec::try_from_vec_and_index(data.to_vec(), i).ok())?
            });
            if let Some(f) = font.filter(|f| "Жя9".chars().all(|c| f.glyph_id(c).0 != 0)) {
                return f;
            }
        }
        let built_in = eframe::egui::FontDefinitions::default();
        FontVec::try_from_vec((*built_in.font_data["Ubuntu-Light"].font).as_ref().to_vec())
            .expect("built-in font")
    };
    const SANS: [&str; 7] =
        ["Segoe UI", "Inter", "Noto Sans", "Roboto", "DejaVu Sans", "Liberation Sans", "Arial"];
    const MONO: [&str; 4] = ["Consolas", "Noto Sans Mono", "DejaVu Sans Mono", "Liberation Mono"];
    Fonts {
        regular: load(&SANS, fontdb::Family::SansSerif, fontdb::Weight::NORMAL),
        bold: load(&SANS, fontdb::Family::SansSerif, fontdb::Weight::BOLD),
        mono: load(&MONO, fontdb::Family::Monospace, fontdb::Weight::BOLD),
    }
});

/// Рисование на прозрачном холсте.
pub struct Canvas {
    w: usize,
    h: usize,
    pub rgba: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, rgba: vec![0; w * h * 4] }
    }

    /// Обычное наложение «поверх» без предумножения.
    fn put(&mut self, x: i64, y: i64, color: [u8; 3], alpha: f32) {
        let inside = (0..self.w as i64).contains(&x) && (0..self.h as i64).contains(&y);
        let a = alpha.clamp(0.0, 1.0);
        if !inside || a <= 0.0 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 4;
        let px = &mut self.rgba[i..i + 4];
        let below = px[3] as f32 / 255.0 * (1.0 - a);
        let total = a + below;
        for (p, c) in px.iter_mut().zip(color) {
            *p = ((c as f32 * a + *p as f32 * below) / total).round() as u8;
        }
        px[3] = (total * 255.0).round() as u8;
    }

    /// Прямоугольник со сглаженными краями.
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        let cover =
            |p: i64, from: f32, to: f32| (to.min(p as f32 + 1.0) - from.max(p as f32)).clamp(0.0, 1.0);
        for py in y.floor() as i64..(y + h).ceil() as i64 {
            for px in x.floor() as i64..(x + w).ceil() as i64 {
                self.put(px, py, [255; 3], alpha * cover(px, x, x + w) * cover(py, y, y + h));
            }
        }
    }

    /// Рамка: линия толщиной `t`, проходящая на расстоянии `m` от края.
    fn border(&mut self, m: f32, t: f32, alpha: f32) {
        let (w, h) = (self.w as f32, self.h as f32);
        let (a, inner) = (m - t / 2.0, h - 2.0 * m - t);
        self.rect(a, a, w - 2.0 * a, t, alpha);
        self.rect(a, h - a - t, w - 2.0 * a, t, alpha);
        self.rect(a, a + t, t, inner, alpha);
        self.rect(w - a - t, a + t, t, inner, alpha);
    }

    /// Белый текст с тенью; `(x, y)` — левый верхний угол. Возвращает высоту строки.
    fn text(&mut self, text: &str, bold: bool, size: f32, (x, y): (f32, f32), alpha: u8) -> f32 {
        let face = if bold { Face::Bold } else { Face::Regular };
        let offset = (size * 0.06).max(1.5);
        let alpha = alpha as f32 / 255.0;
        for (d, color, alpha) in [(offset, [0; 3], alpha.min(190.0 / 255.0)), (0.0, [255; 3], alpha)] {
            self.line(text, face, size, (x + d, y + d), color, alpha);
        }
        line_height(face, size)
    }

    /// Строка без тени; `(x, y)` — левый верхний угол.
    pub fn line(
        &mut self,
        text: &str,
        face: Face,
        size: f32,
        (x, y): (f32, f32),
        color: [u8; 3],
        alpha: f32,
    ) {
        let font = face.sized(size);
        let mut pen = x;
        let mut last = None;
        for c in text.chars() {
            let id = font.glyph_id(c);
            if let Some(l) = last.replace(id) {
                pen += font.kern(l, id);
            }
            let glyph = id.with_scale_and_position(font.scale(), ab_glyph::point(pen, y + font.ascent()));
            pen += font.h_advance(id);
            if let Some(outline) = font.outline_glyph(glyph) {
                let min = outline.px_bounds().min;
                outline.draw(|gx, gy, cover| {
                    self.put(min.x as i64 + gx as i64, min.y as i64 + gy as i64, color, cover * alpha);
                });
            }
        }
    }

    pub fn image(&mut self, image: &RgbaImage, x: f32, y: f32, w: f32, h: f32) {
        let (iw, ih) = (w.round() as u32, h.round() as u32);
        if iw == 0 || ih == 0 || iw > 8192 || ih > 8192 {
            return;
        }
        let scaled = image::imageops::resize(image, iw, ih, image::imageops::FilterType::Triangle);
        let (x, y) = (x.round() as i64, y.round() as i64);
        for (px, py, c) in scaled.enumerate_pixels() {
            let [r, g, b, a] = c.0;
            self.put(x + px as i64, y + py as i64, [r, g, b], a as f32 / 255.0);
        }
    }
}

/// Картинка с диска; читается один раз на каждый путь.
#[derive(Default)]
pub struct Picture {
    path: String,
    image: Option<RgbaImage>,
}

impl Picture {
    pub fn load(&mut self, path: &str) -> Option<&RgbaImage> {
        if self.path != path {
            self.path = path.into();
            self.image = open_image(path);
        }
        self.image.as_ref()
    }
}

/// `None` — файла нет или это не картинка.
pub fn open_image(path: &str) -> Option<RgbaImage> {
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    Some(reader.decode().ok()?.into_rgba8()).filter(|i| i.width() > 0 && i.height() > 0)
}

/// Накладывает оверлеи на кадры. Слой перерисовывается, только когда что-то изменилось.
#[derive(Default)]
pub struct Overlay {
    settings: OverlaySettings,
    clock: String,
    layer: Option<Layer>,
    frame: Picture,
    watermark: Picture,
    signalgram: SignalgramSettings,
    graph: Graph,
}

impl Overlay {
    pub fn set_signalgram(&mut self, settings: &SignalgramSettings) {
        self.signalgram = settings.clone();
    }

    pub fn set(&mut self, settings: &OverlaySettings) {
        if self.settings != *settings {
            self.settings = settings.clone();
            self.layer = None;
        }
    }

    pub fn apply(&mut self, nv12: &mut [u8], w: usize, h: usize) {
        if self.settings.draws() {
            let clock = clock_text(self.settings.clock_mode);
            if clock != self.clock {
                self.clock = clock;
                self.layer = None;
            }
            let layer = match self.layer.take().filter(|l| l.size() == (w, h)) {
                Some(l) => l,
                None => Layer::new(&self.render(w, h).rgba, w, h),
            };
            layer.blend(nv12);
            self.layer = Some(layer);
        }
        self.graph.apply(&self.signalgram, nv12, w, h);
        if self.settings.black_and_white {
            grayscale(nv12, w, h);
        }
    }

    fn render(&mut self, w: usize, h: usize) -> Canvas {
        let mut c = Canvas::new(w, h);
        let o = &self.settings;
        let (wf, hf) = (w as f32, h as f32);
        let s = hf / 1080.0;
        let at = |x: f64, y: f64| (x as f32 / 100.0 * wf, y as f32 / 100.0 * hf);

        match o.frame_mode {
            FrameMode::None => {}
            FrameMode::Thin => c.border(14.0 * s, 7.0 * s, 0.84),
            FrameMode::Double => {
                c.border(12.0 * s, 9.0 * s, 0.88);
                c.border(30.0 * s, 3.5 * s, 0.67);
            }
            FrameMode::Corners => {
                let (m, len, t) = (22.0 * s, 120.0 * s, 14.0 * s);
                for (x, y) in [(m, m), (wf - m - len, m), (m, hf - m - t), (wf - m - len, hf - m - t)] {
                    c.rect(x, y, len, t, 0.88);
                }
                // без углов: там уже есть горизонтальная часть
                for (x, y) in [(m, m + t), (wf - m - t, m + t), (m, hf - m - len), (wf - m - t, hf - m - len)]
                {
                    c.rect(x, y, t, len - t, 0.88);
                }
            }
            FrameMode::Custom => {
                if let Some(image) = self.frame.load(&o.custom_frame_path) {
                    c.image(image, 0.0, 0.0, wf, hf);
                }
            }
        }
        if !self.clock.is_empty() {
            c.text(&self.clock, true, 42.0 * s, at(o.clock_x, o.clock_y), 255);
        }
        let (x, mut y) = at(o.name_x, o.name_y);
        for (show, text, bold, size, alpha) in [
            (o.show_name, &o.name_text, true, 38.0, 255),
            (o.show_surname, &o.surname_text, true, 32.0, 245),
            (o.show_title, &o.title_text, false, 25.0, 235),
        ] {
            let text = text.trim();
            if show && !text.is_empty() {
                y += c.text(text, bold, size * s, (x, y), alpha) * 0.9;
            }
        }
        if o.show_watermark_image {
            if let Some(image) = self.watermark.load(&o.watermark_image_path) {
                let width = o.watermark_image_width as f32 / 100.0 * wf;
                let (x, y) = at(o.watermark_image_x, o.watermark_image_y);
                c.image(image, x, y, width, width * image.height() as f32 / image.width() as f32);
            }
        }
        if o.show_watermark_text {
            let at = at(o.watermark_text_x, o.watermark_text_y);
            c.text(o.watermark_text_value.trim(), true, 30.0 * s, at, 215);
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 1280;
    const H: usize = 720;

    fn gray() -> Vec<u8> {
        let mut f = vec![100; W * H];
        f.resize(W * H * 3 / 2, 90);
        f
    }

    fn apply(s: OverlaySettings) -> Vec<u8> {
        let mut o = Overlay::default();
        o.set(&s);
        let mut f = gray();
        o.apply(&mut f, W, H);
        f
    }

    /// Есть ли светлые точки в области (в процентах кадра).
    fn bright(f: &[u8], x: std::ops::Range<usize>, y: std::ops::Range<usize>) -> bool {
        (y.start * H / 100..y.end * H / 100)
            .any(|row| f[row * W + x.start * W / 100..row * W + x.end * W / 100].iter().any(|v| *v > 200))
    }

    #[test]
    fn nothing_is_drawn_by_default() {
        assert_eq!(apply(OverlaySettings::default()), gray());
        // включённые надписи без текста и отсутствующие файлы
        let empty = OverlaySettings {
            show_name: true,
            show_watermark_text: true,
            show_watermark_image: true,
            watermark_image_path: "/нет/такого.png".into(),
            frame_mode: FrameMode::Custom,
            ..Default::default()
        };
        assert_eq!(apply(empty), gray());
    }

    #[test]
    fn texts_and_frames() {
        let clock = apply(OverlaySettings { clock_mode: ClockMode::DateTime, ..Default::default() });
        assert!(bright(&clock, 2..30, 2..8) && !bright(&clock, 40..100, 0..100));
        let names = apply(OverlaySettings {
            show_name: true,
            name_text: "Жанна".into(),
            show_title: true,
            title_text: "Инженер".into(),
            ..Default::default()
        });
        assert!(bright(&names, 2..15, 70..74) && bright(&names, 2..15, 74..78));
        assert!(!bright(&names, 0..100, 0..70) && !bright(&names, 0..100, 82..100));
        for (mode, corner, side) in [
            (FrameMode::Thin, true, true),
            (FrameMode::Double, true, true),
            (FrameMode::Corners, true, false),
        ] {
            let f = apply(OverlaySettings { frame_mode: mode, ..Default::default() });
            assert_eq!((bright(&f, 0..4, 0..5), bright(&f, 48..52, 0..5)), (corner, side), "{mode:?}");
            assert!(!bright(&f, 10..90, 10..90));
        }
    }

    #[test]
    fn images_and_grayscale() {
        let path = std::env::temp_dir().join(format!("wificam-overlay-{}.png", std::process::id()));
        RgbaImage::from_pixel(20, 10, image::Rgba([255, 255, 255, 255])).save(&path).unwrap();
        let path_text = path.to_string_lossy().into_owned();
        let f = apply(OverlaySettings {
            show_watermark_image: true,
            watermark_image_path: path_text.clone(),
            watermark_image_x: 50.0,
            watermark_image_y: 50.0,
            watermark_image_width: 10.0,
            black_and_white: true,
            ..Default::default()
        });
        // 128×64 точки
        assert_eq!((f[(H / 2 + 60) * W + W / 2 + 120], f[(H / 2 + 70) * W + W / 2 + 5]), (235, 100));
        assert!(f[W * H..].iter().all(|v| *v == 128));
        let f = apply(OverlaySettings {
            frame_mode: FrameMode::Custom,
            custom_frame_path: path_text,
            ..Default::default()
        });
        assert!(f[..W * H].iter().all(|v| *v == 235));
        std::fs::remove_file(path).unwrap();
    }

    /// Наложение не должно мешать 60 к/с.
    #[test]
    fn unchanged_layer_is_reused() {
        let mut o = Overlay::default();
        let mut s = OverlaySettings { frame_mode: FrameMode::Thin, ..Default::default() };
        o.set(&s);
        let mut f = gray();
        o.apply(&mut f, W, H);
        assert!(o.layer.is_some());
        o.set(&s);
        assert!(o.layer.is_some());
        s.frame_mode = FrameMode::Corners;
        o.set(&s);
        assert!(o.layer.is_none());
    }
}
