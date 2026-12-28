//! Состояние подключения и управления камерой, без привязки к интерфейсу.

use crate::client::{Client, Event, EventSink, Pairing};
use crate::decoder;
use crate::discovery::{parse_address, Discovery, Phone};
use crate::looks::{self, Manual};
use crate::pipeline::Pipeline;
use crate::recorder;
use crate::saver::Saver;
use crate::settings::{self, Resolution, SaverAction, Settings};
use crate::stats::{Adaptive, Stats};
use crate::usb::{self, Usb};
use std::cmp::Ordering;
use std::ops::{Deref, DerefMut};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wificam_core::geometry::displayed_to_raw;
use wificam_core::lang::Lang;
use wificam_core::pairing::{self, Keys};
use wificam_core::proto::{
    Audio, CameraSide, Choice, Codec, Control, Effect, Flicker, Hello, Power, Processing, Status, Tuning,
    WhiteBalance, APP_LEVEL, STATE_DISCONNECTED,
};
use wificam_core::secure::MIN_PASSWORD;

const RETRY_DELAY: Duration = Duration::from_millis(1200);
const ZOOM_SEND_DELAY: Duration = Duration::from_millis(300);
const SAVE_DELAY: Duration = Duration::from_millis(500);
const EXPOSURE_SEND_DELAY: Duration = Duration::from_millis(150);
/// Сведения о батарее приходят каждые две секунды; старше этого — устарели.
const POWER_FRESH: Duration = Duration::from_secs(20);
/// Насколько зум может отличаться от пресета, чтобы пресет считался активным.
const ZOOM_PRESET_TOLERANCE: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Idle,
    Connecting,
    Connected,
}

/// Значение с ползунка: отправляется на телефон, когда пользователь перестал его двигать.
#[derive(Debug, Default)]
struct Debounce(Option<Instant>);

impl Debounce {
    fn touch(&mut self, delay: Duration) {
        self.0 = Some(Instant::now() + delay);
    }
    fn pending(&self) -> bool {
        self.0.is_some()
    }
    fn take_due(&mut self) -> bool {
        let due = self.0.is_some_and(|t| Instant::now() >= t);
        if due {
            self.0 = None;
        }
        due
    }
}

#[derive(Debug)]
pub struct Zoom {
    pub value: f64,
    pub min: f64,
    pub max: f64,
    /// Телефон сообщает зум (старые версии — нет).
    pub known: bool,
    send: Debounce,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { value: 1.0, min: 0.5, max: 8.0, known: false, send: Debounce::default() }
    }
}

impl Zoom {
    pub fn has_preset(&self, preset: f64) -> bool {
        self.known && preset >= self.min - 0.001 && preset <= self.max + 0.001
    }
    pub fn is_preset(&self, preset: f64) -> bool {
        self.has_preset(preset) && (self.value - preset).abs() <= ZOOM_PRESET_TOLERANCE
    }

    fn apply(&mut self, st: &Status) {
        self.known |= st.zoom.is_some() || st.zoom_min.is_some() || st.zoom_max.is_some();
        let (min, max) = (st.zoom_min.unwrap_or(0.5), st.zoom_max.unwrap_or(8.0));
        if min > 0.0 && max.is_finite() && min <= max {
            (self.min, self.max) = (min, max);
        }
        // пока пользователь двигает ползунок, входящий STATUS его не перебивает
        if let Some(z) = st.zoom.filter(|z| z.is_finite() && !self.send.pending()) {
            self.value = z;
        }
        self.value = self.value.clamp(self.min, self.max);
    }
}

#[derive(Debug, Default)]
pub struct Exposure {
    pub supported: bool,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    send: Debounce,
}

impl Exposure {
    fn apply(&mut self, st: &Status) {
        let (min, max) = (st.exposure_min.unwrap_or(0.0), st.exposure_max.unwrap_or(0.0));
        if !(min.is_finite() && max.is_finite() && max > min) {
            *self = Self::default();
            return;
        }
        self.supported = true;
        (self.min, self.max) = (min, max);
        self.step = st.exposure_step.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.1).min(max - min);
        if !self.send.pending() {
            self.value = st.exposure.unwrap_or(0.0);
        }
        self.value = self.value.clamp(min, max);
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Torch {
    pub available: bool,
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CodecSupport {
    Yes,
    NotOnPc,
    NotOnPhone,
}

/// Настройки съёмки, которые есть не у всякой камеры: `None` — нет.
#[derive(Debug, Default, PartialEq)]
pub struct Look {
    pub white_balance: WhiteBalance,
    pub white_balances: Vec<WhiteBalance>,
    pub exposure_lock: Option<bool>,
    pub focus_lock: Option<bool>,
    pub stabilization: Option<bool>,
    pub tuning: Tuning,
}

/// Параметры потока, запрошенные у телефона.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Request {
    size: (u32, u32),
    pub fps: u32,
    pub bitrate: u32,
    codec: Codec,
    /// Качество снижено ради батареи.
    reduced: bool,
}

const REDUCED_SIZE: (u32, u32) = (1280, 720);
const REDUCED_BITRATE: u32 = 2_500_000;

/// Соединение с одним телефоном и всё, что о нём известно.
pub struct Unit {
    pub pipeline: Arc<Pipeline>,
    pub target: Option<(String, String)>,
    pub want_connected: bool,
    pub link: Link,
    pub streaming: bool,
    pub camera: CameraSide,
    /// Камера, о которой последним сообщил телефон.
    pub active_camera: CameraSide,
    pub last_error: Option<String>,
    /// Кодек, которым сейчас кодирует телефон.
    pub active_codec: Codec,
    /// Что умеет телефон; `None` — пока неизвестно.
    phone_codecs: Option<Vec<Codec>>,
    /// Размеры и частоты текущей камеры; `None` — неизвестны.
    phone_sizes: Option<Vec<(u32, u32, u32)>>,
    /// Телефон меняет битрейт без переподключения.
    live_bitrate: bool,
    pub request: Request,
    pub stats: Stats,
    adaptive: Adaptive,
    saver: Saver,
    /// Что сейчас делается ради батареи.
    pub saving: Option<SaverAction>,
    /// Телефон остановил съёмку по нашей просьбе.
    paused: bool,
    power: Option<(Instant, Power)>,
    pub audio: Audio,
    last_status: Status,
    pub zoom: Zoom,
    pub exposure: Exposure,
    pub torch: Torch,
    pub look: Look,
    manual_exposure_send: Debounce,
    manual_focus_send: Debounce,
    /// Сохранённые настройки съёмки уже переданы этой камере.
    restored: bool,
    /// `APP_LEVEL` телефона; `None` — ещё неизвестен.
    phone_level: Option<u32>,
    /// Ход сопряжения; `None` — телефон ничего не просит.
    pub pairing: Option<Pairing>,
    hello_camera: CameraSide,
    client: Option<Client>,
    last_attempt: Option<Instant>,
}

impl Unit {
    fn new(target: Option<(String, String)>, settings: &Settings) -> Self {
        let camera = settings.default_camera;
        let pipeline = Arc::new(Pipeline::default());
        pipeline.set_mirror(settings.mirror_for(camera));
        pipeline.set_overlay(&settings.overlay);
        pipeline.set_signalgram(&settings.signalgram);
        pipeline.set_shutter_screen(&settings.shutter);
        pipeline.set_blur(settings.blur);
        Self {
            pipeline,
            want_connected: target.is_some(),
            target,
            link: Link::Idle,
            streaming: false,
            camera,
            active_camera: camera,
            last_error: None,
            active_codec: Codec::H264,
            phone_codecs: None,
            phone_sizes: None,
            live_bitrate: false,
            request: Request { size: (0, 0), fps: 0, bitrate: 0, codec: Codec::H264, reduced: false },
            stats: Stats::default(),
            adaptive: Adaptive::new(Instant::now()),
            saver: Saver::default(),
            saving: None,
            paused: false,
            power: None,
            audio: Audio::default(),
            last_status: Status::default(),
            zoom: Zoom::default(),
            exposure: Exposure::default(),
            torch: Torch::default(),
            look: Look::default(),
            manual_exposure_send: Debounce::default(),
            manual_focus_send: Debounce::default(),
            restored: false,
            phone_level: None,
            pairing: None,
            hello_camera: camera,
            client: None,
            last_attempt: None,
        }
    }

    fn has_session(&self, session: u64) -> bool {
        self.client.as_ref().is_some_and(|c| c.session == session)
    }
}

/// Какую программу пора обновить.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outdated {
    Phone,
    Pc,
}

/// Общие настройки и телефоны. Поля и методы относятся к телефону в эфире (`Deref`), ко второму
/// обращаются через [`Session::with_other`].
pub struct Session {
    pub lang: Lang,
    pub settings: Settings,
    pub phones: Vec<Phone>,
    unit: Unit,
    /// Второй телефон: тоже подключён, но его никто не видит.
    other: Option<Unit>,
    /// Сейчас `unit` — второй телефон (внутри `with_other`).
    standby: bool,
    bitrate_send: Debounce,
    /// Ползунки и поля ввода меняются часто, а файл достаточно записать один раз.
    save_later: Debounce,
    keys: Arc<Keys>,
    /// `false` в тестах, чтобы не трогать настройки пользователя.
    pub persist: bool,
    discovery: Discovery,
    usb: Usb,
    events: EventSink,
    rx: Receiver<(u64, Event)>,
}

