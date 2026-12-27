//! Видеокодировщик (MediaCodec) с входной поверхностью.

use ndk::media::media_codec::*;
use ndk::media::media_format::MediaFormat;
use ndk::native_window::NativeWindow;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wificam_core::proto::Codec;

const COLOR_FORMAT_SURFACE: i32 = 0x7F00_0789;
const BITRATE_MODE_VBR: i32 = 1;
const FLAG_KEY_FRAME: u32 = 1;
const FLAG_CODEC_CONFIG: u32 = 2;
const FLAG_END_OF_STREAM: u32 = 4;

pub enum Packet<'a> {
    /// Заголовок потока (SPS+PPS, sequence header).
    Config(&'a [u8]),
    Frame {
        data: &'a [u8],
        pts_us: i64,
        keyframe: bool,
    },
}

struct SendCodec(MediaCodec);
// SAFETY: AMediaCodec не привязан к потоку; после запуска им владеет только поток вывода.
unsafe impl Send for SendCodec {}

#[derive(Clone, Copy, Debug)]
pub struct Video {
    pub size: (i32, i32),
    pub fps: i32,
    pub bitrate: i32,
    /// Камера снимает чаще, чем нужно: лишние кадры отбрасывает кодировщик.
    pub drop_extra: bool,
}

pub struct Encoder {
    stop: Arc<AtomicBool>,
    bitrate: Arc<AtomicI32>,
    thread: Option<JoinHandle<()>>,
}

impl Encoder {
    /// Возвращает кодировщик и поверхность, в которую должна снимать камера.
    /// `candidates` — кодировщики в порядке предпочтения; выбранный кодек сообщается через
    /// `on_codec` до первых данных.
    pub fn start(
        candidates: &[EncoderInfo],
        video: &Video,
        on_codec: impl FnOnce(Codec),
        sink: impl FnMut(Packet) + Send + 'static,
    ) -> Result<(Self, NativeWindow), String> {
        let mut last = "no video encoder".to_owned();
        let (kind, codec, surface) = candidates
            .iter()
            .find_map(|c| match create(c, video) {
                Ok((codec, surface)) => Some((c.codec, codec, surface)),
                Err(e) => {
                    log::warn!("{c:?}: {e}");
                    last = e;
                    None
                }
            })
            .ok_or(last)?;
        on_codec(kind);
        codec.start().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let bitrate = Arc::new(AtomicI32::new(video.bitrate));
        let (codec, flag, rate) = (SendCodec(codec), stop.clone(), bitrate.clone());
        let thread = thread::Builder::new()
            .name("encoder".into())
            .spawn(move || {
                let codec = codec; // забираем обёртку целиком, а не поле
                output_loop(kind, &codec.0, &flag, &rate, sink);
                let _ = codec.0.stop();
            })
            .map_err(|e| e.to_string())?;
        Ok((Self { stop, bitrate, thread: Some(thread) }, surface))
    }

    /// Действует сразу, поток не прерывается.
    pub fn set_bitrate(&self, bitrate: i32) {
        self.bitrate.store(bitrate, Ordering::Relaxed);
    }
}

impl Drop for Encoder {
    /// Камеру нужно закрыть раньше: поверхность перестаёт работать вместе с кодировщиком.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Кодировщик телефона. Без имени — выбор системы.
#[derive(Clone, Debug, PartialEq)]
pub struct EncoderInfo {
    pub codec: Codec,
    pub name: Option<String>,
}

fn create(info: &EncoderInfo, v: &Video) -> Result<(MediaCodec, NativeWindow), String> {
    let mut last = String::new();
    // часть кодировщиков не принимает low-latency — тогда повторяем без него
    for low_latency in [true, false] {
        let mut f = MediaFormat::new();
        f.set_str("mime", info.codec.mime());
        f.set_i32("width", v.size.0);
        f.set_i32("height", v.size.1);
        f.set_i32("color-format", COLOR_FORMAT_SURFACE);
        f.set_i32("bitrate", v.bitrate);
        f.set_i32("frame-rate", v.fps);
        f.set_i32("i-frame-interval", 1);
        f.set_i32("bitrate-mode", BITRATE_MODE_VBR);
        f.set_i32("priority", 0);
        if v.drop_extra {
            f.set_f32("max-fps-to-encoder", v.fps as f32);
        }
        if low_latency {
            f.set_i32("low-latency", 1);
        }
        let codec = match &info.name {
            Some(name) => MediaCodec::from_codec_name(name),
            None => MediaCodec::from_encoder_type(info.codec.mime()),
        }
        .ok_or("encoder not found")?;
        let surface = codec
            .configure(&f, None, MediaCodecDirection::Encoder)
            .and_then(|()| codec.create_input_surface());
        match surface {
            Ok(s) => return Ok((codec, s)),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

fn output_loop(
    kind: Codec,
    codec: &MediaCodec,
    stop: &AtomicBool,
    bitrate: &AtomicI32,
    mut sink: impl FnMut(Packet),
) {
    let mut config_sent = false;
    let mut send_config = |sink: &mut dyn FnMut(Packet), data: &[u8]| {
        let data = kind.stream_header(data);
        if !config_sent && !data.is_empty() {
            config_sent = true;
            sink(Packet::Config(data));
        }
    };
    let mut current = bitrate.load(Ordering::Relaxed);
    while !stop.load(Ordering::Relaxed) {
        let wanted = bitrate.load(Ordering::Relaxed);
        if wanted != current {
            current = wanted;
            let mut f = MediaFormat::new();
            f.set_i32("video-bitrate", wanted);
            if let Err(e) = codec.set_parameters(f) {
                log::warn!("set bitrate: {e}");
            }
        }
        match codec.dequeue_output_buffer(Duration::from_millis(10)) {
            Ok(DequeuedOutputBufferInfoResult::OutputFormatChanged) => {
                let format = codec.output_format();
                let mut cfg = Vec::new();
                for key in ["csd-0", "csd-1"] {
                    cfg.extend_from_slice(format.buffer(key).unwrap_or_default());
                }
                send_config(&mut sink, &cfg);
            }
            Ok(DequeuedOutputBufferInfoResult::Buffer(buffer)) => {
                let info = *buffer.info();
                let start = info.offset().max(0) as usize;
                let data =
                    buffer.buffer().get(start..start + info.size().max(0) as usize).unwrap_or_default();
                if info.flags() & FLAG_CODEC_CONFIG != 0 {
                    send_config(&mut sink, data);
                } else if !data.is_empty() {
                    sink(Packet::Frame {
                        data,
                        pts_us: info.presentation_time_us(),
                        keyframe: info.flags() & FLAG_KEY_FRAME != 0,
                    });
                }
                if codec.release_output_buffer(buffer, false).is_err()
                    || info.flags() & FLAG_END_OF_STREAM != 0
                {
                    break;
                }
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!("encoder output: {e}");
                break;
            }
        }
    }
}
