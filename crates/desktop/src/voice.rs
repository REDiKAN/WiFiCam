//! Сигналограмма голоса: настройки и наложение на кадр. Рисует её `wificam_core::signalgram`.

use crate::microphone;
use crate::settings::choice;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use wificam_core::overlay::Layer;
use wificam_core::signalgram::{draw, Kind, Levels, Look};

/// Чаще перерисовывать незачем.
const INTERVAL: Duration = Duration::from_millis(30);

choice!(Preset {
    #[default]
    Bars = "bars",
    Wave = "wave",
    Pulse = "pulse",
});

/// По два цвета на каждый вид, `#RRGGBB`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Colors {
    pub spectrum_top: String,
    pub spectrum_bottom: String,
    pub wave_line: String,
    pub wave_glow: String,
    pub pulse_primary: String,
    pub pulse_secondary: String,
}

impl Default for Colors {
    fn default() -> Self {
        Self {
            spectrum_top: "#B096FF".into(),
            spectrum_bottom: "#54E2FF".into(),
            wave_line: "#EBF8FF".into(),
            wave_glow: "#60E1FF".into(),
            pulse_primary: "#68E4FF".into(),
            pulse_secondary: "#BEA0FF".into(),
        }
    }
}

fn parse(color: &str) -> Option<[u8; 3]> {
    let digits = color.trim().trim_start_matches('#');
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

impl Colors {
    fn fields(&mut self, preset: Preset) -> [&mut String; 2] {
        match preset {
            Preset::Bars => [&mut self.spectrum_top, &mut self.spectrum_bottom],
            Preset::Wave => [&mut self.wave_line, &mut self.wave_glow],
            Preset::Pulse => [&mut self.pulse_primary, &mut self.pulse_secondary],
        }
    }

    pub fn set(&mut self, preset: Preset, colors: [[u8; 3]; 2]) {
        for (field, [r, g, b]) in self.fields(preset).into_iter().zip(colors) {
            *field = format!("#{r:02X}{g:02X}{b:02X}");
        }
    }

    /// Испорченные цвета заменяются обычными.
    fn normalize(&mut self) {
        for preset in [Preset::Bars, Preset::Wave, Preset::Pulse] {
            let default = Self::default().get(preset);
            let fields = self.fields(preset).map(|f| parse(f));
            self.set(preset, [fields[0].unwrap_or(default[0]), fields[1].unwrap_or(default[1])]);
        }
    }

    pub fn get(&self, preset: Preset) -> [[u8; 3]; 2] {
        self.clone().fields(preset).map(|f| parse(f).unwrap_or([255; 3]))
    }
}

/// Сигналограмма поверх видео; для экрана шторки такая же собирается из его настроек.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct SignalgramSettings {
    pub enabled: bool,
    /// Микрофон компьютера; пусто — тот, что по умолчанию.
    pub mic_device_name: String,
    pub preset: Preset,
    /// Центр, проценты кадра.
    pub x: f64,
    pub y: f64,
    /// Проценты ширины кадра.
    pub size: f64,
    /// Градусы по часовой стрелке.
    pub rotation: f64,
    pub backdrop: bool,
    pub colors: Colors,
}

impl Default for SignalgramSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mic_device_name: String::new(),
            preset: Preset::Bars,
            x: 50.0,
            y: 84.0,
            size: 35.0,
            rotation: 0.0,
            backdrop: true,
            colors: Colors::default(),
        }
    }
}

impl SignalgramSettings {
    pub fn normalize(&mut self) {
        self.x = self.x.clamp(0.0, 100.0);
        self.y = self.y.clamp(0.0, 100.0);
        self.size = self.size.clamp(5.0, 100.0);
        self.rotation = self.rotation.rem_euclid(360.0);
        self.colors.normalize();
    }

    fn look(&self) -> Look {
        let kind = match self.preset {
            Preset::Bars => Kind::Bars,
            Preset::Wave => Kind::Wave,
            Preset::Pulse => Kind::Pulse,
        };
        Look {
            kind,
            x: self.x,
            y: self.y,
            size: self.size,
            rotation: self.rotation,
            backdrop: self.backdrop,
            colors: self.colors.get(self.preset),
        }
    }
}

/// Как выглядит негромкая речь.
fn sample() -> Levels {
    let mut l = Levels { level: 0.5, ..Default::default() };
    for (i, b) in l.bands.iter_mut().enumerate() {
        *b = (0.75 - i as f32 * 0.03) * (0.7 + 0.3 * (i as f32 * 1.9).sin());
    }
    for (i, w) in l.wave.iter_mut().enumerate() {
        *w = 0.25 * (i as f32 * 0.33).sin() * (i as f32 * 0.07).sin();
    }
    l
}

