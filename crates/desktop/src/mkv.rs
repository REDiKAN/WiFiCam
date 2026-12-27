//! Запись Matroska без перекодирования: видео и AAC кладутся в файл такими, какими их прислал телефон.
//!
//! Файл остаётся читаемым и при обрыве: группа кадров дописывается целиком, а длительность и указатель
//! для перемотки добавляются в конце.

use std::io::{self, Seek, SeekFrom, Write};
use wificam_core::proto::{Codec, AUDIO_ASC, AUDIO_RATE};

/// Что нужно знать о видео до первого кадра.
#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub codec: Codec,
    /// Заголовок потока: SPS/PPS, VPS/SPS/PPS или OBU; для VP9 пуст.
    pub header: Vec<u8>,
    pub size: (u32, u32),
}

const VIDEO_TRACK: u8 = 1;
const AUDIO_TRACK: u8 = 2;
/// Время блока внутри группы — 16 бит со знаком; группа без ключевых кадров не должна расти бесконечно.
const MAX_CLUSTER_MS: i64 = 5_000;
/// Место под SeekHead с одной записью (40 байт) и остаток под Void.
const RESERVED: usize = 48;
const VOID_HEADER: usize = 9;

fn id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    out.extend_from_slice(&bytes[id.leading_zeros() as usize / 8..]);
}

/// Элемент EBML; длина всегда в 8 байтах — так проще и не мешает чтению.
fn element(out: &mut Vec<u8>, name: u32, data: &[u8]) {
    id(out, name);
    out.extend_from_slice(&(data.len() as u64 | 1 << 56).to_be_bytes());
    out.extend_from_slice(data);
}

fn uint(out: &mut Vec<u8>, name: u32, value: u64) {
    element(out, name, &value.to_be_bytes());
}

fn master(out: &mut Vec<u8>, name: u32, fill: impl FnOnce(&mut Vec<u8>)) {
    let mut data = Vec::new();
    fill(&mut data);
    element(out, name, &data);
}

/// Единицы NAL из потока Annex-B.
fn nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends = starts.iter().skip(1).copied().chain([data.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&s, e)| {
            let nal = &data[s + 3..e];
            // нули перед следующим стартовым кодом к данным не относятся
            &nal[..nal.iter().rposition(|b| *b != 0).map_or(0, |p| p + 1)]
        })
        .filter(|n| !n.is_empty())
        .collect()
}

fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    if codec == Codec::H265 {
        nal[0] >> 1 & 0x3F
    } else {
        nal[0] & 0x1F
    }
}

/// CodecPrivate; `None` — в заголовке нет нужных данных.
fn codec_private(codec: Codec, header: &[u8]) -> Option<Vec<u8>> {
    let of_type = |t: u8| nals(header).into_iter().find(|n| nal_type(codec, n) == t);
    let with_len = |out: &mut Vec<u8>, nal: &[u8]| {
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
    };
    match codec {
        Codec::H264 => {
            let (sps, pps) = (of_type(7).filter(|s| s.len() >= 4)?, of_type(8)?);
            let mut out = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
            with_len(&mut out, sps);
            out.push(1);
            with_len(&mut out, pps);
            if matches!(sps[1], 100 | 110 | 122 | 144) {
                out.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0]); // 4:2:0, 8 бит
            }
            Some(out)
        }
        Codec::H265 => {
            let (vps, sps, pps) = (of_type(32)?, of_type(33)?, of_type(34)?);
            // general_profile_tier_level — 12 байт сразу после заголовка NAL и байта с числом слоёв
            let raw = unescape(sps);
            let (layers, profile) = (*raw.get(2)?, raw.get(3..15)?);
            let mut out = vec![1];
            out.extend_from_slice(profile);
            out.extend_from_slice(&[0xF0, 0, 0xFC, 0xFD, 0xF8, 0xF8, 0, 0]);
            let temporal_layers = (layers >> 1 & 7) + 1;
            out.push(temporal_layers << 3 | (layers & 1) << 2 | 3);
            out.push(3);
            for (kind, nal) in [(32, vps), (33, sps), (34, pps)] {
                out.extend_from_slice(&[0x80 | kind, 0, 1]);
                with_len(&mut out, nal);
            }
            Some(out)
        }
        Codec::Av1 => {
            let (profile, level, tier) = av1_sequence(header)?;
            // 8 бит, 4:2:0
            let mut out = vec![0x81, profile << 5 | level, tier << 7 | 0x0C, 0];
            out.extend_from_slice(header);
            Some(out)
        }
        Codec::Vp9 => Some(Vec::new()),
    }
}

