//! Декодеры видео и звука на FFmpeg. В готовых сборках (`cargo xtask`) он встроен в программу, а при
//! обычном `cargo build` загружается из системы: подходят FFmpeg 4–9, заголовки не нужны.

#[cfg(not(static_ffmpeg))]
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{self, NonNull};
use std::sync::Mutex;
use wificam_core::convert::Source;
use wificam_core::proto::Codec;

/// Поддерживаемые версии libavcodec: раскладка начала AVFrame/AVPacket в них одинакова.
#[cfg(not(static_ffmpeg))]
const AVCODEC_MAJORS: std::ops::RangeInclusive<u32> = 58..=63;

const AV_PKT_FLAG_KEY: c_int = 1;
const AV_LOG_FATAL: c_int = 8;
const SAMPLE_FLTP: c_int = 8;
const PIX_YUV420P: c_int = 0;
const PIX_YUVJ420P: c_int = 12;
const PIX_NV12: c_int = 23;

/// Начало структуры AVFrame (публичный ABI).
#[repr(C)]
struct AVFrame {
    data: [*const u8; 8],
    linesize: [c_int; 8],
    extended_data: *mut c_void,
    width: c_int,
    height: c_int,
    nb_samples: c_int,
    format: c_int,
}

/// Начало структуры AVPacket (публичный ABI).
#[repr(C)]
struct AVPacket {
    buf: *mut c_void,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: c_int,
    stream_index: c_int,
    flags: c_int,
}

macro_rules! ffmpeg_api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            // библиотеки живут, пока используются функции из них
            #[cfg(not(static_ffmpeg))]
            _libs: Vec<Library>,
        }
        #[cfg(static_ffmpeg)]
        impl Api {
            fn linked() -> Self {
                extern "C" {
                    $(fn $name($(_: $arg),*) $(-> $ret)?;)*
                }
                Self { $($name,)* }
            }
        }
        #[cfg(not(static_ffmpeg))]
        impl Api {
            /// SAFETY: `libs` должны быть libavcodec и соответствующая ей libavutil.
            unsafe fn resolve(libs: Vec<Library>) -> Result<Self, libloading::Error> {
                $(let $name = {
                    let name = concat!(stringify!($name), "\0").as_bytes();
                    let mut found = libs[0].get(name);
                    for lib in &libs[1..] {
                        found = found.or_else(|_| lib.get(name));
                    }
                    *found?
                };)*
                Ok(Self { $($name,)* _libs: libs })
            }
        }
    };
}

ffmpeg_api! {
    avcodec_find_decoder_by_name: fn(*const c_char) -> *const c_void;
    avcodec_alloc_context3: fn(*const c_void) -> *mut c_void;
    avcodec_open2: fn(*mut c_void, *const c_void, *mut *mut c_void) -> c_int;
    avcodec_free_context: fn(*mut *mut c_void);
    avcodec_flush_buffers: fn(*mut c_void);
    avcodec_send_packet: fn(*mut c_void, *const AVPacket) -> c_int;
    avcodec_receive_frame: fn(*mut c_void, *mut AVFrame) -> c_int;
    av_packet_alloc: fn() -> *mut AVPacket;
    av_packet_free: fn(*mut *mut AVPacket);
    av_packet_unref: fn(*mut AVPacket);
    av_new_packet: fn(*mut AVPacket, c_int) -> c_int;
    av_frame_alloc: fn() -> *mut AVFrame;
    av_frame_free: fn(*mut *mut AVFrame);
    av_frame_unref: fn(*mut AVFrame);
    av_dict_set: fn(*mut *mut c_void, *const c_char, *const c_char, c_int) -> c_int;
    av_dict_free: fn(*mut *mut c_void);
    av_log_set_level: fn(c_int);
}

#[cfg(static_ffmpeg)]
fn load_api() -> Result<Api, String> {
    Ok(Api::linked())
}