impl Deref for Session {
    type Target = Unit;
    fn deref(&self) -> &Unit {
        &self.unit
    }
}

impl DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Unit {
        &mut self.unit
    }
}

impl Session {
    pub fn new(
        settings: Settings,
        lang: Lang,
        manual: Option<Phone>,
        events: EventSink,
        rx: Receiver<(u64, Event)>,
    ) -> Self {
        let target = match &manual {
            Some(p) => Some((p.id.clone(), p.name.clone())),
            None => settings
                .last_phone_id
                .clone()
                .filter(|id| !id.trim().is_empty())
                .map(|id| (id, settings.last_phone_name.clone().unwrap_or_default())),
        };
        // тесты не трогают ключи пользователя, кроме live-тестов с настоящим телефоном
        let in_memory = cfg!(test) && std::env::var_os("WIFICAM_PHONE").is_none();
        let keys = Keys::load(if in_memory { None } else { settings::pairing_file() });
        let mut settings = settings;
        let password = std::mem::take(&mut settings.stream_password);
        if password.chars().count() >= MIN_PASSWORD {
            keys.set_password("", Some(&password));
        }
        let usb = Usb::start();
        usb.set_enabled(settings.usb);
        let second = settings.second_phone_id.clone().filter(|id| target.as_ref().is_none_or(|t| t.0 != *id));
        let name = settings.second_phone_name.clone().unwrap_or_default();
        let mut s =
            Self {
                lang,
                phones: Vec::new(),
                unit: Unit::new(target, &settings),
                other: second.map(|id| Unit::new(Some((id, name)), &settings)),
                standby: false,
                bitrate_send: Debounce::default(),
                save_later: Debounce::default(),
                keys: Arc::new(keys),
                usb,
                persist: true,
                discovery: Discovery::start(manual.or_else(|| {
                    settings.manual_address.as_deref().and_then(parse_address).map(Phone::manual)
                })),
                events,
                rx,
                settings,
            };
        s.apply_mute();
        s.with_other(Self::apply_mute);
        s
    }

