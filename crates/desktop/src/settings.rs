//! Настройки приложения. Формат файла совместим с версиями 1.x (C#).

use crate::looks::{Look, Preset};
use crate::overlay::OverlaySettings;
use crate::shutter::ShutterSettings;
use crate::voice::SignalgramSettings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use wificam_core::lang::Lang;
use wificam_core::proto::{AudioSource, CameraSide, Codec, BITRATE_RANGE, SIZES};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum Resolution {
    P540,
    P720,
    #[default]
    P1080,
    P1440,
    P2160,
}

impl From<String> for Resolution {
    fn from(s: String) -> Self {
        Self::ALL.into_iter().find(|r| <&str>::from(*r) == s).unwrap_or_default()
    }
}

impl From<Resolution> for &'static str {
    fn from(r: Resolution) -> Self {
        match r {
            Resolution::P540 => "540p",
            Resolution::P720 => "720p",
            Resolution::P1080 => "1080p",
            Resolution::P1440 => "1440p",
            Resolution::P2160 => "2160p",
        }
    }
}

impl Resolution {
    pub const ALL: [Self; 5] = [Self::P540, Self::P720, Self::P1080, Self::P1440, Self::P2160];

    pub fn size(self) -> (u32, u32) {
        SIZES[self as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::P2160 => "4K",
            r => r.into(),
        }
    }

    fn auto_bitrate(self) -> u32 {
        [2_000_000, 3_000_000, 6_000_000, 10_000_000, 20_000_000][self as usize]
    }
}

/// Строковое значение настройки; незнакомое читается как значение по умолчанию.
macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(from = "String", into = "&'static str")]
        pub enum $name { $($(#[$vmeta])* $variant),* }

        impl From<String> for $name {
            fn from(s: String) -> Self {
                match s.as_str() {
                    $($text => Self::$variant,)*
                    _ => Self::default(),
                }
            }
        }

        impl From<$name> for &'static str {
            fn from(v: $name) -> Self {
                match v { $($name::$variant => $text),* }
            }
        }
    };
}
pub(crate) use choice;

choice!(
    /// Что делать при низком заряде или перегреве телефона. Порядок — от слабого к сильному.
    #[derive(PartialOrd, Ord)]
    SaverAction {
        Notify = "notify",
        #[default]
        Reduce = "reduce",
        Pause = "pause",
    }
);

choice!(
    /// Размытие фона за человеком.
    BlurMode {
        #[default]
        Off = "off",
        Light = "light",
        Strong = "strong",
    }
);

choice!(Language {
    #[default]
    System = "system",
    Ru = "ru",
    En = "en",
});

choice!(
    /// Цвета интерфейса (`theme`).
    Theme {
        #[default]
        Dark = "dark",
        CorpBlue = "corp-blue",
        Mono = "mono",
        Sand = "sand",
        Mint = "mint",
        Lavender = "lavender",
    }
);

impl Language {
    pub fn lang(self) -> Lang {
        match self {
            Self::System => Lang::from_locale(&sys_locale::get_locale().unwrap_or_default()),
            Self::Ru => Lang::Ru,
            Self::En => Lang::En,
        }
    }
}

pub const LOW_BATTERY: std::ops::RangeInclusive<i32> = 5..=50;
pub const OVERHEAT: std::ops::RangeInclusive<i32> = 35..=60;