/// Убирает байты 03, вставленные против ложных стартовых кодов.
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    for &b in nal {
        if b != 3 || !out.ends_with(&[0, 0]) {
            out.push(b);
        }
    }
    out
}

/// (профиль, уровень, ярус) из OBU с заголовком последовательности.
fn av1_sequence(obu: &[u8]) -> Option<(u8, u8, u8)> {
    if obu.first()? >> 3 & 15 != 1 {
        return None;
    }
    let mut start = if obu[0] & 4 != 0 { 2 } else { 1 };
    if obu[0] & 2 != 0 {
        while obu.get(start)? & 0x80 != 0 {
            start += 1;
        }
        start += 1;
    }
    let data = obu.get(start..)?;
    let bits = |from: usize, n: usize| {
        (from..from + n).try_fold(0u32, |v, i| Some(v << 1 | (data.get(i / 8)? >> (7 - i % 8) & 1) as u32))
    };
    let profile = bits(0, 3)? as u8;
    if bits(4, 1)? == 1 {
        return Some((profile, bits(5, 5)? as u8, 0)); // reduced_still_picture_header
    }
    if bits(5, 1)? == 1 {
        return Some((profile, 31, 0)); // с timing_info уровень далеко; 31 — «без ограничений»
    }
    let level = bits(24, 5)? as u8;
    Some((profile, level, if level > 7 { bits(29, 1)? as u8 } else { 0 }))
}

/// Кадр в том виде, в каком его хранит Matroska.
fn frame_data(codec: Codec, data: &[u8]) -> Vec<u8> {
    match codec {
        Codec::H264 | Codec::H265 => {
            let mut out = Vec::with_capacity(data.len() + 16);
            for nal in nals(data) {
                let kind = nal_type(codec, nal);
                // заголовки уже в CodecPrivate, разделители не нужны
                let skip =
                    if codec == Codec::H265 { (32..=35).contains(&kind) } else { (7..=9).contains(&kind) };
                if !skip {
                    out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    out.extend_from_slice(nal);
                }
            }
            out
        }
        Codec::Av1 => data.strip_prefix(&[0x12, 0]).unwrap_or(data).to_vec(), // разделитель кадров
        Codec::Vp9 => data.to_vec(),
    }
}

struct Cluster {
    start: i64,
    data: Vec<u8>,
    /// Начинается с ключевого кадра.
    key: bool,
}

pub struct Mkv<W: Write + Seek> {
    out: W,
    codec: Codec,
    /// Начало содержимого Segment: от него считаются все позиции.
    segment: u64,
    seek_head: u64,
    duration: u64,
    cluster: Option<Cluster>,
    /// (время, позиция) групп, с которых можно начать показ.
    cues: Vec<(i64, u64)>,
    end: i64,
}