    /// Выполняет `f` так, будто второй телефон — главный. `None` — второго нет.
    pub fn with_other<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        let other = self.other.take()?;
        let main = std::mem::replace(&mut self.unit, other);
        self.standby = true;
        let result = f(self);
        self.standby = false;
        self.other = Some(std::mem::replace(&mut self.unit, main));
        Some(result)
    }

    pub fn other(&self) -> Option<&Unit> {
        self.other.as_ref()
    }

    /// Подключает второй телефон, не трогая первый.
    pub fn add_second(&mut self, phone: &Phone) {
        if self.target.as_ref().is_some_and(|(id, _)| *id == phone.id) {
            return;
        }
        self.other = Some(Unit::new(Some((phone.id.clone(), phone.name.clone())), &self.settings));
        self.with_other(Self::apply_mute);
        self.remember_phones();
    }

    pub fn remove_second(&mut self) {
        self.other = None;
        self.remember_phones();
    }

    /// Второй телефон готов, или терять всё равно нечего.
    pub fn can_switch(&self) -> bool {
        self.other.as_ref().is_some_and(|o| o.streaming || !self.streaming)
    }

    /// Меняет телефоны местами: в виртуальную камеру идёт картинка второго.
    pub fn switch_phone(&mut self) {
        if !self.can_switch() {
            return;
        }
        let Some(mut other) = self.other.take() else { return };
        // закрытая шторка остаётся закрытой, что бы ни показывал второй телефон
        other.pipeline.copy_shutter(&self.pipeline);
        let recording = self.pipeline.recorder.recording();
        if recording {
            self.pipeline.recorder.stop();
        }
        self.pipeline.swap_output(&other.pipeline);
        std::mem::swap(&mut self.unit, &mut other);
        self.other = Some(other);
        if let Some(dir) = recorder::videos_dir().filter(|_| recording) {
            self.pipeline.recorder.start(dir);
        }
        self.apply_mute();
        self.send_audio();
        self.with_other(|s| {
            s.apply_mute();
            s.send_audio();
        });
        self.remember_phones();
    }

    fn remember_phones(&mut self) {
        // адрес из --connect действует только на этот запуск
        let main = self.target.clone().filter(|(id, _)| !Phone::is_manual_id(id));
        if let Some((id, name)) = main {
            (self.settings.last_phone_id, self.settings.last_phone_name) = (Some(id), Some(name));
        }
        let second = self.other.as_ref().and_then(|o| o.target.clone());
        (self.settings.second_phone_id, self.settings.second_phone_name) = second.unzip();
        self.save();
    }

    /// Звук второго телефона никуда не идёт, поэтому и микрофон на нём выключен.
    fn audible(&self) -> bool {
        self.settings.audio_enabled && !self.settings.mic_muted && !self.standby
    }

    fn apply_mute(&mut self) {
        self.pipeline.audio.set_muted(!self.audible());
    }

    /// Обрабатывает события сети и отложенные действия. Вызывается на каждом кадре интерфейса.
    pub fn tick(&mut self) {
        while let Ok((session, event)) = self.rx.try_recv() {
            if self.unit.has_session(session) {
                self.on_event(event);
            } else if self.other.as_ref().is_some_and(|o| o.has_session(session)) {
                self.with_other(|s| s.on_event(event));
            }
        }

        self.phones = self.discovery.phones();
        self.phones.extend(self.usb.phones());
        if !self.want_connected && self.target.is_none() {
            let second = self.other.as_ref().and_then(|o| o.target.as_ref()).map(|(id, _)| id);
            let free = self.phones.iter().find(|p| Some(&p.id) != second);
            self.unit.target = free.map(|p| (p.id.clone(), p.name.clone()));
        }
        self.tick_unit();
        self.with_other(Self::tick_unit);
        if self.bitrate_send.take_due() {
            self.save();
            self.send_bitrate();
            self.with_other(Self::send_bitrate);
        }
        if self.save_later.take_due() {
            self.save();
        }
    }

    fn send_bitrate(&mut self) {
        if self.request.reduced {
            // действует свой битрейт; выбранный понадобится после восстановления
        } else if self.live_bitrate {
            self.request.bitrate = self.settings.bitrate();
            self.adaptive = Adaptive::new(Instant::now());
            self.send(Control::SetBitrate { bitrate: self.request.bitrate });
        } else {
            self.reconnect();
        }
    }

    fn tick_unit(&mut self) {
        let can_retry = !matches!(self.pairing, Some(Pairing::Password { .. }))
            && self.last_attempt.is_none_or(|t| t.elapsed() >= RETRY_DELAY);
        if self.want_connected && self.link == Link::Idle && can_retry {
            if let Some(phone) = self.target_phone().cloned() {
                self.connect(&phone);
            }
        }

        if self.zoom.send.take_due() && self.can_zoom() {
            self.send(Control::SetZoom { zoom: self.zoom.value });
        }
        if self.exposure.send.take_due() && self.can_expose() {
            self.send(Control::SetExposure { ev: self.exposure.value });
        }
        if self.manual_exposure_send.take_due() {
            if let Some(e) = self.look.tuning.manual_exposure.filter(|e| e.enabled) {
                let (iso, shutter) = (Some(e.iso), Some(e.shutter));
                self.send(Control::SetManualExposure { enabled: true, iso, shutter });
            }
        }
        if self.manual_focus_send.take_due() {
            if let Some(f) = self.look.tuning.manual_focus.filter(|f| f.enabled) {
                self.send(Control::SetManualFocus { enabled: true, distance: Some(f.distance) });
            }
        }
        let now = Instant::now();
        let counters = self.pipeline.counters();
        if self.streaming && self.stats.sample(now, counters) {
            self.adapt(now);
        }
    }

    fn adapt(&mut self, now: Instant) {
        if !(self.settings.adaptive_bitrate && self.live_bitrate) {
            return;
        }
        let (expected, configured) = (self.expected_fps(), self.request.bitrate);
        let unit = &mut self.unit;
        if let Some(bitrate) = unit.adaptive.step(now, &unit.stats, expected, configured) {
            self.send(Control::SetBitrate { bitrate });
        }
    }

    pub fn expected_fps(&self) -> f64 {
        let (w, h) = self.request.size;
        let sizes = self.phone_sizes.iter().flatten();
        let max = sizes.filter(|s| (s.0, s.1) == (w, h)).map(|s| s.2).next().unwrap_or(60);
        self.request.fps.min(max) as f64
    }

    /// Битрейт, который сейчас должен держать телефон.
    pub fn target_bitrate(&self) -> u32 {
        self.adaptive.bitrate(self.request.bitrate)
    }

    fn wanted(&self) -> Request {
        let s = &self.settings;
        let (size, bitrate) = (s.resolution.size(), s.bitrate());
        if self.saving == Some(SaverAction::Reduce) {
            return Request {
                size: if size.0 < REDUCED_SIZE.0 { size } else { REDUCED_SIZE },
                fps: s.fps.min(30),
                bitrate: bitrate.min(REDUCED_BITRATE),
                codec: Codec::H264,
                reduced: true,
            };
        }
        Request { size, fps: s.fps, bitrate, codec: self.wanted_codec(), reduced: false }
    }

    /// Ползунок ещё не отправлен — `tick` нужно вызвать скоро.
    pub fn has_pending(&self) -> bool {
        self.zoom.send.pending()
            || self.exposure.send.pending()
            || self.bitrate_send.pending()
            || self.manual_exposure_send.pending()
            || self.manual_focus_send.pending()
    }

    pub fn target_phone(&self) -> Option<&Phone> {
        let (id, _) = self.target.as_ref()?;
        self.phones.iter().find(|p| p.id == *id)
    }

    pub fn connect(&mut self, phone: &Phone) {
        self.disconnect();
        self.last_attempt = Some(Instant::now());
        self.target = Some((phone.id.clone(), phone.name.clone()));
        self.link = Link::Connecting;
        self.phone_level = None;
        self.active_camera = self.camera;
        self.hello_camera = self.camera;
        self.request = self.wanted();
        let (width, height) = self.request.size;
        let hello = Hello {
            width,
            height,
            fps: self.request.fps,
            bitrate: self.request.bitrate,
            camera: self.camera,
            codec: self.request.codec,
            phone_disconnect: true,
            pairing: pairing::VERSION,
            pc_id: self.keys.own_id(),
            pc_name: computer_name(),
            ..Hello::default()
        };
        crate::log!("connecting to {} ({}) {width}x{height} {:?}", phone.name, phone.addr, self.camera);
        let password = self.keys.password(&phone.id);
        let session = self.pipeline.reset();
        self.client = Some(Client::connect(
            session,
            phone,
            hello,
            password,
            self.keys.clone(),
            self.pipeline.clone(),
            self.events.clone(),
            self.lang,
        ));
    }

    /// Закрывает соединение и сбрасывает всё, что о нём известно.
    fn disconnect(&mut self) {
        self.client = None;
        self.link = Link::Idle;
        self.streaming = false;
        self.last_error = None;
        self.phone_codecs = None;
        self.phone_sizes = None;
        self.live_bitrate = false;
        self.paused = false;
        self.power = None;
        self.audio = Audio::default();
        self.stats = Stats::default();
        self.last_status = Status::default();
        self.pairing = None;
        self.reset_controls();
        self.pipeline.reset();
    }

    /// Отключение по желанию пользователя: в следующий раз всё начинается заново.
    fn stop(&mut self) {
        self.want_connected = false;
        self.saver = Saver::default();
        self.saving = None;
        self.disconnect();
    }

    fn reset_controls(&mut self) {
        self.zoom = Zoom::default();
        self.exposure = Exposure::default();
        self.torch = Torch::default();
        self.look = Look::default();
        self.restored = false;
        self.manual_exposure_send = Debounce::default();
        self.manual_focus_send = Debounce::default();
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                crate::log!("connected");
                self.link = Link::Connected;
                if !self.standby {
                    self.remember_phones();
                }
                if self.hello_camera != self.camera {
                    self.send(Control::SetCamera { camera: self.camera });
                }
                self.send_audio();
            }
            Event::Status(st) => self.on_status(*st),
            Event::Pairing(p) => {
                crate::log!("pairing: {p:?}");
                self.pairing = Some(p).filter(|p| *p != Pairing::Done);
                if p == Pairing::Refused {
                    // повторять попытки самим нельзя: телефон каждый раз спрашивал бы пользователя
                    self.stop();
                    let text = self.lang.pick(
                        "Телефон не разрешил подключение. Если код вводили неверно, подождите полминуты.",
                        "The phone did not allow the connection. After wrong codes, wait half a minute.",
                    );
                    self.last_error = Some(text.into());
                }
            }
            Event::Password { wrong } => {
                crate::log!("the phone wants a password (wrong: {wrong})");
                self.disconnect();
                let phone = self.target.as_ref().map_or("", |(id, _)| id).to_owned();
                self.keys.set_password(&phone, None);
                match self.keys.password("").filter(|_| !wrong) {
                    // пароль, заданный ещё в версии 1.6–1.7 для ПК
                    Some(p) => {
                        self.keys.set_password(&phone, Some(&p));
                        self.last_attempt = None;
                    }
                    None => self.pairing = Some(Pairing::Password { wrong }),
                }
            }
            Event::Outdated => {
                crate::log!("the phone app does not encrypt");
                self.stop();
                self.phone_level = Some(0);
                let text = self.lang.pick(
                    "Приложение на телефоне устарело: оно не умеет шифровать видео.",
                    "The phone app is outdated: it cannot encrypt the video.",
                );
                self.last_error = Some(text.into());
            }
            Event::NoPassword => {
                // не подключаемся без шифрования сами: решает пользователь
                let phone = self.target.as_ref().map_or("", |(id, _)| id).to_owned();
                self.keys.set_password(&phone, None);
                self.stop();
                let text = self.lang.pick(
                    "На телефоне больше нет пароля, без него видео не шифруется.",
                    "The phone no longer has a password, so the video would not be encrypted.",
                );
                self.last_error = Some(text.into());
            }
            Event::Error(e) => {
                crate::log!("error: {e}");
                self.last_error = Some(e);
            }
            Event::Closed(reason) => {
                crate::log!("closed: {reason}");
                self.disconnect();
                self.last_error = Some(reason);
                self.last_attempt = Some(Instant::now());
            }
        }
    }

    fn on_status(&mut self, st: Status) {
        // заряд и температура приходят постоянно, в журнале они не нужны
        let brief = Status { power: Power::default(), ..st.clone() };
        if brief != self.last_status {
            crate::log!("status: {brief:?}");
            self.last_status = brief;
        }
        if st.state == STATE_DISCONNECTED {
            // на телефоне нажали «Отключить»: само не переподключается, только по кнопке
            self.stop();
            self.last_error =
                Some(self.lang.pick("Отключено с телефона.", "Disconnected from the phone.").into());
            return;
        }
        self.phone_level = Some(st.app_level.unwrap_or(0));
        if let Some(cam) = st.camera {
            if cam != self.active_camera {
                self.reset_controls();
            }
            self.active_camera = cam;
        }
        // версия 1.4 не перечисляет кодеки и размеры, но узнаётся по полю paused
        let v1_4 = st.paused.is_some();
        self.active_codec = st.codec.unwrap_or_else(|| self.pipeline.codec());
        self.phone_codecs = Some(st.codecs.clone().unwrap_or_else(|| match v1_4 {
            true => vec![Codec::H264, Codec::H265],
            false => vec![Codec::H264],
        }));
        let was_streaming = std::mem::replace(&mut self.streaming, st.state == "streaming");
        if self.streaming && !was_streaming {
            self.stats = Stats::default();
            self.adaptive = Adaptive::new(Instant::now());
        }
        self.live_bitrate = st.bitrate.is_some() || v1_4;
        if self.streaming {
            // версии без этого поля умеют только 720p и 1080p, а 60 к/с — только 1.2–1.4 в 720p
            let old = || vec![(1280, 720, if v1_4 { 60 } else { 30 }), (1920, 1080, 30)];
            self.phone_sizes = Some(st.sizes.clone().unwrap_or_else(old));
        }
        self.last_error = if self.streaming { None } else { st.error.clone().or(self.last_error.take()) };
        self.pipeline.set_phone_rotation(if st.rotation == 180 { 180 } else { 0 });
        self.torch.available = st.torch_available.unwrap_or(false);
        self.torch.on = self.torch.available && st.torch.unwrap_or(false);
        self.exposure.apply(&st);
        self.zoom.apply(&st);
        self.pairing = None;
        let mut tuning = st.tuning.clone();
        tuning.manual_exposure = tuning.manual_exposure.filter(|e| e.is_valid());
        tuning.manual_focus = tuning.manual_focus.filter(|f| f.is_valid());
        // как и у зума: ползунок, который сейчас двигают, STATUS не перебивает
        if self.manual_exposure_send.pending() && tuning.manual_exposure.is_some() {
            tuning.manual_exposure = self.look.tuning.manual_exposure;
        }
        if self.manual_focus_send.pending() && tuning.manual_focus.is_some() {
            tuning.manual_focus = self.look.tuning.manual_focus;
        }
        self.look = Look {
            white_balance: st.white_balance.unwrap_or_default(),
            white_balances: st.white_balances.clone().unwrap_or_default(),
            exposure_lock: st.exposure_lock,
            focus_lock: st.focus_lock,
            stabilization: st.stabilization,
            tuning,
        };
        self.sync_look();
        self.unit.audio = st.audio;
        if st.power != Power::default() {
            self.power = Some((Instant::now(), st.power));
            self.save_battery();
        }
    }

    /// Последние данные о батарее, если они не устарели.
    pub fn power(&self) -> Option<&Power> {
        self.power.as_ref().filter(|(at, _)| at.elapsed() < POWER_FRESH).map(|(_, p)| p)
    }

    pub fn saver(&self) -> &Saver {
        &self.saver
    }

    /// Снижает качество, ставит съёмку на паузу или возвращает всё обратно.
    fn save_battery(&mut self) {
        let Some((_, power)) = &self.unit.power else { return };
        let action = self.unit.saver.update(&self.settings, power);
        if action != self.saving {
            crate::log!("battery saver: {:?} -> {action:?} ({:?})", self.saving, self.saver);
            self.saving = action;
        }
        let pause = action == Some(SaverAction::Pause);
        // на паузе качество неважно; переподключение включило бы камеру
        if !pause && self.request.reduced != (action == Some(SaverAction::Reduce)) {
            self.reconnect();
        } else if pause != self.paused {
            self.paused = pause;
            self.send(Control::SetPaused { paused: pause });
            if pause {
                self.streaming = false;
                self.pipeline.frames().clear();
            }
        }
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    fn send_audio(&self) {
        let source = self.settings.audio_source;
        self.send(Control::SetAudio { enabled: self.audible(), source });
    }

    /// Меняет настройки и применяет те, что действуют сразу.
    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let old = self.settings.clone();
        change(&mut self.settings);
        if self.settings == old {
            return;
        }
        self.save_later.touch(SAVE_DELAY);
        if self.settings.language != old.language {
            self.lang = self.settings.language.lang();
        }
        self.apply_settings(&old);
        self.with_other(|s| s.apply_settings(&old));
    }

    fn apply_settings(&mut self, old: &Settings) {
        let s = &self.settings;
        if s.blur != old.blur {
            self.pipeline.set_blur(s.blur);
        }
        if s.overlay != old.overlay {
            self.pipeline.set_overlay(&s.overlay);
        }
        if s.signalgram != old.signalgram {
            self.pipeline.set_signalgram(&s.signalgram);
        }
        if s.shutter != old.shutter {
            self.pipeline.set_shutter_screen(&s.shutter);
        }
        if s.mirror_for(self.camera) != old.mirror_for(self.camera) {
            self.pipeline.set_mirror(s.mirror_for(self.camera));
        }
        let audio = |s: &Settings| (s.audio_enabled && !s.mic_muted, s.audio_source);
        if audio(s) != audio(old) {
            self.apply_mute();
            self.send_audio();
        }
        if old.adaptive_bitrate
            && !self.settings.adaptive_bitrate
            && self.target_bitrate() != self.request.bitrate
        {
            self.send(Control::SetBitrate { bitrate: self.request.bitrate });
            self.adaptive = Adaptive::new(Instant::now());
        }
        self.save_battery();
    }

    fn send(&self, cmd: Control) {
        if let Some(c) = self.client.as_ref().filter(|_| self.link == Link::Connected) {
            crate::log!("send {cmd:?}");
            c.send(&cmd);
        }
    }

    /// Записывает отложенные настройки перед выходом.
    pub fn flush(&mut self) {
        if self.save_later.0.take().is_some() {
            self.save();
        }
    }

    fn save(&self) {
        if self.persist {
            self.settings.save();
        }
    }

    // ------------------------------------------------------------ действия

    /// Код с экрана телефона.
    pub fn enter_code(&mut self, code: &str) {
        if self.client.as_ref().is_some_and(|c| c.enter_code(code)) {
            self.pairing = Some(Pairing::Checking);
        }
    }

    /// Пароль, заданный на телефоне с версией 1.6–1.7.
    pub fn enter_password(&mut self, password: &str) {
        if let Some((id, _)) = &self.target {
            self.keys.set_password(id, Some(password.trim()));
            self.pairing = None;
            self.last_attempt = None;
        }
    }

    pub fn encrypted(&self) -> bool {
        self.link == Link::Connected && self.client.as_ref().is_some_and(|c| c.encrypted())
    }

    pub fn set_usb(&mut self, on: bool) {
        self.usb.set_enabled(on);
        self.update_settings(|s| s.usb = on);
    }

    pub fn usb_state(&self) -> usb::State {
        self.usb.state()
    }

    pub fn toggle_recording(&mut self) {
        let r = &self.pipeline.recorder;
        if r.recording() {
            r.stop();
        } else if let Some(dir) = recorder::videos_dir() {
            r.start(dir);
        }
    }

    fn can_adjust(&self) -> bool {
        self.link == Link::Connected && self.streaming
    }

    pub fn has_white_balance(&self, mode: WhiteBalance) -> bool {
        self.can_adjust() && self.look.white_balances.contains(&mode)
    }

    // Новое значение видно сразу, окончательное придёт в STATUS.

    pub fn set_white_balance(&mut self, mode: WhiteBalance) {
        if self.has_white_balance(mode) {
            self.look.white_balance = mode;
            self.send(Control::SetWhiteBalance { mode });
            self.remember(|k| k.white_balance = mode);
        }
    }

    pub fn toggle_exposure_lock(&mut self) {
        let can = self.streaming;
        if let Some(on) = self.look.exposure_lock.as_mut().filter(|_| can) {
            *on = !*on;
            let locked = *on;
            self.send(Control::SetExposureLock { locked });
        }
    }

    pub fn toggle_focus_lock(&mut self) {
        let can = self.streaming;
        if let Some(on) = self.look.focus_lock.as_mut().filter(|_| can) {
            *on = !*on;
            let locked = *on;
            self.send(Control::SetFocusLock { locked });
            self.forget_manual_focus();
        }
    }

    pub fn toggle_stabilization(&mut self) {
        let can = self.streaming;
        if let Some(on) = self.look.stabilization.as_mut().filter(|_| can) {
            *on = !*on;
            let enabled = *on;
            self.send(Control::SetStabilization { enabled });
            self.remember(|k| k.stabilization = enabled);
        }
    }

    pub fn toggle_manual_exposure(&mut self) {
        let can = self.can_adjust();
        if let Some(e) = self.look.tuning.manual_exposure.as_mut().filter(|_| can) {
            e.enabled = !e.enabled;
            let enabled = e.enabled;
            let manual = enabled.then_some(Manual { iso: e.iso, shutter: e.shutter });
            self.manual_exposure_send = Debounce::default();
            self.send(Control::SetManualExposure { enabled, iso: None, shutter: None });
            // какие значения взял телефон, придёт в STATUS
            self.remember(|k| k.manual_exposure = manual);
        }
    }

    /// Ползунки ручного режима: `None` — значение не меняется.
    pub fn drag_manual_exposure(&mut self, iso: Option<u32>, shutter: Option<u32>) {
        let can = self.can_adjust();
        if let Some(e) = self.look.tuning.manual_exposure.as_mut().filter(|e| can && e.enabled) {
            e.set(iso.unwrap_or(e.iso), shutter.unwrap_or(e.shutter));
            let manual = Manual { iso: e.iso, shutter: e.shutter };
            self.manual_exposure_send.touch(EXPOSURE_SEND_DELAY);
            self.remember(|k| k.manual_exposure = Some(manual));
        }
    }

    pub fn toggle_manual_focus(&mut self) {
        let can = self.can_adjust();
        if let Some(f) = self.look.tuning.manual_focus.as_mut().filter(|_| can) {
            f.enabled = !f.enabled;
            let enabled = f.enabled;
            let distance = enabled.then_some(f.distance);
            self.manual_focus_send = Debounce::default();
            self.send(Control::SetManualFocus { enabled, distance: None });
            self.remember(|k| k.manual_focus = distance);
        }
    }

    pub fn drag_manual_focus(&mut self, distance: f64) {
        let can = self.can_adjust();
        if let Some(f) = self.look.tuning.manual_focus.as_mut().filter(|f| can && f.enabled) {
            f.set(distance);
            let distance = f.distance;
            self.manual_focus_send.touch(EXPOSURE_SEND_DELAY);
            self.remember(|k| k.manual_focus = Some(distance));
        }
    }

    pub fn set_flicker(&mut self, mode: Flicker) {
        if self.set_mode(|t| &mut t.flicker, mode, Control::SetFlicker { mode }) {
            self.remember(|k| k.flicker = mode);
        }
    }

    pub fn set_noise_reduction(&mut self, mode: Processing) {
        if self.set_mode(|t| &mut t.noise_reduction, mode, Control::SetNoiseReduction { mode }) {
            self.remember(|k| k.noise_reduction = mode);
        }
    }

    pub fn set_sharpness(&mut self, mode: Processing) {
        if self.set_mode(|t| &mut t.sharpness, mode, Control::SetSharpness { mode }) {
            self.remember(|k| k.sharpness = mode);
        }
    }

    pub fn set_effect(&mut self, mode: Effect) {
        if self.set_mode(|t| &mut t.effect, mode, Control::SetEffect { mode }) {
            self.remember(|k| k.effect = mode);
        }
    }

    fn set_mode<T: Copy + PartialEq + Default>(
        &mut self,
        field: fn(&mut Tuning) -> &mut Option<Choice<T>>,
        value: T,
        command: Control,
    ) -> bool {
        let ok = self.can_adjust() && field(&mut self.look.tuning).as_mut().is_some_and(|c| c.set(value));
        if ok {
            self.send(command);
        }
        ok
    }

    // ------------------------------------------------------------ память о настройках съёмки

    fn look_key(&self) -> Option<String> {
        let (id, _) = self.target.as_ref()?;
        Some(format!("{id}|{}", <&str>::from(self.camera)))
    }

    /// Как эту камеру настроили в последний раз.
    pub fn saved_look(&self) -> looks::Look {
        self.look_key().and_then(|k| self.settings.looks.get(&k).cloned()).unwrap_or_default()
    }

    fn remember(&mut self, change: impl FnOnce(&mut looks::Look)) {
        let Some(key) = self.look_key() else { return };
        let old = self.saved_look();
        let mut look = old.clone();
        change(&mut look);
        if look != old {
            self.settings.looks.insert(key, look);
            self.save_later.touch(SAVE_DELAY);
        }
    }

    /// Тап, сброс и фиксация фокуса выключают на телефоне ручной фокус.
    fn forget_manual_focus(&mut self) {
        self.remember(|k| k.manual_focus = None);
    }

    /// После STATUS: возвращает камере сохранённые настройки, а потом запоминает то, что телефон уточнил.
    fn sync_look(&mut self) {
        if !self.streaming {
            self.restored = false; // после перезапуска камеры телефон часть настроек забывает
        } else if !self.restored && self.active_camera == self.camera {
            self.restored = true;
            // камеру, которую ещё не настраивали, не трогаем
            let saved = self.look_key().and_then(|k| self.settings.looks.get(&k).cloned());
            if let Some(look) = saved {
                self.apply_look(&look);
            }
        } else if self.restored && !self.has_pending() {
            let t = &self.look.tuning;
            let exposure = t.manual_exposure.filter(|e| e.enabled);
            let focus = t.manual_focus.filter(|f| f.enabled);
            self.remember(|k| {
                if let (Some(k), Some(e)) = (&mut k.manual_exposure, exposure) {
                    *k = Manual { iso: e.iso, shutter: e.shutter };
                }
                if let (Some(k), Some(f)) = (&mut k.manual_focus, focus) {
                    *k = f.distance;
                }
            });
        }
    }

    /// Передаёт камере набор настроек: только то, что отличается и что она умеет.
    pub fn apply_look(&mut self, look: &looks::Look) {
        if !self.can_adjust() {
            return;
        }
        if let Some(z) = look.zoom.filter(|z| self.can_zoom() && (z - self.zoom.value).abs() > 0.005) {
            self.zoom.value = z.clamp(self.zoom.min, self.zoom.max);
            self.zoom.send = Debounce::default();
            self.send(Control::SetZoom { zoom: self.zoom.value });
        }
        if self.can_expose() && (look.exposure - self.exposure.value).abs() > self.exposure.step / 2.0 {
            self.exposure.value = look.exposure.clamp(self.exposure.min, self.exposure.max);
            self.exposure.send = Debounce::default();
            self.send(Control::SetExposure { ev: self.exposure.value });
        }
        if self.look.white_balance != look.white_balance {
            self.set_white_balance(look.white_balance);
        }
        if self.look.stabilization.is_some_and(|on| on != look.stabilization) {
            self.toggle_stabilization();
        }
        let now = self.look.tuning.clone();
        if let Some(e) = now.manual_exposure {
            match look.manual_exposure {
                Some(m) => {
                    if let Some(e) = &mut self.look.tuning.manual_exposure {
                        e.enabled = true;
                        e.set(m.iso, m.shutter);
                    }
                    let (iso, shutter) = (Some(m.iso), Some(m.shutter));
                    self.manual_exposure_send = Debounce::default();
                    self.send(Control::SetManualExposure { enabled: true, iso, shutter });
                }
                None if e.enabled => self.toggle_manual_exposure(),
                None => {}
            }
        }
        if let Some(f) = now.manual_focus {
            match look.manual_focus {
                Some(distance) => {
                    if let Some(f) = &mut self.look.tuning.manual_focus {
                        f.enabled = true;
                        f.set(distance);
                    }
                    self.manual_focus_send = Debounce::default();
                    self.send(Control::SetManualFocus { enabled: true, distance: Some(distance) });
                }
                None if f.enabled => self.toggle_manual_focus(),
                None => {}
            }
        }
        if now.flicker.is_some_and(|c| c.value != look.flicker) {
            self.set_flicker(look.flicker);
        }
        if now.noise_reduction.is_some_and(|c| c.value != look.noise_reduction) {
            self.set_noise_reduction(look.noise_reduction);
        }
        if now.sharpness.is_some_and(|c| c.value != look.sharpness) {
            self.set_sharpness(look.sharpness);
        }
        if now.effect.is_some_and(|c| c.value != look.effect) {
            self.set_effect(look.effect);
        }
        // целиком, вместе с тем, чего эта камера не умеет
        let look = look.clone();
        self.remember(|k| *k = looks::Look { zoom: look.zoom.or(k.zoom), ..look });
    }

    /// Сохраняет нынешние настройки как пресет; `false` — имя пустое.
    pub fn save_preset(&mut self, name: &str) -> bool {
        let zoom = self.can_zoom().then_some(self.zoom.value);
        let look = looks::Look { zoom, ..self.saved_look() };
        let mut ok = false;
        self.update_settings(|s| ok = looks::save(&mut s.presets, name, look));
        ok
    }

    pub fn outdated(&self) -> Option<Outdated> {
        match self.phone_level?.cmp(&APP_LEVEL) {
            Ordering::Less => Some(Outdated::Phone),
            Ordering::Greater => Some(Outdated::Pc),
            Ordering::Equal => None,
        }
    }

    pub fn select_phone(&mut self, phone: &Phone) {
        if self.other.as_ref().and_then(|o| o.target.as_ref()).is_some_and(|(id, _)| *id == phone.id) {
            self.switch_phone();
        } else if !self.want_connected {
            self.target = Some((phone.id.clone(), phone.name.clone()));
        }
    }

    /// Подключается по адресу, введённому пользователем; `false` — это не адрес.
    pub fn connect_to_address(&mut self, text: &str) -> bool {
        let Some(addr) = parse_address(text) else { return false };
        let phone = Phone::manual(addr);
        self.disconnect();
        self.settings.manual_address = Some(addr.to_string());
        self.settings.last_phone_id = Some(phone.id.clone());
        self.settings.last_phone_name = Some(phone.name.clone());
        self.save();
        self.target = Some((phone.id.clone(), phone.name.clone()));
        self.discovery.set_manual(phone);
        self.phones = self.discovery.phones();
        self.want_connected = true;
        self.last_error = None;
        self.last_attempt = None;
        true
    }

    pub fn can_toggle_connection(&self) -> bool {
        self.want_connected || self.target_phone().is_some()
    }

    pub fn toggle_connection(&mut self) {
        if self.want_connected {
            self.stop();
        } else if self.target_phone().is_some() {
            self.want_connected = true;
            self.last_error = None;
            self.last_attempt = None;
        }
    }

    pub fn flip_camera(&mut self) {
        self.select_camera(match self.camera {
            CameraSide::Back => CameraSide::Front,
            CameraSide::Front => CameraSide::Back,
        });
    }

    pub fn select_camera(&mut self, camera: CameraSide) {
        if self.camera == camera {
            return;
        }
        self.camera = camera;
        self.active_camera = camera;
        self.reset_controls();
        self.pipeline.set_mirror(self.settings.mirror_for(camera));
        if self.link == Link::Connected {
            self.streaming = false;
            self.send(Control::SetCamera { camera });
        }
    }

    pub fn set_resolution(&mut self, r: Resolution) {
        if self.settings.resolution == r {
            return;
        }
        self.settings.resolution = r;
        self.save();
        self.reconnect_all();
    }

    pub fn set_fps(&mut self, fps: u32) {
        if self.settings.fps == fps {
            return;
        }
        self.settings.fps = fps;
        self.save();
        self.reconnect_all();
    }

    /// `None` — автоматический битрейт.
    pub fn set_bitrate(&mut self, bitrate: Option<u32>) {
        if self.settings.bitrate != bitrate {
            self.settings.bitrate = bitrate;
            self.bitrate_send.touch(EXPOSURE_SEND_DELAY);
        }
    }

    /// Наибольшая частота кадров для размера; `None` — камера такого размера не даёт.
    pub fn max_fps(&self, r: Resolution) -> Option<u32> {
        let Some(sizes) = &self.phone_sizes else { return Some(60) };
        let (w, h) = r.size();
        sizes.iter().find(|s| (s.0, s.1) == (w, h)).map(|s| s.2)
    }

    pub fn set_codec(&mut self, codec: Codec) {
        if self.settings.codec == codec {
            return;
        }
        self.settings.codec = codec;
        self.save();
        self.reconnect_all();
    }

    fn reconnect_all(&mut self) {
        self.reconnect();
        self.with_other(Self::reconnect);
    }

    /// Разрешение и кодек передаются только при подключении.
    fn reconnect(&mut self) {
        if self.want_connected {
            self.disconnect();
            self.last_attempt = None;
        }
    }

    /// Выбранный кодек, если этот компьютер может его декодировать.
    fn wanted_codec(&self) -> Codec {
        Some(self.settings.codec).filter(|&c| decoder::supports(c)).unwrap_or_default()
    }

    pub fn codec_support(&self, codec: Codec) -> CodecSupport {
        if codec == Codec::H264 {
            CodecSupport::Yes
        } else if !decoder::supports(codec) {
            CodecSupport::NotOnPc
        } else if self.phone_codecs.as_ref().is_some_and(|c| !c.contains(&codec)) {
            CodecSupport::NotOnPhone
        } else {
            CodecSupport::Yes
        }
    }

    pub fn can_torch(&self) -> bool {
        self.link == Link::Connected && self.torch.available
    }

    pub fn toggle_torch(&mut self) {
        if self.can_torch() {
            // показываем сразу, окончательное состояние придёт в STATUS
            self.torch.on = !self.torch.on;
            self.send(Control::SetTorch { enabled: self.torch.on });
        }
    }

    pub fn can_zoom(&self) -> bool {
        self.link == Link::Connected && self.zoom.known
    }

    pub fn zoom_to_preset(&mut self, preset: f64) {
        if self.can_zoom() && self.zoom.has_preset(preset) {
            let zoom = preset.clamp(self.zoom.min, self.zoom.max);
            self.zoom.value = zoom;
            self.zoom.send = Debounce::default();
            self.send(Control::SetZoom { zoom });
            self.remember(|k| k.zoom = Some(zoom));
        }
    }

    /// Ползунок или колесо мыши: команда уйдёт после паузы.
    pub fn drag_zoom(&mut self, value: f64) {
        if self.can_zoom() && value.is_finite() {
            let zoom = ((value * 100.0).round() / 100.0).clamp(self.zoom.min, self.zoom.max);
            self.zoom.value = zoom;
            self.zoom.send.touch(ZOOM_SEND_DELAY);
            self.remember(|k| k.zoom = Some(zoom));
        }
    }

    pub fn can_expose(&self) -> bool {
        self.link == Link::Connected && self.exposure.supported
    }

    pub fn drag_exposure(&mut self, value: f64) {
        if self.can_expose() && value.is_finite() {
            let ev = value.clamp(self.exposure.min, self.exposure.max);
            self.exposure.value = ev;
            self.exposure.send.touch(EXPOSURE_SEND_DELAY);
            self.remember(|k| k.exposure = ev);
        }
    }

    /// Клик по превью: `nx`, `ny` — точка (0..1) внутри отображённой картинки.
    pub fn focus_at(&mut self, nx: f64, ny: f64) {
        if self.streaming {
            let (x, y) = displayed_to_raw(nx, ny, self.pipeline.mirror(), self.pipeline.rotation());
            self.send(Control::FocusAt { x, y });
            self.forget_manual_focus();
        }
    }

    pub fn reset_focus(&mut self) {
        self.send(Control::ResetFocus);
        self.forget_manual_focus();
    }
}