#[cfg(not(static_ffmpeg))]
fn load_api() -> Result<Api, String> {
    let mut last = String::new();
    for major in AVCODEC_MAJORS.rev() {
        // avutil всегда отстаёт от avcodec на две мажорные версии
        let names = if cfg!(windows) {
            [format!("avcodec-{major}.dll"), format!("avutil-{}.dll", major - 2)]
        } else {
            [format!("libavcodec.so.{major}"), format!("libavutil.so.{}", major - 2)]
        };
        // SAFETY: загружаются системные/поставляемые с приложением библиотеки FFmpeg.
        let libs: Result<Vec<_>, _> = names.iter().map(|n| unsafe { Library::new(n) }).collect();
        match libs {
            // SAFETY: имена и сигнатуры соответствуют публичному API FFmpeg.
            Ok(libs) => return unsafe { Api::resolve(libs) }.map_err(|e| e.to_string()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// Кодеки, которые декодирует установленный FFmpeg.
static SUPPORTED: Mutex<Vec<Codec>> = Mutex::new(Vec::new());

/// Ищет FFmpeg в системе; `false` — его нет или он не умеет H.264.
pub fn detect() -> bool {
    let found = match load_api() {
        Ok(api) => Codec::ALL.into_iter().filter(|&c| find(&api, c).is_some()).collect(),
        Err(_) => Vec::new(),
    };
    crate::log!("decoders: {found:?}");
    let ok = found.contains(&Codec::H264);
    *SUPPORTED.lock().unwrap() = found;
    ok
}

pub fn supports(codec: Codec) -> bool {
    SUPPORTED.lock().unwrap().contains(&codec)
}

/// По имени, а не по номеру кодека: встроенный декодер «av1» работает только с видеокартой,
/// а программный — это dav1d или libaom.
fn find(api: &Api, codec: Codec) -> Option<NonNull<c_void>> {
    let names: &[&CStr] = match codec {
        Codec::H264 => &[c"h264", c"libopenh264"],
        Codec::H265 => &[c"hevc"],
        Codec::Av1 => &[c"libdav1d", c"libaom-av1"],
        Codec::Vp9 => &[c"vp9", c"libvpx-vp9"],
    };
    // SAFETY: функция только ищет имя в списке и возвращает статический объект.
    names
        .iter()
        .find_map(|n| NonNull::new(unsafe { (api.avcodec_find_decoder_by_name)(n.as_ptr()) }.cast_mut()))
}

/// Открытый декодер FFmpeg.
struct Codecs {
    api: Api,
    ctx: NonNull<c_void>,
    pkt: NonNull<AVPacket>,
    frame: NonNull<AVFrame>,
}

// SAFETY: контекст FFmpeg не привязан к потоку; одновременный доступ исключён через &mut self.
unsafe impl Send for Codecs {}

impl Codecs {
    fn open(
        find: impl FnOnce(&Api) -> Option<NonNull<c_void>>,
        name: &str,
        threads: &CStr,
    ) -> Result<Self, String> {
        let api = load_api()?;
        let codec = find(&api).ok_or_else(|| format!("no {name} decoder"))?;
        let codec: *const c_void = codec.as_ptr();
        // SAFETY: последовательность вызовов соответствует документации libavcodec,
        // все указатели проверяются.
        unsafe {
            (api.av_log_set_level)(AV_LOG_FATAL);
            let mut ctx = (api.avcodec_alloc_context3)(codec);
            let mut pkt = (api.av_packet_alloc)();
            let mut frame = (api.av_frame_alloc)();

            let mut opts: *mut c_void = ptr::null_mut();
            let set = |opts: &mut *mut c_void, k: &CStr, v: &CStr| {
                (api.av_dict_set)(opts, k.as_ptr(), v.as_ptr(), 0);
            };
            set(&mut opts, c"flags", c"low_delay");
            set(&mut opts, c"threads", threads);
            let rc = if ctx.is_null() { -1 } else { (api.avcodec_open2)(ctx, codec, &mut opts) };
            (api.av_dict_free)(&mut opts);

            match (NonNull::new(ctx), NonNull::new(pkt), NonNull::new(frame)) {
                (Some(ctx), Some(pkt), Some(frame)) if rc >= 0 => Ok(Self { api, ctx, pkt, frame }),
                _ => {
                    (api.avcodec_free_context)(&mut ctx);
                    (api.av_packet_free)(&mut pkt);
                    (api.av_frame_free)(&mut frame);
                    Err(format!("avcodec_open2 failed ({rc})"))
                }
            }
        }
    }

    /// Сбрасывает состояние (смена камеры или параметров кодирования).
    fn reset(&mut self) {
        // SAFETY: контекст открыт в new().
        unsafe { (self.api.avcodec_flush_buffers)(self.ctx.as_ptr()) }
    }

    /// Декодирует пакет и вызывает `on_frame` для каждого готового кадра.
    fn decode(&mut self, data: &[u8], keyframe: bool, mut on_frame: impl FnMut(&AVFrame)) {
        let Ok(len) = c_int::try_from(data.len()) else { return };
        if len == 0 {
            return;
        }
        let (ctx, pkt, frame) = (self.ctx.as_ptr(), self.pkt.as_ptr(), self.frame.as_ptr());
        // SAFETY: av_new_packet выделяет len байт (плюс нулевой хвост); кадр действителен
        // от успешного receive_frame до av_frame_unref.
        unsafe {
            if (self.api.av_new_packet)(pkt, len) < 0 {
                return;
            }
            ptr::copy_nonoverlapping(data.as_ptr(), (*pkt).data, data.len());
            (*pkt).flags = if keyframe { AV_PKT_FLAG_KEY } else { 0 };
            // Ошибка разбора повреждённого пакета не мешает забрать готовые кадры.
            (self.api.avcodec_send_packet)(ctx, pkt);
            (self.api.av_packet_unref)(pkt);
            while (self.api.avcodec_receive_frame)(ctx, frame) >= 0 {
                on_frame(&*frame);
                (self.api.av_frame_unref)(frame);
            }
        }
    }
}

pub struct Decoder(Codecs);

impl Decoder {
    pub fn new(kind: Codec) -> Result<Self, String> {
        // Потоки по кадрам добавили бы задержку. dav1d с low_delay её не добавляет.
        let threads = if kind == Codec::Av1 { c"4" } else { c"1" };
        Codecs::open(|api| find(api, kind), kind.label(), threads).map(Self)
    }

    pub fn reset(&mut self) {
        self.0.reset();
    }

    /// `on_frame(кадр, ширина, высота)` вызывается для каждого готового кадра.
    pub fn decode(&mut self, data: &[u8], keyframe: bool, mut on_frame: impl FnMut(Source, usize, usize)) {
        self.0.decode(data, keyframe, |f| {
            // SAFETY: кадр получен от декодера и жив до конца вызова.
            if let Some((src, w, h)) = unsafe { view(f) } {
                on_frame(src, w, h);
            }
        });
    }
}

/// AAC с заголовками ADTS → s16, моно.
pub struct AudioDecoder(Codecs);

impl AudioDecoder {
    pub fn new() -> Result<Self, String> {
        // SAFETY: функция только ищет имя в списке и возвращает статический объект.
        let find = |api: &Api| {
            NonNull::new(unsafe { (api.avcodec_find_decoder_by_name)(c"aac".as_ptr()) }.cast_mut())
        };
        Codecs::open(find, "AAC", c"1").map(Self)
    }

    pub fn decode(&mut self, data: &[u8], channels: u8, out: &mut Vec<i16>) {
        self.0.decode(data, true, |f| {
            let (Ok(n), SAMPLE_FLTP) = (usize::try_from(f.nb_samples), f.format) else { return };
            let planes = &f.data[..channels.clamp(1, 2) as usize];
            if n > 1 << 16 || planes.iter().any(|p| p.is_null()) {
                return;
            }
            // SAFETY: в формате FLTP на каждый канал приходится nb_samples значений f32, а число
            // каналов совпадает с указанным в заголовке ADTS, который мы сами и записали.
            let sample = |i: usize| planes.iter().map(|p| unsafe { *p.cast::<f32>().add(i) }).sum::<f32>();
            let scale = i16::MAX as f32 / planes.len() as f32;
            out.extend((0..n).map(|i| (sample(i) * scale) as i16));
        });
    }
}

/// SAFETY: `f` — кадр, полученный от avcodec_receive_frame.
unsafe fn view(f: &AVFrame) -> Option<(Source<'_>, usize, usize)> {
    let (w, h) = (usize::try_from(f.width).ok()?, usize::try_from(f.height).ok()?);
    if w < 2 || h < 2 || w % 2 != 0 || h % 2 != 0 {
        return None;
    }
    let plane = |i: usize, row_bytes: usize, rows: usize| {
        let stride = usize::try_from(f.linesize[i]).ok().filter(|&s| s >= row_bytes)?;
        if f.data[i].is_null() {
            return None;
        }
        Some((std::slice::from_raw_parts(f.data[i], stride * (rows - 1) + row_bytes), stride))
    };
    let (y, ys) = plane(0, w, h)?;
    let src = match f.format {
        PIX_YUV420P | PIX_YUVJ420P => {
            let (u, us) = plane(1, w / 2, h / 2)?;
            let (v, vs) = plane(2, w / 2, h / 2)?;
            Source::I420 { y, u, v, ys, us, vs }
        }
        PIX_NV12 => {
            let (uv, uvs) = plane(1, w, h / 2)?;
            Source::Nv12 { y, uv, ys, uvs }
        }
        _ => return None,
    };
    Some((src, w, h))
}

impl Drop for Codecs {
    fn drop(&mut self) {
        let (mut ctx, mut pkt, mut frame) = (self.ctx.as_ptr(), self.pkt.as_ptr(), self.frame.as_ptr());
        // SAFETY: указатели получены в new() и освобождаются один раз.
        unsafe {
            (self.api.av_frame_free)(&mut frame);
            (self.api.av_packet_free)(&mut pkt);
            (self.api.avcodec_free_context)(&mut ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "нужен FFmpeg со всеми кодеками (в Windows — DLL из dist/windows)"]
    fn live_all_decoders_open() {
        assert!(detect());
        for codec in Codec::ALL {
            assert!(supports(codec), "{codec:?}");
            Decoder::new(codec).unwrap().decode(&[0, 0, 1, 2], true, |_, _, _| panic!("кадр из мусора"));
        }
        let mut pcm = Vec::new();
        AudioDecoder::new().unwrap().decode(&[1, 2, 3, 4, 5, 6, 7, 8], 1, &mut pcm);
        assert!(pcm.is_empty());
    }
}
