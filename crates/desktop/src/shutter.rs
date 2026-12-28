//! Экран шторки: что видят вместо камеры, пока она закрыта. Без настроек — чёрный кадр.

use crate::overlay::{line_height, open_image, text_width, Canvas, Face};
use crate::settings::choice;
use crate::voice::{Colors, Graph, Preset, SignalgramSettings};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;
use wificam_core::convert::fill_black;
use wificam_core::overlay::Layer;

choice!(BackgroundMode {
    /// Заполнить кадр, лишнее обрезать.
    #[default]
    Fill = "fill",
    /// Показать целиком, по краям — чёрные поля.
    Fit = "fit",
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct ShutterSettings {
    pub text: String,
    /// Сколько времени шторка закрыта.
    pub show_timer: bool,
    pub background_path: String,
    pub background_mode: BackgroundMode,
    pub show_signalgram: bool,
    pub mic_device_name: String,
    pub signalgram_preset: Preset,
    pub signalgram_x: f64,
    pub signalgram_y: f64,
    pub signalgram_size: f64,
    pub signalgram_rotation: f64,
    pub signalgram_backdrop: bool,
    pub colors: Colors,
}

impl Default for ShutterSettings {
    fn default() -> Self {
        let mut s = Self {
            text: String::new(),
            show_timer: false,
            background_path: String::new(),
            background_mode: BackgroundMode::Fill,
            show_signalgram: false,
            mic_device_name: String::new(),
            signalgram_preset: Preset::Bars,
            signalgram_x: 0.0,
            signalgram_y: 0.0,
            signalgram_size: 0.0,
            signalgram_rotation: 0.0,
            signalgram_backdrop: true,
            colors: Colors::default(),
        };
        s.set_signalgram(SignalgramSettings { y: 80.0, size: 40.0, ..Default::default() });
        s
    }
}

impl ShutterSettings {
    pub fn normalize(&mut self) {
        let mut g = self.signalgram();
        g.normalize();
        self.set_signalgram(g);
    }

    pub fn signalgram(&self) -> SignalgramSettings {
        SignalgramSettings {
            enabled: self.show_signalgram,
            mic_device_name: self.mic_device_name.clone(),
            preset: self.signalgram_preset,
            x: self.signalgram_x,
            y: self.signalgram_y,
            size: self.signalgram_size,
            rotation: self.signalgram_rotation,
            backdrop: self.signalgram_backdrop,
            colors: self.colors.clone(),
        }
    }

    pub fn set_signalgram(&mut self, g: SignalgramSettings) {
        self.show_signalgram = g.enabled;
        self.mic_device_name = g.mic_device_name;
        self.signalgram_preset = g.preset;
        self.signalgram_x = g.x;
        self.signalgram_y = g.y;
        self.signalgram_size = g.size;
        self.signalgram_rotation = g.rotation;
        self.signalgram_backdrop = g.backdrop;
        self.colors = g.colors;
    }
}

/// Часов может быть и больше 24.
fn timer_text(elapsed: Duration) -> String {
    let s = elapsed.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Делит текст на строки не шире `width`; слова не разрываются.
fn wrap(text: &str, size: f32, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if line.is_empty() || text_width(&longer, Face::Bold, size) <= width {
                line = longer;
            } else {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            }
        }
        lines.push(line);
    }
    lines
}

/// Наибольший размер не больше `size`, при котором текст помещается, и его строки.
fn fit(text: &str, face: Face, mut size: f32, min: f32, (w, h): (f32, f32)) -> (f32, Vec<String>) {
    loop {
        let lines = if face == Face::Bold { wrap(text, size, w) } else { vec![text.to_owned()] };
        let fits = line_height(face, size) * lines.len() as f32 <= h
            && lines.iter().all(|l| text_width(l, face, size) <= w);
        if fits || size <= min {
            return (size, lines);
        }
        size = (size * 0.9).max(min);
    }
}

fn draw_background(path: &str, mode: BackgroundMode, w: usize, h: usize) -> Vec<u8> {
    let mut nv12 = vec![0; w * h * 3 / 2];
    fill_black(&mut nv12, w * h);
    let Some(image) = open_image(path) else { return nv12 };
    let (wf, hf) = (w as f32, h as f32);
    let (iw, ih) = (image.width() as f32, image.height() as f32);
    let mut c = Canvas::new(w, h);
    match mode {
        BackgroundMode::Fit => {
            let k = (wf / iw).min(hf / ih);
            c.image(&image, (wf - iw * k) / 2.0, (hf - ih * k) / 2.0, iw * k, ih * k);
        }
        BackgroundMode::Fill => {
            // середина картинки с пропорциями кадра
            let k = (iw / wf).min(ih / hf);
            let (cw, ch) = ((wf * k).round().max(1.0), (hf * k).round().max(1.0));
            let (x, y) = (((iw - cw) / 2.0).max(0.0), ((ih - ch) / 2.0).max(0.0));
            let part = image::imageops::crop_imm(&image, x as u32, y as u32, cw as u32, ch as u32);
            c.image(&part.to_image(), 0.0, 0.0, wf, hf);
        }
    }
    Layer::new(&c.rgba, w, h).blend(&mut nv12);
    nv12
}

/// Рисует экран. Фон и надпись хранятся готовыми и перерисовываются, только когда меняются.
#[derive(Default)]
pub struct Screen {
    settings: ShutterSettings,
    size: (usize, usize),
    /// Готовый фон, NV12; пустой — ещё не нарисован.
    background: Vec<u8>,
    /// Фон с картинкой готовит свой поток, чтобы видео не ждало чтения с диска.
    loading: Option<Receiver<Vec<u8>>>,
    timer: String,
    caption: Option<Layer>,
    graph: Graph,
    /// Рисовать сигналограмму без микрофона.
    pub sample: bool,
}

impl Screen {
    pub fn set(&mut self, settings: &ShutterSettings) {
        let old = std::mem::replace(&mut self.settings, settings.clone());
        if old.background_path != settings.background_path || old.background_mode != settings.background_mode
        {
            self.background.clear();
            self.loading = None;
        }
        if old.text != settings.text || old.show_timer != settings.show_timer {
            self.caption = None;
        }
    }

    /// `elapsed` — сколько шторка закрыта.
    pub fn render(&mut self, nv12: &mut Vec<u8>, w: usize, h: usize, elapsed: Duration) {
        if self.size != (w, h) {
            self.size = (w, h);
            self.background.clear();
            self.loading = None;
            self.caption = None;
        }
        if self.background.is_empty() {
            self.background = vec![0; w * h * 3 / 2];
            fill_black(&mut self.background, w * h);
            if !self.settings.background_path.is_empty() {
                let (tx, rx) = mpsc::channel();
                let (path, mode) = (self.settings.background_path.clone(), self.settings.background_mode);
                std::thread::spawn(move || tx.send(draw_background(&path, mode, w, h)));
                self.loading = Some(rx);
            }
        }
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(background) => (self.background, self.loading) = (background, None),
                Err(TryRecvError::Disconnected) => self.loading = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        nv12.clear();
        nv12.extend_from_slice(&self.background);

        let timer = if self.settings.show_timer { timer_text(elapsed) } else { String::new() };
        if !self.settings.text.trim().is_empty() || !timer.is_empty() {
            if timer != self.timer || self.caption.is_none() {
                self.caption = Some(Layer::new(&self.draw_caption(w, h, &timer).rgba, w, h));
                self.timer = timer;
            }
            if let Some(layer) = &self.caption {
                layer.blend(nv12);
            }
        }
        let g = self.settings.signalgram();
        match self.sample {
            true => self.graph.apply_sample(&g, nv12, w, h),
            false => self.graph.apply(&g, nv12, w, h),
        }
    }

    /// Надпись и таймер под ней, вместе — по центру.
    fn draw_caption(&self, w: usize, h: usize, timer: &str) -> Canvas {
        let mut c = Canvas::new(w, h);
        let s = h as f32 / 1080.0;
        let area = (w as f32 * 0.86, h as f32 * 0.86);
        let text = self.settings.text.trim();
        let (both, min) = (!text.is_empty() && !timer.is_empty(), (13.0 * s).max(9.0));
        let mut blocks = Vec::new();
        if !text.is_empty() {
            let (size, height) = if both { (76.0, area.1 * 0.62) } else { (96.0, area.1) };
            blocks.push((Face::Bold, fit(text, Face::Bold, size * s, min, (area.0, height))));
        }
        if !timer.is_empty() {
            let size = if both { 58.0 } else { 104.0 };
            blocks.push((Face::Mono, fit(timer, Face::Mono, size * s, min, area)));
        }
        let gap = if both { 6.0 * s } else { 0.0 };
        let height = |(face, (size, lines)): &(Face, (f32, Vec<String>))| {
            line_height(*face, *size) * lines.len() as f32
        };
        let mut y = (h as f32 - blocks.iter().map(height).sum::<f32>() - gap) / 2.0;
        let d = (3.0 * s).max(1.5);
        for (face, (size, lines)) in blocks {
            for line in lines {
                let x = (w as f32 - text_width(&line, face, size)) / 2.0;
                for (dx, dy) in [(d, d), (-d, d), (d, -d), (-d, -d)] {
                    c.line(&line, face, size, (x + dx, y + dy), [0; 3], 210.0 / 255.0);
                }
                c.line(&line, face, size, (x, y), [255; 3], 1.0);
                y += line_height(face, size);
            }
            y += gap;
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 640;
    const H: usize = 360;

    fn render(settings: ShutterSettings, seconds: u64) -> Vec<u8> {
        let mut screen = Screen::default();
        screen.set(&settings);
        let mut f = Vec::new();
        screen.render(&mut f, W, H, Duration::from_secs(seconds));
        while screen.loading.is_some() {
            std::thread::sleep(Duration::from_millis(1));
            screen.render(&mut f, W, H, Duration::from_secs(seconds));
        }
        f
    }

    /// Крайние строки и столбцы, в которых есть светлые точки.
    fn bounds(f: &[u8]) -> (usize, usize, usize, usize) {
        let light: Vec<_> = (0..W * H).filter(|i| f[*i] > 120).collect();
        let (xs, ys) = (light.iter().map(|i| i % W), light.iter().map(|i| i / W));
        (xs.clone().min().unwrap(), xs.max().unwrap(), ys.clone().min().unwrap(), ys.max().unwrap())
    }

    #[test]
    fn empty_screen_is_black() {
        let f = render(ShutterSettings { text: " \n ".into(), ..Default::default() }, 5);
        assert!(f[..W * H].iter().all(|v| *v == 16) && f[W * H..].iter().all(|v| *v == 128));
    }

    #[test]
    fn caption_is_centred_and_fits() {
        let long = "Очень длинная надпись, которая не помещается в одну строку. ".repeat(12);
        for text in ["Скоро вернусь".to_owned(), "a\nb\nc".into(), "Ш".repeat(60), long] {
            for show_timer in [false, true] {
                let f = render(ShutterSettings { text: text.clone(), show_timer, ..Default::default() }, 0);
                let (x0, x1, y0, y1) = bounds(&f);
                assert!(
                    x0 > W / 20 && x1 < W * 19 / 20 && y0 > 4 && y1 < H - 4,
                    "{text}: {x0} {x1} {y0} {y1}"
                );
                assert!((x0 + x1).abs_diff(W) < 16 && (y0 + y1).abs_diff(H) < 40, "{x0} {x1} {y0} {y1}");
            }
        }
    }

    /// `WIFICAM_PICTURE` — большая фотография.
    #[test]
    #[ignore = "замер скорости, только с --release"]
    fn speed() {
        let background_path = std::env::var("WIFICAM_PICTURE").unwrap();
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let mut screen = Screen::default();
            let text = "Скоро вернусь\nпятиминутный перерыв".into();
            let background_path = background_path.clone();
            screen.set(&ShutterSettings { text, show_timer: true, background_path, ..Default::default() });
            let mut f = Vec::new();
            for (what, second) in [("first", 0), ("same second", 0), ("next second", 1)] {
                let t = std::time::Instant::now();
                screen.render(&mut f, w, h, Duration::from_secs(second));
                println!("{w}: {what} {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    #[test]
    fn timer_runs() {
        assert_eq!(timer_text(Duration::from_secs(59)), "00:00:59");
        assert_eq!(timer_text(Duration::from_secs(100 * 3600 + 61)), "100:01:01");
        let mut screen = Screen::default();
        screen.set(&ShutterSettings { show_timer: true, ..Default::default() });
        let mut at = |s| {
            let mut f = Vec::new();
            screen.render(&mut f, W, H, Duration::from_secs(s));
            f
        };
        let first = at(1);
        assert!(first != at(2) && first == at(1));
    }

    #[test]
    fn background_fills_or_fits() {
        // картинка вдвое уже кадра: слева белая, справа серая
        let path = std::env::temp_dir().join(format!("wificam-shutter-{}.png", std::process::id()));
        let image =
            image::RgbImage::from_fn(320, 360, |x, _| image::Rgb([if x < 160 { 255 } else { 128 }; 3]));
        image.save(&path).unwrap();
        let settings = |background_mode| ShutterSettings {
            background_path: path.to_string_lossy().into_owned(),
            background_mode,
            ..Default::default()
        };
        let (fill, fit) =
            (render(settings(BackgroundMode::Fill), 0), render(settings(BackgroundMode::Fit), 0));
        std::fs::remove_file(&path).unwrap();
        let at = |f: &[u8], x: usize| f[H / 2 * W + x];
        assert_eq!([10, 300, 340, 630].map(|x| at(&fill, x)), [235, 235, 126, 126]);
        assert_eq!([10, 170, 470, 630].map(|x| at(&fit, x)), [16, 235, 126, 16]);
        // файла больше нет — чёрный кадр
        assert!(render(settings(BackgroundMode::Fit), 0)[..W * H].iter().all(|v| *v == 16));
    }
}