pub const FPS: [u32; 4] = [15, 24, 30, 60];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Settings {
    pub resolution: Resolution,
    pub codec: Codec,
    pub fps: u32,
    /// Бит/с; `None` — подбирается по размеру и частоте кадров.
    pub bitrate: Option<u32>,
    /// Снижать битрейт, когда Wi-Fi не успевает.
    pub adaptive_bitrate: bool,
    pub default_camera: CameraSide,
    pub mirror_front: bool,
    pub mirror_back: bool,
    pub last_phone_id: Option<String>,
    pub last_phone_name: Option<String>,
    /// Второй телефон: подключён одновременно с первым и ждёт переключения.
    pub second_phone_id: Option<String>,
    pub second_phone_name: Option<String>,
    /// Как снимать каждой камерой каждого телефона; ключ — «телефон|камера».
    pub looks: BTreeMap<String, Look>,
    pub presets: Vec<Preset>,
    /// Адрес, введённый вручную: телефон остаётся в списке и после перезапуска.
    pub manual_address: Option<String>,
    /// Искать телефоны, подключённые по USB.
    pub usb: bool,
    /// Закрытое окно остаётся значком в трее.
    pub minimize_to_tray: bool,
    /// Пользователю уже сказали, что программа осталась в трее.
    pub tray_hint_shown: bool,
    /// Запускать при входе в систему.
    #[serde(rename = "StartWithWindows")]
    pub autostart: bool,
    /// Глобальное сочетание клавиш для шторки. В Linux система спрашивает о нём пользователя,
    /// поэтому включается только по кнопке.
    pub global_shortcut: bool,
    pub blur: BlurMode,
    pub overlay: OverlaySettings,
    /// Экран закрытой шторки.
    pub shutter: ShutterSettings,
    /// Сигналограмма голоса поверх видео.
    pub signalgram: SignalgramSettings,
    pub power_saver_enabled: bool,
    pub low_battery_percent: i32,
    pub low_battery_action: SaverAction,
    /// Не считать заряд низким, пока телефон заряжается.
    pub ignore_charging: bool,
    #[serde(rename = "OverheatTempC")]
    pub overheat_temp: i32,
    pub overheat_action: SaverAction,
    pub audio_enabled: bool,
    pub mic_muted: bool,
    pub audio_source: AudioSource,
    pub auto_update: bool,
    /// Версия 1.x писала «ru» всегда, выбора языка в ней не было.
    pub language: Language,
    pub theme: Theme,
    /// Пароль версий 1.6–1.7: при запуске переезжает к ключам (`pairing.json`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stream_password: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            resolution: Resolution::P1080,
            codec: Codec::H264,
            fps: 30,
            bitrate: None,
            default_camera: CameraSide::Front,
            mirror_front: true,
            mirror_back: false,
            last_phone_id: None,
            last_phone_name: None,
            second_phone_id: None,
            second_phone_name: None,
            looks: BTreeMap::new(),
            presets: Vec::new(),
            manual_address: None,
            usb: false,
            adaptive_bitrate: true,
            minimize_to_tray: true,
            tray_hint_shown: false,
            autostart: false,
            global_shortcut: cfg!(windows),
            blur: BlurMode::Off,
            overlay: OverlaySettings::default(),
            shutter: ShutterSettings::default(),
            signalgram: SignalgramSettings::default(),
            power_saver_enabled: true,
            low_battery_percent: 20,
            low_battery_action: SaverAction::Reduce,
            ignore_charging: true,
            overheat_temp: 43,
            overheat_action: SaverAction::Reduce,
            audio_enabled: true,
            mic_muted: false,
            audio_source: AudioSource::Mic,
            auto_update: true,
            language: Language::System,
            theme: Theme::Dark,
            stream_password: String::new(),
        }
    }
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        return Some(env_dir("LOCALAPPDATA")?.join("WiFiCam"));
    }
    Some(env_dir("XDG_CONFIG_HOME").or_else(|| Some(env_dir("HOME")?.join(".config")))?.join("wificam"))
}

/// Ключи сопряжённых телефонов.
pub fn pairing_file() -> Option<PathBuf> {
    Some(config_dir()?.join("pairing.json"))
}

/// Каталог для журнала.
pub fn state_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        return config_dir();
    }
    Some(env_dir("XDG_STATE_HOME").or_else(|| Some(env_dir("HOME")?.join(".local/state")))?.join("wificam"))
}

impl Settings {
    /// Повреждённый или отсутствующий файл — значения по умолчанию.
    pub fn load() -> Self {
        config_dir()
            .and_then(|d| fs::read(d.join("settings.json")).ok())
            .and_then(|b| Self::parse(&b))
            .unwrap_or_default()
    }

    fn parse(json: &[u8]) -> Option<Self> {
        let mut value: serde_json::Value = serde_json::from_slice(json).ok()?;
        // в 1.2–1.4 частота кадров была частью разрешения
        if value.get("Resolution").and_then(|r| r.as_str()) == Some("720p60") {
            value["Resolution"] = "720p".into();
            value["Fps"] = 60.into();
        }
        let mut s: Self = serde_json::from_value(value).ok()?;
        s.low_battery_percent = s.low_battery_percent.clamp(*LOW_BATTERY.start(), *LOW_BATTERY.end());
        s.overheat_temp = s.overheat_temp.clamp(*OVERHEAT.start(), *OVERHEAT.end());
        s.overlay.normalize();
        s.shutter.normalize();
        s.signalgram.normalize();
        Some(s)
    }

