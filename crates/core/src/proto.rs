//! Сетевой протокол WiFiCam (совместим с версиями 1.1–1.7).
//!
//! TCP-сообщение: `[u8 type][u32 len LE][payload]`.

pub use crate::tuning::*;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const DISCOVERY_PORT: u16 = 45890;
pub const VIDEO_PORT: u16 = 45891;
pub const DISCOVER_REQUEST: &[u8] = b"WIFICAM_DISCOVER_V1";

pub const MSG_HELLO: u8 = 0x01;
pub const MSG_CONTROL: u8 = 0x02;
pub const MSG_STATUS: u8 = 0x03;
/// Сопряжение, в обе стороны: `pairing::Auth`. Приходит до первого STATUS.
pub const MSG_AUTH: u8 = 0x04;
/// Пароль версий 1.6–1.7 (`secure`): ПК → телефон, первым сообщением вместо HELLO, поэтому с AUTH
/// не путается.
pub const MSG_AUTH_INIT: u8 = 0x04;
/// Телефон → ПК.
pub const MSG_AUTH_CHALLENGE: u8 = 0x05;
/// ПК → телефон. Всё после него зашифровано.
pub const MSG_AUTH_FINISH: u8 = 0x06;
pub const MSG_VIDEO: u8 = 0x10;
pub const MSG_CONFIG: u8 = 0x11;
pub const MSG_AUDIO: u8 = 0x12;
pub const MSG_AUDIO_CONFIG: u8 = 0x13;
pub const MSG_ERROR: u8 = 0x7F;

/// Предел размера сообщения, которое принимает телефон (только JSON).
pub const MAX_CONTROL_LEN: usize = 1_000_000;
/// Предел размера сообщения, которое принимает ПК (видео).
pub const MAX_VIDEO_LEN: usize = 16 * 1024 * 1024;

const VIDEO_HEADER_LEN: usize = 9;

/// Записывает сообщение из нескольких кусков одним вызовом `write_all`.
pub fn write_message(w: &mut impl Write, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let len32 = u32::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut buf = Vec::with_capacity(5 + len);
    buf.push(kind);
    buf.extend_from_slice(&len32.to_le_bytes());
    for p in parts {
        buf.extend_from_slice(p);
    }
    w.write_all(&buf)?;
    w.flush()
}

/// Читает сообщение; слишком длинное — ошибка `InvalidData`.
pub fn read_message(r: &mut impl Read, max_len: usize) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > max_len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("message too long: {len}")));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((hdr[0], payload))
}

/// Заголовок VIDEO: `[u8 flags][i64 ptsUs LE]`, далее — кадр: Annex-B для H.264/H.265, OBU для AV1.
pub fn video_header(keyframe: bool, pts_us: i64) -> [u8; VIDEO_HEADER_LEN] {
    let mut h = [0u8; VIDEO_HEADER_LEN];
    h[0] = keyframe as u8;
    h[1..].copy_from_slice(&pts_us.to_le_bytes());
    h
}

/// Разбирает VIDEO: (ключевой кадр, данные кадра).
pub fn parse_video(payload: &[u8]) -> Option<(bool, &[u8])> {
    let data = payload.get(VIDEO_HEADER_LEN..)?;
    Some((payload[0] & 1 != 0, data))
}

/// Звук всегда в одном формате: AAC-LC, 48 кГц, моно.
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_BITRATE: u32 = 64_000;
const AUDIO_CODEC_AAC: u8 = 1;
/// AudioSpecificConfig для этого формата.
pub const AUDIO_ASC: [u8; 2] = [0x11, 0x88];

/// AUDIO_CONFIG: `[u8 codec][u8 channels][u32 rate LE][u16 длина LE][AudioSpecificConfig]`.
pub fn audio_config(asc: &[u8]) -> Vec<u8> {
    let mut v = vec![AUDIO_CODEC_AAC, 1];
    v.extend_from_slice(&AUDIO_RATE.to_le_bytes());
    v.extend_from_slice(&(asc.len() as u16).to_le_bytes());
    v.extend_from_slice(asc);
    v
}

/// Параметры звука: `(частота, каналы)`; `None` — кодек не AAC или данные повреждены.
pub fn parse_audio_config(p: &[u8]) -> Option<(u32, u8)> {
    let (&[codec, channels, a, b, c, d, _, _], _) = p.split_first_chunk::<8>()?;
    let rate = u32::from_le_bytes([a, b, c, d]);
    (codec == AUDIO_CODEC_AAC && (1..=2).contains(&channels)).then_some((rate, channels))
}

