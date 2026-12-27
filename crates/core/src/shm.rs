//! Разделяемая память между ПК-приложением и DirectShow-фильтром (Windows).
//!
//! Формат совместим с версией 1.x: 64 байта заголовка, затем упакованный NV12.
//! `seq` — seqlock: нечётное значение означает, что идёт запись.

pub const MAP_NAME: &str = "Local\\WiFiCamFrames_v1";
pub const EVENT_NAME: &str = "Local\\WiFiCamNewFrame_v1";
pub const HEADER_SIZE: usize = 64;
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAP_SIZE: usize = HEADER_SIZE + MAX_FRAME_BYTES;

#[repr(C)]
pub struct FrameHeader {
    pub seq: i64,
    pub width: i32,
    pub height: i32,
    pub active: i32,
    pub reserved: i32,
    pub timestamp_us: i64,
}

const _: () = assert!(std::mem::size_of::<FrameHeader>() <= HEADER_SIZE);

/// Кольцо PCM (s16le, 48 кГц, моно) для DirectShow-микрофона. Формат совместим с версией 1.4.
pub mod audio {
    pub const MAP_NAME: &str = "Local\\WiFiCamAudio_v1";
    pub const MAGIC: i32 = 0x3141_4357;
    pub const HEADER_SIZE: usize = 64;
    pub const CAPACITY: usize = 1 << 18;
    pub const MAP_SIZE: usize = HEADER_SIZE + CAPACITY;

    #[repr(C)]
    pub struct AudioHeader {
        pub magic: i32,
        pub rate: i32,
        pub channels: i32,
        pub bits: i32,
        /// 1 — фильтр отдаёт тишину.
        pub muted: i32,
        pub reserved: i32,
        /// Сколько байт записано за всё время; меняет приложение.
        pub written: i64,
        /// Сколько прочитано; меняет фильтр.
        pub read: i64,
    }

    const _: () = assert!(std::mem::offset_of!(AudioHeader, written) == 24);
}
