//! Форматы камеры и микрофона и работа с AM_MEDIA_TYPE.

use crate::Kind;
use std::mem::size_of;
use windows::Win32::Foundation::{E_OUTOFMEMORY, RECT};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVE_FORMAT_PCM};
use windows::Win32::Media::MediaFoundation::{
    FORMAT_VideoInfo, FORMAT_WaveFormatEx, MEDIATYPE_Audio, MEDIATYPE_Video, AM_MEDIA_TYPE, MEDIASUBTYPE_PCM,
    VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
use windows_core::{Result, GUID, PWSTR};

/// 60 к/с в единицах 100 нс. Если телефон снимает реже, кадры повторяются.
pub const FRAME_DURATION: i64 = 166_667;

/// Звук: s16, моно, 48 кГц.
pub const AUDIO_RATE: usize = 48_000;
/// 20 мс звука в единицах 100 нс и в байтах.
const CHUNK_DURATION: i64 = 200_000;
pub const CHUNK_BYTES: usize = AUDIO_RATE / 50 * 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pixel {
    I420,
    Yuy2,
    Nv12,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub width: i32,
    pub height: i32,
    pub pixel: Pixel,
}

const fn f(width: i32, height: i32, pixel: Pixel) -> Format {
    Format { width, height, pixel }
}

/// Порядок важен: Chromium/Discord понимает I420 и YUY2, но не NV12, поэтому I420 первый.
/// NV12 оставлен для ffmpeg и других приложений.
pub const FORMATS: [Format; 6] = [
    f(1920, 1080, Pixel::I420),
    f(1280, 720, Pixel::I420),
    f(1920, 1080, Pixel::Yuy2),
    f(1280, 720, Pixel::Yuy2),
    f(1920, 1080, Pixel::Nv12),
    f(1280, 720, Pixel::Nv12),
];

/// Что отдаёт пин.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Media {
    Video(Format),
    Audio,
}

impl Media {
    pub fn all(kind: Kind) -> Vec<Media> {
        match kind {
            Kind::Camera => FORMATS.map(Media::Video).to_vec(),
            Kind::Microphone => vec![Media::Audio],
        }
    }

    /// Размер одного образца.
    pub fn bytes(&self) -> usize {
        match self {
            Media::Video(f) => f.bytes(),
            Media::Audio => CHUNK_BYTES,
        }
    }

    /// Длительность одного образца, 100 нс.
    pub fn duration(&self) -> i64 {
        match self {
            Media::Video(_) => FRAME_DURATION,
            Media::Audio => CHUNK_DURATION,
        }
    }

    /// Заполненный AM_MEDIA_TYPE; блок `pbFormat` принадлежит вызывающему.
    pub fn media_type(&self) -> Result<AM_MEDIA_TYPE> {
        if let Media::Video(f) = self {
            return f.media_type();
        }
        let info = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: AUDIO_RATE as u32,
            nAvgBytesPerSec: AUDIO_RATE as u32 * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        Ok(AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Audio,
            subtype: MEDIASUBTYPE_PCM,
            bFixedSizeSamples: true.into(),
            lSampleSize: 2,
            formattype: FORMAT_WaveFormatEx,
            cbFormat: size_of::<WAVEFORMATEX>() as u32,
            pbFormat: task_alloc(&[info])?.cast(),
            ..Default::default()
        })
    }

    /// То же, но и сама структура выделена через CoTaskMemAlloc.
    pub fn alloc_media_type(&self) -> Result<*mut AM_MEDIA_TYPE> {
        let mt = self.media_type()?;
        let format = mt.pbFormat;
        // SAFETY: побитовая копия; исходный mt не имеет деструктора и больше не используется.
        unsafe {
            let p = CoTaskMemAlloc(size_of::<AM_MEDIA_TYPE>()) as *mut AM_MEDIA_TYPE;
            if p.is_null() {
                CoTaskMemFree(Some(format.cast()));
                return Err(E_OUTOFMEMORY.into());
            }
            p.write(mt);
            Ok(p)
        }
    }

    /// Находит наш формат, соответствующий типу.
    ///
    /// # Safety
    /// `mt` — нулевой указатель или корректный AM_MEDIA_TYPE.
    pub unsafe fn matching(kind: Kind, mt: *const AM_MEDIA_TYPE) -> Option<Media> {
        if kind == Kind::Camera {
            return Format::matching(mt).map(Media::Video);
        }
        let mt = mt.as_ref()?;
        if mt.majortype != MEDIATYPE_Audio
            || mt.formattype != FORMAT_WaveFormatEx
            || mt.pbFormat.is_null()
            || (mt.cbFormat as usize) < size_of::<WAVEFORMATEX>()
        {
            return None;
        }
        let f = mt.pbFormat.cast::<WAVEFORMATEX>().read_unaligned();
        let (tag, channels, rate, bits) = (f.wFormatTag, f.nChannels, f.nSamplesPerSec, f.wBitsPerSample);
        ((tag as u32, channels, rate as usize, bits) == (WAVE_FORMAT_PCM, 1, AUDIO_RATE, 16))
            .then_some(Media::Audio)
    }
}