/// Имя, которое телефон покажет рядом с кодом.
fn computer_name() -> String {
    let name = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
    };
    name.map(|n| n.trim().to_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::mpsc;
    use wificam_core::proto::*;
    use wificam_core::secure::{self, Ciphers};

    fn session(addr: SocketAddr) -> Session {
        let (tx, rx) = mpsc::channel();
        let phone = Phone { id: "test".into(), name: "Test".into(), addr };
        let mut s = Session::new(
            Settings::default(),
            Lang::En,
            Some(phone),
            EventSink { tx, wake: Arc::new(|| {}) },
            rx,
        );
        s.persist = false;
        s
    }

    fn tick_until(s: &mut Session, what: &str, cond: impl Fn(&Session) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !cond(s) {
            assert!(Instant::now() < end, "timeout: {what}");
            s.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn status(s: &mut TcpStream, json: &str) {
        write_message(s, MSG_STATUS, &[json.as_bytes()]).unwrap();
    }

    fn command(s: &mut TcpStream) -> Control {
        let (kind, p) = read_message(s, 10_000).unwrap();
        assert_eq!(kind, MSG_CONTROL);
        serde_json::from_slice(&p).unwrap()
    }

    #[test]
    fn full_conversation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.tick();
        assert_eq!(s.link, Link::Connecting);
        let (mut phone, _) = listener.accept().unwrap();
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (kind, hello) = read_message(&mut phone, 10_000).unwrap();
        let hello: Hello = serde_json::from_slice(&hello).unwrap();
        assert_eq!((kind, hello.width, hello.camera), (MSG_HELLO, 1920, CameraSide::Front));
        tick_until(&mut s, "connected", |s| s.link == Link::Connected);

        // до первого STATUS управление недоступно, а команды ждут
        assert!(!s.can_zoom() && !s.can_expose() && !s.can_torch());
        status(
            &mut phone,
            r#"{"state":"streaming","camera":"front","zoom":1.0,"zoomMin":1.0,"zoomMax":4.0,
            "torchAvailable":false,"exposure":0.0,"exposureMin":-2.0,"exposureMax":2.0,"exposureStep":0.5}"#,
        );
        tick_until(&mut s, "streaming", |s| s.streaming);
        assert_eq!(command(&mut phone), Control::SetAudio { enabled: true, source: AudioSource::Mic });
        assert!(s.can_zoom() && s.can_expose() && !s.can_torch() && !s.encrypted());
        assert!(!s.zoom.has_preset(0.5) && s.zoom.is_preset(1.0));

        // ползунок отправляет только последнее значение
        s.drag_zoom(1.5);
        s.drag_zoom(9.0);
        s.zoom_to_preset(0.5); // вне диапазона — игнорируется
        tick_until(&mut s, "zoom sent", |s| !s.zoom.send.pending());
        assert_eq!(command(&mut phone), Control::SetZoom { zoom: 4.0 });

        // клик с учётом зеркала фронтальной камеры
        s.focus_at(0.25, 0.5);
        assert_eq!(command(&mut phone), Control::FocusAt { x: 0.75, y: 0.5 });

        // смена камеры сбрасывает управление и зеркало
        s.flip_camera();
        assert_eq!(command(&mut phone), Control::SetCamera { camera: CameraSide::Back });
        assert!(!s.streaming && !s.can_zoom() && !s.pipeline.mirror());
        status(&mut phone, r#"{"state":"streaming","camera":"back","torchAvailable":true,"rotation":180}"#);
        tick_until(&mut s, "torch", |s| s.can_torch());
        assert_eq!(s.pipeline.rotation(), 180);
        s.toggle_torch();
        assert_eq!(command(&mut phone), Control::SetTorch { enabled: true });

        // обрыв связи — автоматическое переподключение с выбранной камерой
        drop(phone);
        tick_until(&mut s, "lost", |s| s.link == Link::Idle);
        assert!(s.last_error.is_some());
        tick_until(&mut s, "retry", |s| s.link == Link::Connecting);
        let (mut phone, _) = listener.accept().unwrap();
        let (_, hello) = read_message(&mut phone, 10_000).unwrap();
        assert_eq!(serde_json::from_slice::<Hello>(&hello).unwrap().camera, CameraSide::Back);

        // отключение пользователем закрывает сокет и больше не переподключается
        status(&mut phone, r#"{"state":"starting","camera":"back"}"#);
        tick_until(&mut s, "connected again", |s| s.active_codec == Codec::H264 && s.phone_codecs.is_some());
        s.toggle_connection();
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(matches!(command(&mut phone), Control::SetAudio { .. }));
        assert_eq!(phone.read(&mut [0; 16]).unwrap(), 0);
        s.tick();
        assert_eq!((s.link, s.want_connected), (Link::Idle, false));
    }

    #[test]
    fn phone_can_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.tick();
        let (mut phone, _) = listener.accept().unwrap();
        let (_, hello) = read_message(&mut phone, 10_000).unwrap();
        assert!(serde_json::from_slice::<Hello>(&hello).unwrap().phone_disconnect);
        status(&mut phone, r#"{"state":"streaming","camera":"front"}"#);
        tick_until(&mut s, "streaming", |s| s.streaming);
        status(&mut phone, r#"{"state":"disconnected","width":0,"height":0,"rotation":0}"#);
        drop(phone);
        tick_until(&mut s, "disconnected", |s| !s.want_connected);
        // дольше паузы между попытками
        std::thread::sleep(RETRY_DELAY + Duration::from_millis(200));
        s.tick();
        assert_eq!((s.link, s.streaming), (Link::Idle, false));
        assert!(s.last_error.is_some() && s.can_toggle_connection());
        // а кнопкой — сразу
        s.toggle_connection();
        s.tick();
        assert_eq!((s.link, s.last_error.is_none()), (Link::Connecting, true));
    }

    fn accept(listener: &TcpListener) -> (TcpStream, Hello) {
        let (mut phone, _) = listener.accept().unwrap();
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (_, hello) = read_message(&mut phone, 10_000).unwrap();
        (phone, serde_json::from_slice(&hello).unwrap())
    }

    /// Телефон версии 1.4: без списка кодеков, с батареей.
    fn power(battery: i32, temp: f64) -> String {
        format!(
            r#"{{"state":"streaming","camera":"front","paused":false,"battery":{battery},
                "charging":false,"batteryTemp":{temp},"thermal":"none","audioActive":true}}"#
        )
    }

    #[test]
    fn battery_saver() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.settings.overheat_action = SaverAction::Pause;
        s.tick();
        let (mut phone, _) = accept(&listener);
        status(&mut phone, &power(50, 30.0));
        tick_until(&mut s, "streaming", |s| s.streaming);
        assert_eq!((s.saving, s.power().unwrap().battery), (None, Some(50)));
        if decoder::supports(Codec::Av1) {
            assert_eq!(s.codec_support(Codec::Av1), CodecSupport::NotOnPhone);
        }

        // мало заряда — переподключение с меньшим качеством
        status(&mut phone, &power(15, 30.0));
        tick_until(&mut s, "reduced", |s| s.saving == Some(SaverAction::Reduce));
        s.tick();
        let (mut phone, hello) = accept(&listener);
        assert_eq!((hello.width, hello.fps, hello.bitrate), (1280, 30, 2_500_000));
        status(&mut phone, &power(15, 30.0));
        tick_until(&mut s, "streaming reduced", |s| s.streaming);
        assert_eq!(s.settings.resolution, Resolution::P1080, "выбор пользователя не меняется");
        assert!(matches!(command(&mut phone), Control::SetAudio { .. }));

        // перегрев — пауза в том же соединении
        status(&mut phone, &power(15, 50.0));
        tick_until(&mut s, "paused", |s| s.paused());
        assert_eq!(command(&mut phone), Control::SetPaused { paused: true });
        status(&mut phone, r#"{"state":"paused","paused":true,"battery":80,"batteryTemp":45}"#);
        status(&mut phone, r#"{"state":"paused","paused":true,"battery":80,"batteryTemp":30}"#);

        // всё в порядке — обычное качество
        tick_until(&mut s, "restored", |s| s.saving.is_none());
        s.tick();
        let (_phone, hello) = accept(&listener);
        assert_eq!((hello.width, s.paused()), (1920, false));
    }

    /// Телефон с настоящей проверкой доступа.
    struct Gate(TcpStream, Arc<std::sync::Mutex<String>>, Option<Ciphers>);

    impl pairing::Host for Gate {
        fn receive(&mut self) -> std::io::Result<Option<pairing::Auth>> {
            let (kind, p) = read_message(&mut self.0, 10_000)?;
            Ok((kind == MSG_AUTH).then(|| serde_json::from_slice(&p).unwrap()))
        }
        fn send(&mut self, auth: &pairing::Auth) -> std::io::Result<()> {
            write_message(&mut self.0, MSG_AUTH, &[&to_json(auth)])
        }
        fn secure(&mut self, ciphers: Ciphers) {
            self.2 = Some(ciphers);
        }
        fn visible(&self) -> bool {
            true
        }
        fn show(&mut self, prompt: Option<pairing::Prompt>) {
            if let Some(pairing::Prompt::Code { code, .. }) = prompt {
                *self.1.lock().unwrap() = code;
            }
        }
        fn decision(&mut self) -> Option<bool> {
            None
        }
    }

    #[test]
    fn pairs_with_a_code_once() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        let phone_keys = Arc::new(Keys::load(None));
        let guard = |listener: &TcpListener, allowed| {
            let (stream, hello) = accept(listener);
            let code = Arc::new(std::sync::Mutex::default());
            let (keys, shown) = (phone_keys.clone(), code.clone());
            let thread = std::thread::spawn(move || {
                let mut gate = Gate(stream, shown, None);
                let access = pairing::guard(&mut gate, &keys, "phone", &hello, "ip", allowed).unwrap();
                (access, gate.0, gate.2)
            });
            (thread, code)
        };
        s.tick();
        let (thread, code) = guard(&listener, true);
        tick_until(&mut s, "asked", |s| s.pairing == Some(Pairing::Code { wrong: false }));
        s.enter_code("wrong");
        assert_eq!(s.pairing, Some(Pairing::Checking));
        tick_until(&mut s, "asked again", |s| s.pairing == Some(Pairing::Code { wrong: true }));
        let right = code.lock().unwrap().clone();
        s.enter_code(&right);
        tick_until(&mut s, "paired", |s| s.pairing.is_none());
        let (access, mut phone, ciphers) = thread.join().unwrap();
        assert_eq!(access, pairing::Access::Granted);

        // команда ждала конца сопряжения и ушла зашифрованной; видео и статусы тоже шифруются
        let mut c = ciphers.unwrap();
        let (kind, cmd) = secure::read(&mut phone, Some(&mut c.receive), 1000).unwrap();
        assert!(matches!(serde_json::from_slice(&cmd), Ok(Control::SetAudio { .. })) && kind == MSG_CONTROL);
        let st = br#"{"state":"streaming","camera":"front"}"#;
        secure::write(&mut phone, Some(&mut c.send), MSG_STATUS, &[st]).unwrap();
        tick_until(&mut s, "encrypted stream", |s| s.streaming && s.encrypted());

        // а незашифрованному сообщению посреди соединения не верят
        status(&mut phone, r#"{"state":"disconnected"}"#);
        tick_until(&mut s, "forged", |s| s.link == Link::Idle);
        assert!(s.want_connected);

        // после обрыва связи код уже не нужен
        drop(phone);
        tick_until(&mut s, "retry", |s| s.link == Link::Connecting);
        let (thread, _) = guard(&listener, false);
        let (access, mut phone, _) = thread.join().unwrap();
        assert_eq!(access, pairing::Access::Granted);

        // ранняя сборка 2.0 после сопряжения не шифрует: объясняем и сами не переподключаемся
        status(&mut phone, r#"{"state":"starting","camera":"front"}"#);
        tick_until(&mut s, "outdated", |s| !s.want_connected);
        assert_eq!((s.outdated(), s.streaming), (Some(Outdated::Phone), false));
        drop(phone);
        s.toggle_connection();
        s.tick();
        let (thread, _) = guard(&listener, false);
        assert_eq!(thread.join().unwrap().0, pairing::Access::Granted);

        // телефон забыл компьютер и новых не принимает — сами больше не подключаемся
        phone_keys.forget_all();
        tick_until(&mut s, "lost again", |s| s.link == Link::Idle);
        tick_until(&mut s, "retry again", |s| s.link == Link::Connecting);
        let (thread, _) = guard(&listener, false);
        tick_until(&mut s, "refused", |s| !s.want_connected);
        assert_eq!(thread.join().unwrap().0, pairing::Access::Refused);
        assert!(s.last_error.is_some());
    }

    /// Телефон версии 1.7 с паролем.
    #[test]
    fn asks_for_the_password_of_version_1_7() {
        use secure::PasswordServer;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        let first = |listener: &TcpListener| {
            let (mut phone, _) = listener.accept().unwrap();
            phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (kind, payload) = read_message(&mut phone, 10_000).unwrap();
            (phone, kind, payload)
        };
        let refuse = |phone: &mut TcpStream, text: &str| {
            write_message(phone, MSG_ERROR, &[format!(r#"{{"error":"{text}"}}"#).as_bytes()]).unwrap();
        };
        s.tick();
        let (mut phone, kind, _) = first(&listener);
        assert_eq!(kind, MSG_HELLO);
        refuse(&mut phone, "Требуется пароль для подключения");
        tick_until(&mut s, "asked", |s| s.pairing == Some(Pairing::Password { wrong: false }));
        std::thread::sleep(RETRY_DELAY);
        s.tick();
        assert_eq!((s.link, s.want_connected), (Link::Idle, true), "ждём пользователя");

        s.enter_password("oops");
        s.tick();
        let (mut phone, kind, init) = first(&listener);
        assert_eq!(kind, MSG_AUTH_INIT);
        let server = PasswordServer::new("1234", &init).unwrap();
        write_message(&mut phone, MSG_AUTH_CHALLENGE, &[&server.challenge()]).unwrap();
        tick_until(&mut s, "wrong", |s| s.pairing == Some(Pairing::Password { wrong: true }));

        s.enter_password(" 1234 ");
        s.tick();
        let (mut phone, _, init) = first(&listener);
        let server = PasswordServer::new("1234", &init).unwrap();
        write_message(&mut phone, MSG_AUTH_CHALLENGE, &[&server.challenge()]).unwrap();
        let (kind, finish) = read_message(&mut phone, 10_000).unwrap();
        assert_eq!(kind, MSG_AUTH_FINISH);
        let mut c = server.finish(&finish).unwrap();
        tick_until(&mut s, "connected", |s| s.link == Link::Connected);
        assert_eq!(secure::read(&mut phone, Some(&mut c.receive), 10_000).unwrap().0, MSG_HELLO);
        assert_eq!(secure::read(&mut phone, Some(&mut c.receive), 10_000).unwrap().0, MSG_CONTROL);
        let st = br#"{"state":"streaming","camera":"front"}"#;
        secure::write(&mut phone, Some(&mut c.send), MSG_STATUS, &[st]).unwrap();
        tick_until(&mut s, "streaming", |s| s.streaming && s.encrypted());

        // пароль запомнен; если на телефоне его убрали, без шифрования сами не подключаемся
        drop(phone);
        tick_until(&mut s, "retry", |s| s.link == Link::Connecting);
        let (mut phone, kind, _) = first(&listener);
        assert_eq!(kind, MSG_AUTH_INIT);
        refuse(&mut phone, "На телефоне не задан пароль доступа — задайте пароль в приложении WiFiCam");
        tick_until(&mut s, "stopped", |s| !s.want_connected);
        assert!(s.last_error.is_some() && !s.encrypted());
    }

    #[test]
    fn camera_look_controls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.tick();
        let (mut phone, _) = accept(&listener);
        status(
            &mut phone,
            r#"{"state":"streaming","camera":"front","whiteBalance":"auto","whiteBalances":["auto","daylight"],
                "exposureLock":false,"stabilization":true}"#,
        );
        tick_until(&mut s, "streaming", |s| s.streaming);
        assert!(matches!(command(&mut phone), Control::SetAudio { .. }));
        s.set_white_balance(WhiteBalance::Cloudy); // у камеры нет
        s.set_white_balance(WhiteBalance::Daylight);
        assert_eq!(command(&mut phone), Control::SetWhiteBalance { mode: WhiteBalance::Daylight });
        s.toggle_focus_lock(); // не поддерживается
        s.toggle_exposure_lock();
        assert_eq!(command(&mut phone), Control::SetExposureLock { locked: true });
        s.toggle_stabilization();
        assert_eq!(command(&mut phone), Control::SetStabilization { enabled: false });
        assert_eq!(s.look.white_balance, WhiteBalance::Daylight);
    }

    #[test]
    fn manual_camera_controls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.tick();
        let (mut phone, _) = accept(&listener);
        let st = r#"{"state":"streaming","camera":"front","zoom":1.0,
            "manualExposure":{"enabled":false,"iso":400,"isoMin":100,"isoMax":1600,
                              "shutter":20000,"shutterMin":100,"shutterMax":33333},
            "manualFocus":{"enabled":false,"distance":0.0,"max":-1.0},
            "flicker":{"value":"auto","available":["auto","50hz"]}}"#;
        status(&mut phone, st);
        tick_until(&mut s, "streaming", |s| s.streaming);
        assert!(matches!(command(&mut phone), Control::SetAudio { .. }));
        s.toggle_manual_focus(); // неверный диапазон — считаем, что не умеет
        s.set_effect(Effect::Mono); // у камеры нет
        s.set_flicker(Flicker::Hz60);
        s.set_flicker(Flicker::Hz50);
        assert_eq!(command(&mut phone), Control::SetFlicker { mode: Flicker::Hz50 });
        s.drag_manual_exposure(Some(800), None); // ручной режим ещё выключен
        assert!(!s.has_pending());
        s.toggle_manual_exposure();
        assert_eq!(
            command(&mut phone),
            Control::SetManualExposure { enabled: true, iso: None, shutter: None }
        );
        s.drag_manual_exposure(Some(9999), None);
        s.drag_manual_exposure(None, Some(10_000));
        // STATUS во время движения ползунка его не сбивает
        status(&mut phone, &st.replace(r#""zoom":1.0"#, r#""zoom":2.0"#));
        tick_until(&mut s, "status", |s| s.zoom.value == 2.0);
        tick_until(&mut s, "sent", |s| !s.has_pending());
        assert_eq!(
            command(&mut phone),
            Control::SetManualExposure { enabled: true, iso: Some(1600), shutter: Some(10_000) }
        );
    }

    const LOOK_STATUS: &str = r#"{"state":"streaming","camera":"front","appLevel":1,
        "zoom":1.0,"zoomMin":1.0,"zoomMax":4.0,
        "exposure":0.0,"exposureMin":-2.0,"exposureMax":2.0,"exposureStep":0.1,
        "whiteBalance":"auto","whiteBalances":["auto","daylight","incandescent"],
        "manualExposure":{"enabled":false,"iso":400,"isoMin":100,"isoMax":1600,
                          "shutter":20000,"shutterMin":100,"shutterMax":33333}}"#;

    #[test]
    fn camera_settings_survive_reconnection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.tick();
        let (mut phone, _) = accept(&listener);
        status(&mut phone, LOOK_STATUS);
        tick_until(&mut s, "streaming", |s| s.streaming);
        assert!(matches!(command(&mut phone), Control::SetAudio { .. }));
        assert_eq!(s.outdated(), None);
        s.set_white_balance(WhiteBalance::Daylight);
        s.toggle_manual_exposure();
        s.drag_exposure(0.5);
        tick_until(&mut s, "sent", |s| !s.has_pending());
        for _ in 0..3 {
            command(&mut phone);
        }
        // телефон уточнил, с каких значений начал
        let on = LOOK_STATUS.replace(r#""enabled":false,"iso":400"#, r#""enabled":true,"iso":125"#);
        status(&mut phone, &on.replace("\"auto\",\"whiteBalances", "\"daylight\",\"whiteBalances"));
        tick_until(&mut s, "iso", |s| s.saved_look().manual_exposure.is_some_and(|m| m.iso == 125));

        drop(phone);
        tick_until(&mut s, "retry", |s| s.link == Link::Connecting);
        let (mut phone, _) = accept(&listener);
        status(&mut phone, LOOK_STATUS);
        tick_until(&mut s, "streaming again", |s| s.streaming);
        assert!(matches!(command(&mut phone), Control::SetAudio { .. }));
        assert_eq!(command(&mut phone), Control::SetExposure { ev: 0.5 });
        assert_eq!(command(&mut phone), Control::SetWhiteBalance { mode: WhiteBalance::Daylight });
        assert_eq!(
            command(&mut phone),
            Control::SetManualExposure { enabled: true, iso: Some(125), shutter: Some(20_000) }
        );
        // у другой камеры свои настройки
        s.select_camera(CameraSide::Back);
        assert_eq!(s.saved_look(), looks::Look::default());

        // пресет: сохранить, вернуть всё к автоматике, применить
        s.select_camera(CameraSide::Front);
        for _ in 0..2 {
            assert!(matches!(command(&mut phone), Control::SetCamera { .. }));
        }
        status(&mut phone, LOOK_STATUS);
        tick_until(&mut s, "front", |s| s.streaming);
        assert!(!s.save_preset(" ") && s.save_preset("Desk"));
        let mine = s.settings.presets[0].look.clone();
        assert_eq!((mine.zoom, mine.exposure, mine.white_balance), (Some(1.0), 0.5, WhiteBalance::Daylight));
        s.apply_look(&looks::built_in(Lang::En)[0].2);
        assert!(!s.saved_look().matches(&mine) && s.saved_look().manual_exposure.is_none());
        s.apply_look(&mine);
        assert!(s.saved_look().matches(&mine));
    }

    #[test]
    fn two_phones() {
        let (first, second) =
            (TcpListener::bind("127.0.0.1:0").unwrap(), TcpListener::bind("127.0.0.1:0").unwrap());
        let mut s = session(first.local_addr().unwrap());
        s.tick();
        let (mut a, _) = accept(&first);
        status(&mut a, r#"{"state":"streaming","camera":"front","appLevel":1}"#);
        tick_until(&mut s, "first", |s| s.streaming);
        assert_eq!(command(&mut a), Control::SetAudio { enabled: true, source: AudioSource::Mic });
        let output = s.pipeline.frames();
        let microphone = s.pipeline.audio.buffer();

        let phone = Phone { id: "two".into(), name: "Two".into(), addr: second.local_addr().unwrap() };
        s.add_second(&phone);
        assert!(!s.can_switch());
        s.with_other(|s| s.connect(&phone));
        let (mut b, _) = accept(&second);
        status(&mut b, r#"{"state":"streaming","camera":"front"}"#);
        tick_until(&mut s, "second", |s| s.can_switch());
        // микрофон работает только у того, кто в эфире
        assert_eq!(command(&mut b), Control::SetAudio { enabled: false, source: AudioSource::Mic });
        assert_eq!((s.outdated(), s.with_other(|s| s.outdated())), (None, Some(Some(Outdated::Phone))));
        assert_eq!(s.settings.second_phone_id.as_deref(), Some("two"));

        s.pipeline.set_shutter(true);
        s.switch_phone();
        assert_eq!(s.target.as_ref().unwrap().0, "two");
        assert!(s.pipeline.shutter(), "шторка не открывается сама");
        assert!(
            Arc::ptr_eq(&output, &s.pipeline.frames())
                && Arc::ptr_eq(&microphone, &s.pipeline.audio.buffer())
        );
        assert_eq!(command(&mut b), Control::SetAudio { enabled: true, source: AudioSource::Mic });
        assert_eq!(command(&mut a), Control::SetAudio { enabled: false, source: AudioSource::Mic });
        assert_eq!(s.settings.last_phone_id.as_deref(), Some("two"));

        // обрыв второго не мешает первому
        drop(a);
        tick_until(&mut s, "first lost", |s| !s.other().unwrap().streaming);
        assert!(s.streaming && !s.can_switch());
        s.remove_second();
        assert!(s.streaming && s.settings.second_phone_id.is_none());
    }

    #[test]
    fn sound_settings_reach_the_phone() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.update_settings(|s| s.mic_muted = true);
        s.tick();
        let (mut phone, _) = accept(&listener);
        status(&mut phone, r#"{"state":"starting","camera":"front"}"#);
        tick_until(&mut s, "connected", |s| s.link == Link::Connected);
        assert_eq!(command(&mut phone), Control::SetAudio { enabled: false, source: AudioSource::Mic });
        s.update_settings(|s| (s.mic_muted, s.audio_source) = (false, AudioSource::MicSystem));
        assert_eq!(command(&mut phone), Control::SetAudio { enabled: true, source: AudioSource::MicSystem });
        // без изменений ничего не отправляется
        s.update_settings(|_| ());
        s.update_settings(|s| s.audio_enabled = false);
        assert_eq!(command(&mut phone), Control::SetAudio { enabled: false, source: AudioSource::MicSystem });
    }

    #[test]
    fn old_phone_without_optional_fields() {
        let mut z = Zoom::default();
        let mut e = Exposure::default();
        let st = Status { state: "streaming".into(), ..Status::default() };
        z.apply(&st);
        e.apply(&st);
        assert!(!z.known && !e.supported);
    }
}