    pub fn save(&self) {
        let result = (|| {
            let dir = config_dir().ok_or(std::io::ErrorKind::NotFound)?;
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("settings.json"), serde_json::to_vec_pretty(self)?)
        })();
        if let Err(e) = result {
            crate::log!("settings not saved: {e}");
        }
    }

    pub fn bitrate(&self) -> u32 {
        let mut auto = self.resolution.auto_bitrate();
        if self.codec != Codec::H264 {
            auto = auto * 3 / 5; // при том же качестве
        }
        self.bitrate
            .unwrap_or(if self.fps > 30 { auto * 3 / 2 } else { auto })
            .clamp(BITRATE_RANGE.0, BITRATE_RANGE.1)
    }

    pub fn mirror_for(&self, camera: CameraSide) -> bool {
        match camera {
            CameraSide::Front => self.mirror_front,
            CameraSide::Back => self.mirror_back,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::{ClockMode, FrameMode};
    use crate::shutter::BackgroundMode;
    use crate::voice::Preset;

    #[test]
    fn reads_v1_file() {
        let s: Settings = serde_json::from_str(
            r#"{"Resolution":"720p","DefaultCamera":"back","MirrorFront":false,"MirrorBack":true,
                "LastPhoneId":"abc","LastPhoneName":"Pixel"}"#,
        )
        .unwrap();
        assert_eq!(s.resolution, Resolution::P720);
        assert_eq!(s.default_camera, CameraSide::Back);
        assert!(s.mirror_for(CameraSide::Back) && !s.mirror_for(CameraSide::Front));
        assert_eq!(s.last_phone_id.as_deref(), Some("abc"));
        assert_eq!((s.fps, s.bitrate()), (30, 3_000_000));
        assert_eq!(serde_json::from_str::<Settings>(&serde_json::to_string(&s).unwrap()).unwrap(), s);
    }

    #[test]
    fn reads_v1_4_file() {
        let s = Settings::parse(
            r#"{"Resolution":"720p60","Codec":"hevc","AdaptiveBitrate":false,"MinimizeToTray":false,
                "StartWithWindows":true,"Overlay":{"ClockMode":"datetime","ClockX":500,"ShowName":true,
                "NameText":"Анна","FrameMode":"frame9"},"LowBatteryPercent":1,"LowBatteryAction":"pause",
                "OverheatTempC":50,"OverheatAction":"?","MicMuted":true,"AudioSource":"mic_system",
                "Language":"ru"}"#
                .as_bytes(),
        )
        .unwrap();
        assert_eq!((s.resolution, s.fps, s.codec), (Resolution::P720, 60, Codec::H265));
        assert!(!s.adaptive_bitrate && !s.minimize_to_tray && s.autostart && s.mic_muted);
        assert_eq!((s.low_battery_percent, s.low_battery_action), (5, SaverAction::Pause));
        assert_eq!((s.overheat_temp, s.overheat_action), (50, SaverAction::Reduce));
        assert_eq!((s.audio_source, s.language), (AudioSource::MicSystem, Language::Ru));
        let o = &s.overlay;
        assert_eq!((o.clock_mode, o.clock_x, o.name_text.as_str()), (ClockMode::DateTime, 100.0, "Анна"));
        assert_eq!((o.frame_mode, o.name_y), (FrameMode::None, 70.0));
        assert_eq!(Settings::parse(&serde_json::to_vec(&s).unwrap()), Some(s));
    }

    #[test]
    fn reads_v1_7_file() {
        let s = Settings::parse(br#"{"Theme":"mint","EncryptStream":true,"StreamPassword":"1234"}"#).unwrap();
        assert_eq!((s.theme, s.stream_password.as_str()), (Theme::Mint, "1234"));
        assert_eq!(Settings::parse(br#"{"Theme":"pink"}"#).unwrap().theme, Theme::Dark);
        assert!(!serde_json::to_string(&Settings::default()).unwrap().contains("Password"));
    }

    #[test]
    fn reads_v1_8_file() {
        let s = Settings::parse(
            r##"{"Shutter":{"Text":"Перерыв\r\n5 минут","ShowTimer":true,"BackgroundPath":"C:\\a.png",
                "BackgroundMode":"fit","ShowSignalgram":true,"MicDeviceName":"USB","SignalgramPreset":"wave",
                "SignalgramX":-3,"SignalgramY":70,"SignalgramSize":1,"SignalgramRotation":405,
                "SignalgramBackdrop":false,"Colors":{"SpectrumTop":"#FF5A3C","WaveLine":"red"}},
                "Signalgram":{"Enabled":true,"Preset":"pulse","X":22,"Rotation":45,"Backdrop":false}}"##
                .as_bytes(),
        )
        .unwrap();
        let g = s.shutter.signalgram();
        assert_eq!((s.shutter.text.as_str(), s.shutter.show_timer), ("Перерыв\r\n5 минут", true));
        assert_eq!(s.shutter.background_mode, BackgroundMode::Fit);
        assert_eq!((g.preset, g.x, g.y, g.size, g.rotation), (Preset::Wave, 0.0, 70.0, 5.0, 45.0));
        assert_eq!((g.colors.spectrum_top.as_str(), g.colors.wave_line.as_str()), ("#FF5A3C", "#EBF8FF"));
        assert!(g.enabled && !g.backdrop && g.mic_device_name == "USB");
        let g = &s.signalgram;
        assert_eq!((g.preset, g.x, g.y, g.size, g.rotation), (Preset::Pulse, 22.0, 84.0, 35.0, 45.0));
        assert!(g.enabled && !g.backdrop);
        assert_eq!(Settings::parse(&serde_json::to_vec(&s).unwrap()), Some(s));
        let d = ShutterSettings::default().signalgram();
        assert_eq!((d.x, d.y, d.size, d.enabled), (50.0, 80.0, 40.0, false));
    }

    #[test]
    fn bitrates() {
        let s = Settings { resolution: Resolution::P2160, fps: 60, ..Default::default() };
        assert_eq!(s.bitrate(), 30_000_000);
        assert_eq!(Settings { bitrate: Some(4_500_000), ..s }.bitrate(), 4_500_000);
        for r in Resolution::ALL {
            assert_eq!(Resolution::from(<&str>::from(r).to_owned()), r);
        }
    }
}