impl<W: Write + Seek> Mkv<W> {
    /// `rotation` — на сколько градусов по часовой стрелке повернуть картинку при показе.
    pub fn create(mut out: W, video: &Video, rotation: i32) -> io::Result<Self> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "no codec header");
        let private = codec_private(video.codec, &video.header).ok_or_else(bad)?;
        let mut head = Vec::new();
        master(&mut head, 0x1A45_DFA3, |b| {
            for (name, value) in [(0x4286, 1), (0x42F7, 1), (0x42F2, 4), (0x42F3, 8)] {
                uint(b, name, value);
            }
            element(b, 0x4282, b"matroska");
            uint(b, 0x4287, 4);
            uint(b, 0x4285, 2);
        });
        id(&mut head, 0x1853_8067);
        head.extend_from_slice(&(u64::MAX >> 7).to_be_bytes()); // длина неизвестна до конца записи
        let segment = head.len() as u64;
        // Void такой же длины, что и будущий SeekHead вместе с заголовком
        head.push(0xEC);
        head.extend_from_slice(&((RESERVED - VOID_HEADER) as u64 | 1 << 56).to_be_bytes());
        head.resize(head.len() + RESERVED - VOID_HEADER, 0);
        master(&mut head, 0x1549_A966, |b| {
            uint(b, 0x2AD7B1, 1_000_000); // время в миллисекундах
            element(b, 0x4D80, b"WiFiCam");
            element(b, 0x5741, concat!("WiFiCam ", env!("CARGO_PKG_VERSION")).as_bytes());
            element(b, 0x4489, &0f64.to_be_bytes());
        });
        let duration = head.len() as u64 - 8;
        master(&mut head, 0x1654_AE6B, |b| {
            master(b, 0xAE, |t| {
                uint(t, 0xD7, VIDEO_TRACK as u64);
                uint(t, 0x73C5, VIDEO_TRACK as u64);
                uint(t, 0x83, 1);
                uint(t, 0x9C, 0);
                let name = match video.codec {
                    Codec::H264 => "V_MPEG4/ISO/AVC",
                    Codec::H265 => "V_MPEGH/ISO/HEVC",
                    Codec::Av1 => "V_AV1",
                    Codec::Vp9 => "V_VP9",
                };
                element(t, 0x86, name.as_bytes());
                if !private.is_empty() {
                    element(t, 0x63A2, &private);
                }
                master(t, 0xE0, |v| {
                    uint(v, 0xB0, video.size.0 as u64);
                    uint(v, 0xBA, video.size.1 as u64);
                    if rotation != 0 {
                        // угол — против часовой стрелки, от -180 до 180
                        let roll = if rotation > 180 { 360 - rotation } else { -rotation };
                        master(v, 0x7670, |p| {
                            uint(p, 0x7671, 0);
                            element(p, 0x7675, &(roll as f64).to_be_bytes());
                        });
                    }
                });
            });
            master(b, 0xAE, |t| {
                uint(t, 0xD7, AUDIO_TRACK as u64);
                uint(t, 0x73C5, AUDIO_TRACK as u64);
                uint(t, 0x83, 2);
                uint(t, 0x9C, 0);
                element(t, 0x86, b"A_AAC");
                element(t, 0x63A2, &AUDIO_ASC);
                master(t, 0xE1, |a| {
                    element(a, 0xB5, &(AUDIO_RATE as f64).to_be_bytes());
                    uint(a, 0x9F, 1);
                });
            });
        });
        out.write_all(&head)?;
        Ok(Self {
            out,
            codec: video.codec,
            segment,
            seek_head: segment,
            duration,
            cluster: None,
            cues: Vec::new(),
            end: 0,
        })
    }

    pub fn video(&mut self, ms: i64, key: bool, data: &[u8]) -> io::Result<()> {
        let old = self.cluster.as_ref().is_none_or(|c| ms - c.start > MAX_CLUSTER_MS);
        if key || old {
            self.flush()?;
            self.cluster = Some(Cluster { start: ms, data: Vec::new(), key });
        }
        let data = frame_data(self.codec, data);
        self.block(VIDEO_TRACK, ms, key, &data);
        Ok(())
    }

    /// Звук до первого кадра видео не нужен.
    pub fn audio(&mut self, ms: i64, data: &[u8]) {
        self.block(AUDIO_TRACK, ms, true, data);
    }

    fn block(&mut self, track: u8, ms: i64, key: bool, data: &[u8]) {
        let Some(c) = &mut self.cluster else { return };
        let Ok(offset) = i16::try_from(ms - c.start) else { return };
        if data.is_empty() {
            return;
        }
        id(&mut c.data, 0xA3);
        c.data.extend_from_slice(&((data.len() + 4) as u64 | 1 << 56).to_be_bytes());
        c.data.push(0x80 | track);
        c.data.extend_from_slice(&offset.to_be_bytes());
        c.data.push(if key { 0x80 } else { 0 });
        c.data.extend_from_slice(data);
        self.end = self.end.max(ms);
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(c) = self.cluster.take().filter(|c| !c.data.is_empty()) else { return Ok(()) };
        if c.key {
            self.cues.push((c.start, self.out.stream_position()? - self.segment));
        }
        let mut out = Vec::with_capacity(c.data.len() + 32);
        let time_len = 1 + 8 + 8;
        id(&mut out, 0x1F43_B675);
        out.extend_from_slice(&((c.data.len() + time_len) as u64 | 1 << 56).to_be_bytes());
        uint(&mut out, 0xE7, c.start.max(0) as u64);
        out.extend_from_slice(&c.data);
        self.out.write_all(&out)
    }

    /// Дописывает указатель и длительность.
    pub fn finish(mut self) -> io::Result<()> {
        self.flush()?;
        let cues_at = self.out.stream_position()? - self.segment;
        let mut tail = Vec::new();
        master(&mut tail, 0x1C53_BB6B, |b| {
            for &(ms, position) in &self.cues {
                master(b, 0xBB, |p| {
                    uint(p, 0xB3, ms.max(0) as u64);
                    master(p, 0xB7, |t| {
                        uint(t, 0xF7, VIDEO_TRACK as u64);
                        uint(t, 0xF1, position);
                    });
                });
            }
        });
        self.out.write_all(&tail)?;
        let end = self.out.stream_position()?;

        let mut seek = Vec::new();
        master(&mut seek, 0x4DBB, |b| {
            b.extend_from_slice(&[0x53, 0xAB, 0x84, 0x1C, 0x53, 0xBB, 0x6B]);
            b.extend_from_slice(&[0x53, 0xAC, 0x88]);
            b.extend_from_slice(&cues_at.to_be_bytes());
        });
        let mut head = Vec::new();
        element(&mut head, 0x114D_9B74, &seek);
        // остаток места под Void: 1 байт имени, 1 байт длины, содержимое
        let free = RESERVED - head.len();
        if free >= 2 {
            head.extend_from_slice(&[0xEC, 0x80 | (free - 2) as u8]);
            head.resize(head.len() + free - 2, 0);
        }
        self.out.seek(SeekFrom::Start(self.seek_head))?;
        self.out.write_all(&head)?;
        self.out.seek(SeekFrom::Start(self.duration))?;
        self.out.write_all(&(self.end as f64).to_be_bytes())?;
        self.out.seek(SeekFrom::Start(self.segment - 8))?;
        self.out.write_all(&((end - self.segment) | 1 << 56).to_be_bytes())?;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn annex_b() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 8];
        assert_eq!(nals(&data), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 9, 8]]);
        assert_eq!(frame_data(Codec::H264, &data), [0, 0, 0, 3, 0x65, 9, 8]);
        assert!(nals(&[1, 2, 3]).is_empty() && nals(&[]).is_empty());
        assert_eq!(unescape(&[0, 0, 3, 1, 3]), [0, 0, 1, 3]);
    }

    #[test]
    fn headers() {
        let h264 = codec_private(Codec::H264, &[0, 0, 1, 0x67, 66, 0, 31, 5, 0, 0, 1, 0x68, 7]).unwrap();
        assert_eq!(h264, [1, 66, 0, 31, 0xFF, 0xE1, 0, 5, 0x67, 66, 0, 31, 5, 1, 0, 2, 0x68, 7]);
        for codec in [Codec::H264, Codec::H265, Codec::Av1] {
            assert_eq!(codec_private(codec, &[]), None);
            assert_eq!(codec_private(codec, &[0, 0, 1, 0x67]), None);
        }
        assert_eq!(codec_private(Codec::Vp9, &[]), Some(vec![]));
    }

    /// Настоящие потоки всех кодеков читаются FFmpeg: нужный кодек, размер, поворот, длительность, перемотка.
    #[test]
    #[ignore = "нужны ffmpeg и ffprobe с кодировщиками"]
    fn live_ffmpeg_reads_every_codec() {
        let dir = std::env::temp_dir().join(format!("wificam-mkv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |program: &str, args: &[&str]| {
            let o = std::process::Command::new(program).args(args).output().unwrap();
            let err = String::from_utf8_lossy(&o.stderr).into_owned();
            assert!(o.status.success(), "{program} {args:?}: {err}");
            (o.stdout, err)
        };
        for (codec, name, encoder) in [
            (Codec::H264, "h264", &["-c:v", "libx264", "-bf", "0", "-f", "h264"][..]),
            (
                Codec::H265,
                "hevc",
                &["-c:v", "libx265", "-x265-params", "bframes=0:log-level=none", "-f", "hevc"],
            ),
            (Codec::Av1, "av1", &["-c:v", "libsvtav1", "-preset", "12", "-f", "ivf"]),
            (
                Codec::Vp9,
                "vp9",
                &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-f", "ivf"],
            ),
        ] {
            let source =
                ["-v", "error", "-f", "lavfi", "-i", "testsrc=s=320x240:r=10:d=3", "-pix_fmt", "yuv420p"];
            let args = [&source[..], &["-g", "10"], encoder, &["-"]].concat();
            let stream = run("ffmpeg", &args).0;
            let frames = split(codec, &stream);
            assert_eq!(frames.len(), 30, "{name}");
            let header = match codec {
                Codec::Vp9 => vec![],
                Codec::Av1 => sequence_header(&frames[0]),
                _ => frames[0].clone(),
            };
            let path = dir.join(format!("{name}.mkv"));
            let video = Video { codec, header, size: (320, 240) };
            let mut m = Mkv::create(std::fs::File::create(&path).unwrap(), &video, 90).unwrap();
            for (i, f) in frames.iter().enumerate() {
                m.video(i as i64 * 100, i % 10 == 0, f).unwrap();
            }
            m.finish().unwrap();
            let path = path.to_str().unwrap();
            let entries = "stream=codec_name,width,height:stream_side_data=rotation:format=duration";
            let info =
                run("ffprobe", &["-v", "error", "-show_entries", entries, "-of", "default=nw=1", path]).0;
            let info = String::from_utf8(info).unwrap();
            for want in
                [&format!("codec_name={name}")[..], "width=320", "height=240", "rotation=-90", "duration=2.9"]
            {
                assert!(info.contains(want), "{name}: {want}\n{info}");
            }
            let (_, errors) = run("ffmpeg", &["-v", "warning", "-i", path, "-map", "0:v", "-f", "null", "-"]);
            assert!(errors.is_empty(), "{name}: {errors}");
            let count = [
                "-v", "error", "-ss", "2", "-i", path, "-map", "0:v", "-f", "rawvideo", "-pix_fmt", "gray",
                "-",
            ];
            assert_eq!(run("ffmpeg", &count).0.len(), 10 * 320 * 240, "{name}: перемотка");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn sequence_header(frame: &[u8]) -> Vec<u8> {
        let f = frame.strip_prefix(&[0x12, 0]).unwrap_or(frame);
        f[..2 + f[1] as usize].to_vec()
    }

    /// Делит поток на кадры: ivf — по заголовкам, Annex-B — по первому срезу кадра.
    fn split(codec: Codec, s: &[u8]) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = Vec::new();
        if matches!(codec, Codec::Av1 | Codec::Vp9) {
            let mut at = 32;
            while at < s.len() {
                let len = u32::from_le_bytes(s[at..at + 4].try_into().unwrap()) as usize;
                out.push(s[at + 12..at + 12 + len].to_vec());
                at += 12 + len;
            }
            return out;
        }
        let mut frame = Vec::new();
        let mut has_slice = false;
        for n in nals(s) {
            let kind = nal_type(codec, n);
            let slice = if codec == Codec::H265 { kind < 32 } else { matches!(kind, 1 | 5) };
            let first = slice && n[if codec == Codec::H265 { 2 } else { 1 }] & 0x80 != 0;
            if has_slice && (first || !slice) {
                out.push(std::mem::take(&mut frame));
                has_slice = false;
            }
            has_slice |= slice;
            frame.extend_from_slice(&[0, 0, 0, 1]);
            frame.extend_from_slice(n);
        }
        out.push(frame);
        out
    }

    #[test]
    fn finished_file_is_consistent() {
        let video = Video {
            codec: Codec::H264,
            header: vec![0, 0, 1, 0x67, 66, 0, 31, 5, 0, 0, 1, 0x68, 7],
            size: (16, 16),
        };
        let mut file = Cursor::new(Vec::new());
        let mut m = Mkv::create(&mut file, &video, 0).unwrap();
        m.audio(0, &[1]); // раньше видео — отбрасывается
        m.video(0, true, &[0, 0, 1, 0x65, 1]).unwrap();
        m.audio(10, &[2]);
        m.video(1000, true, &[0, 0, 1, 0x65, 1]).unwrap();
        m.finish().unwrap();
        let data = file.into_inner();
        // длина Segment совпадает с остатком файла, SeekHead указывает на Cues
        let at = data.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).unwrap() + 4;
        let size = u64::from_be_bytes(data[at..at + 8].try_into().unwrap()) & !(1 << 56);
        assert_eq!(size as usize, data.len() - at - 8);
        let seek = data.windows(3).position(|w| w == [0x53, 0xAC, 0x88]).unwrap() + 3;
        let cues = at + 8 + u64::from_be_bytes(data[seek..seek + 8].try_into().unwrap()) as usize;
        assert_eq!(data[cues..cues + 4], [0x1C, 0x53, 0xBB, 0x6B]);
        assert!(data.windows(8).any(|w| w == 1000f64.to_be_bytes()));
    }
}