/// Кадр AAC с заголовком ADTS: с ним декодеру не нужны отдельные параметры потока.
pub fn adts(frame: &[u8], rate: u32, channels: u8) -> Option<Vec<u8>> {
    const RATES: [u32; 13] =
        [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let index = RATES.iter().position(|r| *r == rate)? as u8;
    let len = frame.len() + 7;
    if frame.is_empty() || len >= 1 << 13 {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&[
        0xFF,
        0xF1,
        1 << 6 | index << 2 | channels >> 2,
        (channels & 3) << 6 | (len >> 11) as u8,
        (len >> 3) as u8,
        (len << 5) as u8 | 0x1F,
        0xFC,
    ]);
    out.extend_from_slice(frame);
    Some(out)
}

/// Время съёмки кадра, мкс.
pub fn video_pts(payload: &[u8]) -> i64 {
    payload.get(1..VIDEO_HEADER_LEN).map_or(0, |b| i64::from_le_bytes(b.try_into().unwrap()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum AudioSource {
    #[default]
    Mic,
    /// Микрофон и звук, который играет сам телефон (Android 10+).
    MicSystem,
}

impl From<String> for AudioSource {
    fn from(s: String) -> Self {
        if s == "mic_system" {
            Self::MicSystem
        } else {
            Self::Mic
        }
    }
}

impl From<AudioSource> for &'static str {
    fn from(a: AudioSource) -> Self {
        match a {
            AudioSource::Mic => "mic",
            AudioSource::MicSystem => "mic_system",
        }
    }
}

/// Нагрев телефона по оценке Android. Порядок важен для сравнения.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum Thermal {
    #[default]
    None,
    Light,
    Moderate,
    Severe,
    Critical,
    Emergency,
    Shutdown,
}

impl Thermal {
    /// В порядке значений PowerManager.THERMAL_STATUS_*.
    pub const ALL: [Self; 7] = [
        Self::None,
        Self::Light,
        Self::Moderate,
        Self::Severe,
        Self::Critical,
        Self::Emergency,
        Self::Shutdown,
    ];
}

impl From<String> for Thermal {
    fn from(s: String) -> Self {
        Self::ALL.into_iter().find(|t| <&str>::from(*t) == s).unwrap_or_default()
    }
}

impl From<Thermal> for &'static str {
    fn from(t: Thermal) -> Self {
        ["none", "light", "moderate", "severe", "critical", "emergency", "shutdown"][t as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum CameraSide {
    #[default]
    Front,
    Back,
}

impl From<String> for CameraSide {
    /// Как и в 1.x: всё, кроме "back", — фронтальная.
    fn from(s: String) -> Self {
        if s == "back" {
            Self::Back
        } else {
            Self::Front
        }
    }
}

impl From<CameraSide> for &'static str {
    fn from(c: CameraSide) -> Self {
        match c {
            CameraSide::Front => "front",
            CameraSide::Back => "back",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum WhiteBalance {
    #[default]
    Auto,
    Incandescent,
    Fluorescent,
    Daylight,
    Cloudy,
}

impl WhiteBalance {
    pub const ALL: [Self; 5] =
        [Self::Auto, Self::Incandescent, Self::Fluorescent, Self::Daylight, Self::Cloudy];

    /// Значение ACAMERA_CONTROL_AWB_MODE_*.
    pub fn android_mode(self) -> u8 {
        [1, 2, 3, 5, 6][self as usize]
    }
}

impl From<String> for WhiteBalance {
    fn from(s: String) -> Self {
        Self::ALL.into_iter().find(|w| <&str>::from(*w) == s).unwrap_or_default()
    }
}

impl From<WhiteBalance> for &'static str {
    fn from(w: WhiteBalance) -> Self {
        ["auto", "incandescent", "fluorescent", "daylight", "cloudy"][w as usize]
    }
}

/// Видеокодек. Версии 1.x этого поля не знают и всегда используют H.264.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub enum Codec {
    #[default]
    H264,
    H265,
    Av1,
    Vp9,
}

impl Codec {
    pub const ALL: [Self; 4] = [Self::H264, Self::H265, Self::Av1, Self::Vp9];

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
        }
    }

    /// Имя типа в Android.
    pub fn mime(self) -> &'static str {
        match self {
            Self::H264 => "video/avc",
            Self::H265 => "video/hevc",
            Self::Av1 => "video/av01",
            Self::Vp9 => "video/x-vnd.on2.vp9",
        }
    }

    /// Заголовок потока в том виде, в каком его понимает декодер, из данных MediaCodec.
    /// Пустой результат — отдельный заголовок не нужен.
    pub fn stream_header(self, csd: &[u8]) -> &[u8] {
        match self {
            Self::H264 | Self::H265 => csd,
            // Запись av1C: 4 байта параметров, затем OBU. Сам OBU с 0x81 начинаться не может:
            // старший бит его заголовка всегда нулевой.
            Self::Av1 if csd.first() == Some(&0x81) => csd.get(4..).unwrap_or_default(),
            Self::Av1 => csd,
            // CodecPrivate нужен только контейнерам
            Self::Vp9 => &[],
        }
    }

    /// Кодек по заголовку Annex-B: телефоны версий 1.x не сообщают его в STATUS.
    pub fn detect(config: &[u8]) -> Self {
        let start = config.iter().position(|b| *b != 0).map_or(0, |i| i + 1);
        match config.get(start) {
            // VPS, SPS и PPS в H.265; в H.264 таких типов в заголовке не бывает
            Some(0x40 | 0x42 | 0x44) => Self::H265,
            _ => Self::H264,
        }
    }
}

impl From<String> for Codec {
    fn from(s: String) -> Self {
        if s == "h265" {
            return Self::H265; // так его называли пробные сборки 2.0
        }
        Self::ALL.into_iter().find(|c| <&str>::from(*c) == s).unwrap_or_default()
    }
}

impl From<Codec> for &'static str {
    fn from(c: Codec) -> Self {
        match c {
            Codec::H264 => "h264",
            Codec::H265 => "hevc",
            Codec::Av1 => "av1",
            Codec::Vp9 => "vp9",
        }
    }
}