/// Накладывает сигналограмму на кадры. Рисует её свой поток: крупная в 4K заняла бы больше времени,
/// чем есть на кадр. Видео его не ждёт, на кадр ложится последняя готовая.
#[derive(Default)]
pub struct Graph {
    drawn: Option<Drawn>,
    drawing: Option<Receiver<Drawn>>,
    started: Option<Instant>,
}

struct Drawn {
    settings: SignalgramSettings,
    size: (usize, usize),
    /// `None` — целиком за кадром.
    layer: Option<(Layer, (usize, usize))>,
}

impl Graph {
    pub fn apply(&mut self, settings: &SignalgramSettings, nv12: &mut [u8], w: usize, h: usize) {
        self.show(settings, || microphone::levels(&settings.mic_device_name), nv12, w, h);
    }

    /// То же с придуманным голосом: микрофон не включается.
    pub fn apply_sample(&mut self, settings: &SignalgramSettings, nv12: &mut [u8], w: usize, h: usize) {
        self.show(settings, sample, nv12, w, h);
    }

    fn show(
        &mut self,
        settings: &SignalgramSettings,
        levels: impl FnOnce() -> Levels,
        nv12: &mut [u8],
        w: usize,
        h: usize,
    ) {
        if !settings.enabled {
            *self = Self::default();
            return;
        }
        let size = (w, h);
        // и пока рисуется прошлая: микрофон остаётся открытым, пока уровни спрашивают
        let levels = levels();
        if let Some(rx) = &self.drawing {
            match rx.try_recv() {
                Ok(d) => (self.drawn, self.drawing) = (Some(d), None),
                Err(TryRecvError::Disconnected) => self.drawing = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.drawing.is_none() && self.started.is_none_or(|t| t.elapsed() >= INTERVAL) {
            let (tx, rx) = mpsc::channel();
            let settings = settings.clone();
            std::thread::spawn(move || {
                let layer = draw(&settings.look(), &levels, size.0, size.1);
                let _ = tx.send(Drawn { settings, size, layer });
            });
            (self.drawing, self.started) = (Some(rx), Some(Instant::now()));
        }
        // выключенную или от кадра другого размера показывать нельзя, а чуть устаревшую — можно
        if let Some(d) = self.drawn.as_ref().filter(|d| d.size == size && d.settings.enabled) {
            if let Some((layer, at)) = &d.layer {
                layer.blend_at(nv12, size, *at);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_colours_fall_back() {
        let mut c = Colors { wave_line: "#zzzzzz".into(), wave_glow: " ff5a3c".into(), ..Default::default() };
        c.normalize();
        assert_eq!((c.wave_line.as_str(), c.wave_glow.as_str()), ("#EBF8FF", "#FF5A3C"));
        assert_eq!(c.get(Preset::Wave)[1], [0xFF, 0x5A, 0x3C]);
        assert_eq!(Colors { wave_glow: Colors::default().wave_glow, ..c }, Colors::default());
    }

    /// Кадр не ждёт рисования, но сигналограмма на нём появляется.
    #[test]
    fn appears_on_the_video() {
        let mut g = Graph::default();
        let on = SignalgramSettings { enabled: true, ..Default::default() };
        let end = Instant::now() + Duration::from_secs(10);
        let mut shows = |s: &SignalgramSettings, w: usize| {
            let mut f = vec![200; w * 360 * 3 / 2];
            g.apply(s, &mut f, w, 360);
            f.iter().any(|v| *v != 200)
        };
        while !shows(&on, 640) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!shows(&on, 320), "нарисована для кадра другого размера");
        assert!(!shows(&SignalgramSettings::default(), 640));
    }

    #[test]
    #[ignore = "замер скорости, только с --release"]
    fn speed() {
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let mut f = vec![128; w * h * 3 / 2];
            for preset in [Preset::Bars, Preset::Wave, Preset::Pulse] {
                for size in [35.0, 100.0] {
                    let look = SignalgramSettings { preset, size, ..Default::default() }.look();
                    let (mut drawing, mut blending) = (0.0, 0.0);
                    for _ in 0..20 {
                        let t = Instant::now();
                        let (layer, at) = draw(&look, &Levels::default(), w, h).unwrap();
                        drawing += t.elapsed().as_secs_f64() * 50.0;
                        let t = Instant::now();
                        layer.blend_at(&mut f, (w, h), at);
                        blending += t.elapsed().as_secs_f64() * 50.0;
                    }
                    println!("{w}: {preset:?} {size} %: {drawing:.1} ms, on the frame {blending:.1} ms");
                }
            }
        }
    }
}
