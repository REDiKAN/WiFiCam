//! Настройки приложения. Формат файла совместим с версией 1.x (C#).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use wificam_core::proto::{CameraSide, Codec, BITRATE_RANGE, SIZES};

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

pub const FPS: [u32; 4] = [15, 24, 30, 60];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Settings {
    pub resolution: Resolution,
    pub codec: Codec,
    pub fps: u32,
    /// Бит/с; `None` — подбирается по размеру и частоте кадров.
    pub bitrate: Option<u32>,
    pub default_camera: CameraSide,
    pub mirror_front: bool,
    pub mirror_back: bool,
    pub last_phone_id: Option<String>,
    pub last_phone_name: Option<String>,
    /// Адрес, введённый вручную: телефон остаётся в списке и после перезапуска.
    pub manual_address: Option<String>,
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
            manual_address: None,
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
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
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
        let auto = self.resolution.auto_bitrate();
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
    fn bitrates() {
        let s = Settings { resolution: Resolution::P2160, fps: 60, ..Default::default() };
        assert_eq!(s.bitrate(), 30_000_000);
        assert_eq!(Settings { bitrate: Some(4_500_000), ..s }.bitrate(), 4_500_000);
        for r in Resolution::ALL {
            assert_eq!(Resolution::from(<&str>::from(r).to_owned()), r);
        }
    }
}