/// Размеры кадра, которые можно выбрать. Версия 1.x знает только 720p и 1080p.
pub const SIZES: [(u32, u32); 5] = [(960, 540), (1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
pub const MAX_SIZE: (u32, u32) = SIZES[4];
pub const BITRATE_RANGE: (u32, u32) = (500_000, 50_000_000);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hello {
    pub proto: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub camera: CameraSide,
    /// Желаемый кодек; какой выбран на самом деле, телефон сообщает в STATUS.
    pub codec: Codec,
    /// ПК понимает `STATE_DISCONNECTED` и не переподключается после него сам.
    #[serde(rename = "phoneDisconnect")]
    pub phone_disconnect: bool,
    /// 1 — ПК умеет сопряжение (`pairing`); 0 — старая версия.
    pub pairing: u32,
    #[serde(rename = "pcId")]
    pub pc_id: String,
    #[serde(rename = "pcName")]
    pub pc_name: String,
}

impl Default for Hello {
    fn default() -> Self {
        Self {
            proto: 1,
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate: 6_000_000,
            camera: CameraSide::Front,
            codec: Codec::H264,
            phone_disconnect: false,
            pairing: 0,
            pc_id: String::new(),
            pc_name: String::new(),
        }
    }
}

impl Hello {
    /// Приводит запрос ПК к поддерживаемым телефоном параметрам.
    pub fn sanitized(mut self) -> Self {
        if !SIZES.contains(&(self.width, self.height)) {
            (self.width, self.height) = if self.width == 1280 { (1280, 720) } else { (1920, 1080) };
        }
        self.fps = self.fps.clamp(15, 60);
        self.bitrate = self.bitrate.clamp(BITRATE_RANGE.0, BITRATE_RANGE.1);
        self
    }
}

/// CONTROL (ПК → телефон). Неизвестные команды не разбираются и игнорируются.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Control {
    SetCamera {
        camera: CameraSide,
    },
    /// Зум относительно основного объектива 1×.
    SetZoom {
        zoom: f64,
    },
    SetTorch {
        enabled: bool,
    },
    /// Нормированные (0..1) координаты сырого кадра.
    FocusAt {
        x: f64,
        y: f64,
    },
    ResetFocus,
    SetExposure {
        ev: f64,
    },
    SetWhiteBalance {
        mode: WhiteBalance,
    },
    /// Экспозиция и баланс белого остаются такими, как сейчас.
    SetExposureLock {
        locked: bool,
    },
    /// Фокус остаётся на текущем расстоянии.
    SetFocusLock {
        locked: bool,
    },
    SetStabilization {
        enabled: bool,
    },
    /// Без `iso` и `shutter` (мкс) остаются прежние значения, а при включении — те, что подобрала автоматика.
    SetManualExposure {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        iso: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shutter: Option<u32>,
    },
    /// Без `distance` (диоптрии) — так же.
    SetManualFocus {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        distance: Option<f64>,
    },
    SetFlicker {
        mode: Flicker,
    },
    SetNoiseReduction {
        mode: Processing,
    },
    SetSharpness {
        mode: Processing,
    },
    SetEffect {
        mode: Effect,
    },
    SetBitrate {
        bitrate: u32,
    },
    /// Камера и микрофон выключаются, соединение остаётся.
    SetPaused {
        paused: bool,
    },
    SetAudio {
        enabled: bool,
        #[serde(default)]
        source: AudioSource,
    },
}

/// `Status::state`: пользователь отключил ПК кнопкой на телефоне.
pub const STATE_DISCONNECTED: &str = "disconnected";

/// STATUS (телефон → ПК). Старые телефоны не присылают необязательные поля.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Status {
    pub state: String,
    /// `APP_LEVEL` телефона; нет поля — приложение старее, чем эта проверка.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_level: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraSide>,
    pub width: u32,
    pub height: u32,
    pub rotation: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom_max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub torch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub torch_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_supported: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_step: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_balance: Option<WhiteBalance>,
    /// Режимы, которые есть у этой камеры.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_balances: Option<Vec<WhiteBalance>>,
    /// Нет поля — камера так не умеет (здесь и в двух следующих).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_lock: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_lock: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stabilization: Option<bool>,
    #[serde(flatten)]
    pub tuning: Tuning,
    /// Кодек следующих за этим сообщением данных; нет поля — H.264.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<Codec>,
    /// Битрейт, если телефон умеет менять его без переподключения.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    /// Размеры из `SIZES`, которые даёт эта камера: (ширина, высота, наибольшая частота).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sizes: Option<Vec<(u32, u32, u32)>>,
    /// Все кодеки, которые телефон умеет кодировать.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codecs: Option<Vec<Codec>>,
    /// Есть у телефонов с версии 1.4: они умеют паузу, звук и сообщают о батарее.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    #[serde(flatten)]
    pub power: Power,
    #[serde(flatten)]
    pub audio: Audio,
}

