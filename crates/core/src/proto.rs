//! Сетевой протокол WiFiCam (совместим с версией 1.1.0).
//!
//! TCP-сообщение: `[u8 type][u32 len LE][payload]`.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const DISCOVERY_PORT: u16 = 45890;
pub const VIDEO_PORT: u16 = 45891;
pub const DISCOVER_REQUEST: &[u8] = b"WIFICAM_DISCOVER_V1";

pub const MSG_HELLO: u8 = 0x01;
pub const MSG_CONTROL: u8 = 0x02;
pub const MSG_STATUS: u8 = 0x03;
pub const MSG_VIDEO: u8 = 0x10;
pub const MSG_CONFIG: u8 = 0x11;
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
}

impl From<String> for Codec {
    fn from(s: String) -> Self {
        Self::ALL.into_iter().find(|c| <&str>::from(*c) == s).unwrap_or_default()
    }
}

impl From<Codec> for &'static str {
    fn from(c: Codec) -> Self {
        match c {
            Codec::H264 => "h264",
            Codec::H265 => "h265",
            Codec::Av1 => "av1",
            Codec::Vp9 => "vp9",
        }
    }
}

/// Размеры кадра, которые можно выбрать. Версия 1.x знает только 720p и 1080p.
pub const SIZES: [(u32, u32); 5] = [(960, 540), (1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
pub const MAX_SIZE: (u32, u32) = SIZES[4];
pub const BITRATE_RANGE: (u32, u32) = (1_000_000, 50_000_000);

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
    SetBitrate {
        bitrate: u32,
    },
}

/// `Status::state`: пользователь отключил ПК кнопкой на телефоне.
pub const STATE_DISCONNECTED: &str = "disconnected";

/// STATUS (телефон → ПК). Старые телефоны не присылают необязательные поля.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Status {
    pub state: String,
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
            (1280, 720, 60, 1_000_000, CameraSide::Front)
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
    fn offers() {
        let o = Offer::parse(&to_json(&Offer::new("id".into(), "Pixel".into()))).unwrap();
        assert_eq!((o.name.as_str(), o.port), ("Pixel", VIDEO_PORT));
        assert!(Offer::parse(DISCOVER_REQUEST).is_none());
        assert!(Offer::parse(br#"{"type":"query"}"#).is_none());
    }
}
