//! Звук телефона: запись, сведение микрофона со звуком самого телефона и сжатие в AAC.
//!
//! Записывают объекты AudioRecord из Java: звук, который играет телефон, в NDK недоступен.

use crate::java::Record;
use crate::service;
use ndk::media::media_codec::*;
use ndk::media::media_format::MediaFormat;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wificam_core::lang::Lang;
use wificam_core::proto::*;

/// 20 мс.
const CHUNK: usize = AUDIO_RATE as usize / 50;
/// Запас звука телефона сверх этого отбрасывается, чтобы он не отставал от микрофона.
const SYSTEM_LIMIT: usize = CHUNK * 5;
const FLAG_CODEC_CONFIG: u32 = 2;
/// Как часто сообщать компьютеру о батарее; заодно повторяется неудавшаяся запись.
const TICK: Duration = Duration::from_secs(2);

/// Куда уходят звук и его состояние.
pub trait Events: Send + Sync + 'static {
    fn config(&self);
    fn frame(&self, aac: &[u8], pts_us: i64);
    /// Каждые две секунды и при каждом изменении.
    fn sound_state(&self, audio: Audio);
}

enum Message {
    Set(Option<AudioSource>),
    Paused(bool),
    /// Изменились разрешения.
    Access,
    Stop,
}

/// Управляет записью одного соединения. При уничтожении останавливает её.
pub struct Sound {
    tx: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

/// Сообщает работающему звуку, что разрешения изменились.
#[derive(Clone)]
pub struct AccessNotifier(Sender<Message>);

impl AccessNotifier {
    pub fn notify(&self) {
        let _ = self.0.send(Message::Access);
    }
}

impl Sound {
    pub fn start(lang: Lang, events: Arc<dyn Events>) -> Self {
        let (tx, rx) = mpsc::channel();
        service::set_sound(Some(AccessNotifier(tx.clone())));
        let thread = thread::Builder::new()
            .name("sound".into())
            .spawn(move || {
                let mut w = Worker { lang, events, wanted: None, paused: false, capture: None, note: None };
                w.update();
                loop {
                    match rx.recv_timeout(TICK) {
                        Ok(Message::Set(source)) => {
                            w.wanted = source;
                            service::want_projection(source == Some(AudioSource::MicSystem));
                        }
                        Ok(Message::Paused(paused)) => w.paused = paused,
                        Ok(Message::Access) | Err(RecvTimeoutError::Timeout) => {}
                        Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    }
                    w.update();
                }
            })
            .expect("spawn sound thread");
        Self { tx, thread: Some(thread) }
    }

    pub fn set(&self, source: Option<AudioSource>) {
        let _ = self.tx.send(Message::Set(source));
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.tx.send(Message::Paused(paused));
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        service::set_sound(None);
        let _ = self.tx.send(Message::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Worker {
    lang: Lang,
    events: Arc<dyn Events>,
    wanted: Option<AudioSource>,
    paused: bool,
    capture: Option<Capture>,
    note: Option<String>,
}

impl Worker {
    /// Приводит запись в соответствие с желаемым и сообщает о состоянии.
    fn update(&mut self) {
        let allowed = service::microphone_allowed();
        let wanted = self.wanted.filter(|_| allowed && !self.paused);
        let system = wanted == Some(AudioSource::MicSystem) && service::projection() == Projection::Granted;
        if self.capture.as_ref().is_some_and(|c| wanted.is_none() || c.system != system || c.finished()) {
            self.capture = None;
        }
        self.note = None;
        if wanted.is_some() && self.capture.is_none() {
            match Capture::start(system, self.events.clone()) {
                Ok(c) => self.capture = Some(c),
                Err(e) => {
                    log::warn!("sound: {e}");
                    let text = self.lang.pick(
                        "Микрофон телефона недоступен: возможно, он занят звонком.",
                        "The phone's microphone is unavailable, maybe it is used by a call.",
                    );
                    self.note = Some(text.into());
                }
            }
        }
        if self.note.is_none() && self.wanted.is_some() && !self.paused {
            self.note = self.access_note(allowed).map(Into::into);
        }
        self.events.sound_state(Audio {
            audio_active: Some(self.capture.is_some()),
            audio_source: Some(if system { AudioSource::MicSystem } else { AudioSource::Mic }),
            audio_supported: Some(allowed),
            audio_note: self.note.clone(),
        });
    }

    fn access_note(&self, allowed: bool) -> Option<&'static str> {
        let l = self.lang;
        if !allowed {
            return Some(l.pick(
                "Разрешите WiFiCam микрофон в настройках телефона и откройте WiFiCam на нём.",
                "Allow WiFiCam to use the microphone in the phone's settings, then open WiFiCam on it.",
            ));
        }
        if self.wanted != Some(AudioSource::MicSystem) {
            return None;
        }
        match service::projection() {
            Projection::Granted => None,
            Projection::Unsupported => Some(l.pick(
                "Звук телефона доступен с Android 10. Идёт только микрофон.",
                "Phone sound needs Android 10. Only the microphone is sent.",
            )),
            Projection::Asked => Some(l.pick(
                "Ответьте на вопрос на экране телефона. Пока идёт только микрофон.",
                "Answer the question on the phone's screen. Only the microphone is sent for now.",
            )),
            Projection::Off => Some(l.pick(
                "Откройте WiFiCam на телефоне, чтобы разрешить звук телефона. Пока идёт только микрофон.",
                "Open WiFiCam on the phone to allow phone sound. Only the microphone is sent for now.",
            )),
            Projection::Denied => Some(l.pick(
                "Телефон не разрешил передавать свой звук. Чтобы он спросил снова, выберите «Микрофон», а затем опять этот вариант.",
                "The phone did not allow sending its sound. To be asked again, pick “Microphone” and then this option.",
            )),
        }
    }
}

/// Доступ к звуку, который играет телефон.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Projection {
    Off,
    Asked,
    Granted,
    Denied,
    Unsupported,
}

struct Capture {
    system: bool,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct SendCodec(MediaCodec);
// SAFETY: AMediaCodec не привязан к потоку; после запуска им владеет только поток записи.
unsafe impl Send for SendCodec {}

impl Capture {
    fn start(system: bool, events: Arc<dyn Events>) -> Result<Self, String> {
        let microphone = service::record(false).ok_or("no microphone")?;
        // без звука телефона микрофон всё равно нужен
        let phone = system.then(|| service::record(true)).flatten();
        let codec = SendCodec(encoder()?);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("record".into())
            .spawn(move || {
                let codec = codec; // забираем обёртку целиком, а не поле
                events.config();
                if let Err(e) = record_loop(&codec.0, &microphone, phone.as_ref(), &flag, &*events) {
                    log::warn!("sound: {e}");
                }
                let _ = codec.0.stop();
            })
            .map_err(|e| e.to_string())?;
        log::info!("recording (phone sound: {system})");
        Ok(Self { system, stop, thread: Some(thread) })
    }

    fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn encoder() -> Result<MediaCodec, String> {
    let mut f = MediaFormat::new();
    f.set_str("mime", "audio/mp4a-latm");
    f.set_i32("sample-rate", AUDIO_RATE as i32);
    f.set_i32("channel-count", 1);
    f.set_i32("aac-profile", 2); // LC
    f.set_i32("bitrate", AUDIO_BITRATE as i32);
    f.set_i32("max-input-size", 16384);
    let codec = MediaCodec::from_encoder_type("audio/mp4a-latm").ok_or("no AAC encoder")?;
    codec
        .configure(&f, None, MediaCodecDirection::Encoder)
        .and_then(|()| codec.start())
        .map_err(|e| e.to_string())?;
    Ok(codec)
}

fn record_loop(
    codec: &MediaCodec,
    microphone: &Record,
    phone: Option<&Record>,
    stop: &AtomicBool,
    events: &dyn Events,
) -> Result<(), String> {
    let mut pcm = [0i16; CHUNK];
    let mut stereo = [0i16; CHUNK * 2];
    let mut queue = VecDeque::new();
    let mut sent = 0i64;
    while !stop.load(Ordering::Relaxed) {
        let n = microphone.read(&mut pcm, true).ok_or("the microphone stopped")?;
        if let Some(phone) = phone {
            while let Some(n @ 1..) = phone.read(&mut stereo, false) {
                queue.extend(stereo[..n].chunks_exact(2).map(|s| ((s[0] as i32 + s[1] as i32) / 2) as i16));
            }
            mix(&mut pcm[..n], &mut queue);
        }
        let input = codec.dequeue_input_buffer(Duration::from_millis(15)).map_err(|e| e.to_string())?;
        if let DequeuedInputBufferResult::Buffer(mut buffer) = input {
            let bytes = buffer.buffer_mut();
            let n = n.min(bytes.len() / 2);
            for (b, s) in bytes.chunks_exact_mut(2).zip(&pcm[..n]) {
                let [lo, hi] = s.to_le_bytes();
                b[0].write(lo);
                b[1].write(hi);
            }
            let pts = (sent * 1_000_000 / AUDIO_RATE as i64) as u64;
            codec.queue_input_buffer(buffer, 0, n * 2, pts, 0).map_err(|e| e.to_string())?;
            sent += n as i64;
        }
        drain(codec, events)?;
    }
    Ok(())
}

/// Добавляет к микрофону звук телефона.
fn mix(pcm: &mut [i16], queue: &mut VecDeque<i16>) {
    if queue.len() > SYSTEM_LIMIT {
        let extra = queue.len() - CHUNK * 2;
        queue.drain(..extra);
    }
    let n = pcm.len().min(queue.len());
    for (p, s) in pcm.iter_mut().zip(queue.drain(..n)) {
        *p = p.saturating_add(s);
    }
}

fn drain(codec: &MediaCodec, events: &dyn Events) -> Result<(), String> {
    loop {
        match codec.dequeue_output_buffer(Duration::ZERO).map_err(|e| e.to_string())? {
            DequeuedOutputBufferInfoResult::Buffer(buffer) => {
                let info = *buffer.info();
                let start = info.offset().max(0) as usize;
                let data =
                    buffer.buffer().get(start..start + info.size().max(0) as usize).unwrap_or_default();
                // заголовок уже отправлен: формат звука всегда один
                if info.flags() & FLAG_CODEC_CONFIG == 0 && !data.is_empty() {
                    events.frame(data, info.presentation_time_us());
                }
                codec.release_output_buffer(buffer, false).map_err(|e| e.to_string())?;
            }
            DequeuedOutputBufferInfoResult::TryAgainLater => return Ok(()),
            _ => {}
        }
    }
}