/// Растёт, когда телефон и ПК учатся чему-то вместе: по нему видно, что одну из программ пора обновить.
pub const APP_LEVEL: u32 = 1;

/// Питание и нагрев телефона.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Power {
    /// Заряд, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charging: Option<bool>,
    /// °C.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_temp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal: Option<Thermal>,
}

/// Состояние звука на телефоне.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Audio {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_source: Option<AudioSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_supported: Option<bool>,
    /// Пояснение для пользователя, например почему системный звук недоступен.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_note: Option<String>,
}

/// Ответ телефона на UDP-запрос поиска.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    #[serde(default)]
    pub proto: u32,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

fn default_port() -> u16 {
    VIDEO_PORT
}

impl Offer {
    pub fn new(id: String, name: String) -> Self {
        Self { proto: 1, kind: "offer".into(), id, name, port: VIDEO_PORT }
    }

    pub fn parse(data: &[u8]) -> Option<Self> {
        serde_json::from_slice::<Self>(data).ok().filter(|o| o.kind == "offer" && o.port != 0)
    }
}

/// Сериализация в JSON для типов протокола (не может завершиться ошибкой).
pub fn to_json(v: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(v).expect("protocol types are always serializable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_round_trip() {
        let mut buf = Vec::new();
        write_message(&mut buf, MSG_VIDEO, &[&video_header(true, -2), b"abc"]).unwrap();
        assert_eq!(&buf[..6], &[0x10, 12, 0, 0, 0, 1]);
        let (kind, payload) = read_message(&mut &buf[..], 100).unwrap();
        assert_eq!(kind, MSG_VIDEO);
        assert_eq!(parse_video(&payload), Some((true, &b"abc"[..])));
        assert_eq!(parse_video(&payload[..8]), None);
        assert_eq!((video_pts(&payload), video_pts(&payload[..8])), (-2, 0));
    }

    #[test]
    fn oversized_and_truncated_messages_fail() {
        let msg = [MSG_STATUS, 0xFF, 0xFF, 0xFF, 0xFF];
        assert_eq!(read_message(&mut &msg[..], 1000).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let msg = [MSG_STATUS, 4, 0, 0, 0, 1];
        assert_eq!(read_message(&mut &msg[..], 1000).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn control_json_matches_v1() {
        let json = |c: Control| String::from_utf8(to_json(&c)).unwrap();
        assert_eq!(
            json(Control::SetCamera { camera: CameraSide::Back }),
            r#"{"cmd":"set_camera","camera":"back"}"#
        );
        assert_eq!(json(Control::SetZoom { zoom: 2.0 }), r#"{"cmd":"set_zoom","zoom":2.0}"#);
        assert_eq!(json(Control::SetTorch { enabled: true }), r#"{"cmd":"set_torch","enabled":true}"#);
        assert_eq!(json(Control::FocusAt { x: 0.5, y: 0.25 }), r#"{"cmd":"focus_at","x":0.5,"y":0.25}"#);
        assert_eq!(json(Control::ResetFocus), r#"{"cmd":"reset_focus"}"#);
        assert_eq!(json(Control::SetExposure { ev: 0.5 }), r#"{"cmd":"set_exposure","ev":0.5}"#);
        // целые числа и лишние поля допустимы, неизвестная команда — ошибка разбора
        let z: Control = serde_json::from_str(r#"{"cmd":"set_zoom","zoom":2,"new":1}"#).unwrap();
        assert_eq!(z, Control::SetZoom { zoom: 2.0 });
        assert!(serde_json::from_str::<Control>(r#"{"cmd":"fly"}"#).is_err());
    }

    #[test]
    fn status_accepts_old_and_new_phones() {
        let old: Status = serde_json::from_str(
            r#"{"state":"starting","camera":"back","width":0,"height":0,"rotation":0,"error":null}"#,
        )
        .unwrap();
        assert_eq!(old.camera, Some(CameraSide::Back));
        assert_eq!((old.zoom, old.torch_available, old.error), (None, None, None));
        let new: Status = serde_json::from_str(
            r#"{"state":"streaming","camera":"front","width":1920,"height":1080,"rotation":180,
                "zoom":1,"zoomMin":0.5,"zoomMax":8,"torchAvailable":false,"exposureStep":0.1}"#,
        )
        .unwrap();
        assert_eq!((new.zoom_min, new.zoom_max, new.exposure_step), (Some(0.5), Some(8.0), Some(0.1)));
    }

    #[test]
    fn hello_is_sanitized() {
        let h: Hello =
            serde_json::from_str(r#"{"width":1280,"height":9,"fps":500,"bitrate":1,"camera":"x"}"#).unwrap();
        let h = h.sanitized();
        assert_eq!(
            (h.width, h.height, h.fps, h.bitrate, h.camera),
            (1280, 720, 60, 500_000, CameraSide::Front)
        );
    }

    #[test]
    fn new_sizes_and_bitrates() {
        for (width, height) in SIZES {
            let h = Hello { width, height, bitrate: 99_000_000, ..Default::default() }.sanitized();
            assert_eq!((h.width, h.height, h.bitrate), (width, height, 50_000_000));
        }
        let h = Hello { width: 7, height: 7, ..Default::default() }.sanitized();
        assert_eq!((h.width, h.height), (1920, 1080));
        assert_eq!(to_json(&Control::SetBitrate { bitrate: 5 }), br#"{"cmd":"set_bitrate","bitrate":5}"#);
        let st: Status = serde_json::from_str(r#"{"sizes":[[3840,2160,30]],"bitrate":7}"#).unwrap();
        assert_eq!((st.sizes, st.bitrate), (Some(vec![(3840, 2160, 30)]), Some(7)));
    }

    #[test]
    fn codecs() {
        // телефон или ПК версии 1.x
        let h: Hello = serde_json::from_str(r#"{"width":1920}"#).unwrap();
        assert_eq!(h.codec, Codec::H264);
        assert_eq!(serde_json::from_str::<Status>(r#"{"state":"streaming"}"#).unwrap().codec, None);
        let h: Hello = serde_json::from_str(r#"{"codec":"h266"}"#).unwrap();
        assert_eq!(h.codec, Codec::H264);
        for c in Codec::ALL {
            let json = to_json(&Hello { codec: c, ..Default::default() });
            assert_eq!(serde_json::from_slice::<Hello>(&json).unwrap().codec, c);
        }
        assert_eq!(Codec::Av1.stream_header(&[0x81, 8, 12, 0, 0x0A, 1]), [0x0A, 1]);
        assert_eq!(Codec::Av1.stream_header(&[0x0A, 1]), [0x0A, 1]);
        assert!(Codec::Av1.stream_header(&[0x81]).is_empty());
        assert_eq!(Codec::H265.stream_header(&[0, 0, 0, 1]), [0, 0, 0, 1]);
        assert!(Codec::Vp9.stream_header(&[1, 1, 0]).is_empty());
    }

    #[test]
    fn version_1_4_phone_and_pc() {
        assert_eq!(<&str>::from(Codec::H265), "hevc");
        assert_eq!(Codec::from("h265".to_owned()), Codec::H265);
        assert_eq!(Codec::detect(&[0, 0, 0, 1, 0x40, 1]), Codec::H265);
        assert_eq!(Codec::detect(&[0, 0, 1, 0x67, 0x42]), Codec::H264);
        assert_eq!(Codec::detect(&[]), Codec::H264);
        let st: Status = serde_json::from_str(
            r#"{"state":"paused","paused":true,"battery":15,"charging":false,"batteryTemp":44.5,
                "thermal":"severe","audioActive":false,"audioSource":"mic_system","audioSupported":true}"#,
        )
        .unwrap();
        assert_eq!((st.paused, st.power.battery, st.power.battery_temp), (Some(true), Some(15), Some(44.5)));
        assert!(st.power.thermal.unwrap() >= Thermal::Severe && Thermal::Moderate < Thermal::Severe);
        assert_eq!(st.audio.audio_source, Some(AudioSource::MicSystem));
        assert_eq!(serde_json::from_slice::<Status>(&to_json(&st)).unwrap(), st);
        let old = String::from_utf8(to_json(&Status::default())).unwrap();
        assert!(!old.contains("battery") && !old.contains("audio"), "{old}");
        assert_eq!(
            to_json(&Control::SetAudio { enabled: true, source: AudioSource::MicSystem }),
            br#"{"cmd":"set_audio","enabled":true,"source":"mic_system"}"#
        );
        assert_eq!(to_json(&Control::SetPaused { paused: true }), br#"{"cmd":"set_paused","paused":true}"#);
    }

    #[test]
    fn camera_controls() {
        assert_eq!(
            to_json(&Control::SetWhiteBalance { mode: WhiteBalance::Daylight }),
            br#"{"cmd":"set_white_balance","mode":"daylight"}"#
        );
        for w in WhiteBalance::ALL {
            assert_eq!(WhiteBalance::from(<&str>::from(w).to_owned()), w);
        }
        let st: Status = serde_json::from_str(
            r#"{"whiteBalance":"cloudy","whiteBalances":["auto","cloudy"],"focusLock":true}"#,
        )
        .unwrap();
        assert_eq!(
            (st.white_balance, st.focus_lock, st.stabilization),
            (Some(WhiteBalance::Cloudy), Some(true), None)
        );
        // ПК версии 1.x о сопряжении не знает
        let h: Hello = serde_json::from_str(r#"{"width":1920}"#).unwrap();
        assert_eq!((h.pairing, h.pc_id.as_str()), (0, ""));
    }

    #[test]
    fn audio_messages() {
        let c = audio_config(&AUDIO_ASC);
        assert_eq!(c, [1, 1, 0x80, 0xBB, 0, 0, 2, 0, 0x11, 0x88]);
        assert_eq!(parse_audio_config(&c), Some((48_000, 1)));
        assert_eq!(parse_audio_config(&c[..7]), None);
        assert_eq!(parse_audio_config(&[2, 1, 0, 0, 0, 0, 0, 0]), None);
        let a = adts(&[7; 100], 48_000, 1).unwrap();
        // длина 107 = 0x6B в битах 30..43
        assert_eq!(a[..7], [0xFF, 0xF1, 0x4C, 0x40, 0x0D, 0x7F, 0xFC]);
        assert_eq!((a.len(), a[7]), (107, 7));
        assert!(adts(&[], 48_000, 1).is_none() && adts(&[0; 9000], 48_000, 1).is_none());
    }

    #[test]
    fn offers() {
        let o = Offer::parse(&to_json(&Offer::new("id".into(), "Pixel".into()))).unwrap();
        assert_eq!((o.name.as_str(), o.port), ("Pixel", VIDEO_PORT));
        assert!(Offer::parse(DISCOVER_REQUEST).is_none());
        assert!(Offer::parse(br#"{"type":"query"}"#).is_none());
    }
}