impl Format {
    pub fn bytes(&self) -> usize {
        let pixels = (self.width * self.height) as usize;
        if self.pixel == Pixel::Yuy2 {
            pixels * 2
        } else {
            pixels * 3 / 2
        }
    }

    fn fourcc(&self) -> u32 {
        u32::from_le_bytes(match self.pixel {
            Pixel::I420 => *b"I420",
            Pixel::Yuy2 => *b"YUY2",
            Pixel::Nv12 => *b"NV12",
        })
    }

    fn subtype(&self) -> GUID {
        GUID { data1: self.fourcc(), ..GUID::from_u128(0x00000000_0000_0010_8000_00aa00389b71) }
    }

    fn media_type(&self) -> Result<AM_MEDIA_TYPE> {
        let rect = RECT { left: 0, top: 0, right: self.width, bottom: self.height };
        let info = VIDEOINFOHEADER {
            rcSource: rect,
            rcTarget: rect,
            AvgTimePerFrame: FRAME_DURATION,
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.width,
                biHeight: self.height,
                biPlanes: 1,
                biBitCount: if self.pixel == Pixel::Yuy2 { 16 } else { 12 },
                biCompression: self.fourcc(),
                biSizeImage: self.bytes() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        Ok(AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Video,
            subtype: self.subtype(),
            bFixedSizeSamples: true.into(),
            lSampleSize: self.bytes() as u32,
            formattype: FORMAT_VideoInfo,
            cbFormat: size_of::<VIDEOINFOHEADER>() as u32,
            pbFormat: task_alloc(&[info])?.cast(),
            ..Default::default()
        })
    }

    /// # Safety
    /// Как у [`Media::matching`].
    unsafe fn matching(mt: *const AM_MEDIA_TYPE) -> Option<Format> {
        let mt = mt.as_ref()?;
        if mt.majortype != MEDIATYPE_Video
            || mt.formattype != FORMAT_VideoInfo
            || mt.pbFormat.is_null()
            || (mt.cbFormat as usize) < size_of::<VIDEOINFOHEADER>()
        {
            return None;
        }
        let bmi = mt.pbFormat.cast::<VIDEOINFOHEADER>().read_unaligned().bmiHeader;
        FORMATS.into_iter().find(|f| {
            (f.width, f.height) == (bmi.biWidth, bmi.biHeight)
                && (mt.subtype == f.subtype() || bmi.biCompression == f.fourcc())
        })
    }
}

/// Копирует данные в память COM.
fn task_alloc<T: Copy>(data: &[T]) -> Result<*mut T> {
    // SAFETY: выделено ровно size_of_val(data) байт.
    unsafe {
        let p = CoTaskMemAlloc(size_of_val(data)) as *mut T;
        if p.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        Ok(p)
    }
}

/// Строка UTF-16 с нулём на конце в памяти COM.
pub fn task_string(s: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
    task_alloc(&wide).map(PWSTR)
}

/// Копирует имя в поле фиксированной длины, оставляя завершающий ноль.
pub fn fixed_name(s: &str) -> [u16; 128] {
    let mut out = [0; 128];
    for (d, c) in out.iter_mut().take(127).zip(s.encode_utf16()) {
        *d = c;
    }
    out
}
