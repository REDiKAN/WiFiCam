//! Состояние подключения и управления камерой, без привязки к интерфейсу.

use crate::client::{Client, Event, EventSink, Pairing};
use crate::decoder;
use crate::discovery::{parse_address, Discovery, Phone};
use crate::pipeline::Pipeline;
use crate::recorder;
use crate::saver::Saver;
use crate::settings::{self, Resolution, SaverAction, Settings};
use crate::stats::{Adaptive, Stats};
use crate::usb::{self, Usb};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wificam_core::geometry::displayed_to_raw;
use wificam_core::lang::Lang;
use wificam_core::pairing::{self, Keys};
use wificam_core::proto::{
    Audio, CameraSide, Codec, Control, Hello, Power, Status, WhiteBalance, STATE_DISCONNECTED,
};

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

pub struct Session {
    pub lang: Lang,
    pub settings: Settings,
    pub pipeline: Arc<Pipeline>,
    pub phones: Vec<Phone>,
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
    bitrate_send: Debounce,
    /// Ползунки и поля ввода меняются часто, а файл достаточно записать один раз.
    save_later: Debounce,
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
    /// Ход сопряжения; `None` — телефон ничего не просит.
    pub pairing: Option<Pairing>,
    keys: Arc<Keys>,
    /// `false` в тестах, чтобы не трогать настройки пользователя.
    pub persist: bool,
    hello_camera: CameraSide,
    client: Option<Client>,
    last_attempt: Option<Instant>,
    discovery: Discovery,
    usb: Usb,
    events: EventSink,
    rx: Receiver<(u64, Event)>,
}

impl Session {
    pub fn new(
        settings: Settings,
        lang: Lang,
        manual: Option<Phone>,
        events: EventSink,
        rx: Receiver<(u64, Event)>,
    ) -> Self {
        let camera = settings.default_camera;
        let target = match &manual {
            Some(p) => Some((p.id.clone(), p.name.clone())),
            None => settings
                .last_phone_id
                .clone()
                .filter(|id| !id.trim().is_empty())
                .map(|id| (id, settings.last_phone_name.clone().unwrap_or_default())),
        };
        let pipeline = Arc::new(Pipeline::default());
        // тесты не должны трогать ключи пользователя
        // тесты не трогают ключи пользователя, кроме live-тестов с настоящим телефоном
        let in_memory = cfg!(test) && std::env::var_os("WIFICAM_PHONE").is_none();
        let keys = Keys::load(if in_memory { None } else { settings::pairing_file() });
        let usb = Usb::start();
        usb.set_enabled(settings.usb);
        pipeline.set_mirror(settings.mirror_for(camera));
        pipeline.set_overlay(&settings.overlay);
        pipeline.audio.set_muted(settings.mic_muted || !settings.audio_enabled);
        Self {
            lang,
            pipeline,
            phones: Vec::new(),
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
            bitrate_send: Debounce::default(),
            save_later: Debounce::default(),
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
            pairing: None,
            keys: Arc::new(keys),
            usb,
            persist: true,
            hello_camera: camera,
            client: None,
            last_attempt: None,
            discovery: Discovery::start(
                manual.or_else(|| {
                    settings.manual_address.as_deref().and_then(parse_address).map(Phone::manual)
                }),
            ),
            events,
            rx,
            settings,
        }
    }

    /// Обрабатывает события сети и отложенные действия. Вызывается на каждом кадре интерфейса.
    pub fn tick(&mut self) {
        while let Ok((session, event)) = self.rx.try_recv() {
            if self.client.as_ref().is_some_and(|c| c.session == session) {
                self.on_event(event);
            }
        }

        self.phones = self.discovery.phones();
        self.phones.extend(self.usb.phones());
        if !self.want_connected && self.target.is_none() {
            self.target = self.phones.first().map(|p| (p.id.clone(), p.name.clone()));
        }
        let can_retry = self.last_attempt.is_none_or(|t| t.elapsed() >= RETRY_DELAY);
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
        if self.bitrate_send.take_due() {
            self.save();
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
        if self.save_later.take_due() {
            self.save();
        }
        let now = Instant::now();
        if self.streaming && self.stats.sample(now, self.pipeline.counters()) {
            self.adapt(now);
        }
    }

    fn adapt(&mut self, now: Instant) {
        if !(self.settings.adaptive_bitrate && self.live_bitrate) {
            return;
        }
        let (expected, configured) = (self.expected_fps(), self.request.bitrate);
        if let Some(bitrate) = self.adaptive.step(now, &self.stats, expected, configured) {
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
        self.zoom.send.pending() || self.exposure.send.pending() || self.bitrate_send.pending()
    }

    pub fn target_phone(&self) -> Option<&Phone> {
        let (id, _) = self.target.as_ref()?;
        self.phones.iter().find(|p| p.id == *id)
    }

    fn connect(&mut self, phone: &Phone) {
        self.disconnect();
        self.last_attempt = Some(Instant::now());
        self.target = Some((phone.id.clone(), phone.name.clone()));
        self.link = Link::Connecting;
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
        let session = self.pipeline.reset();
        self.client = Some(Client::connect(
            session,
            phone,
            hello,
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
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                crate::log!("connected");
                self.link = Link::Connected;
                // адрес из --connect действует только на этот запуск
                if let Some((id, name)) = self.target.clone().filter(|(id, _)| !Phone::is_manual_id(id)) {
                    self.settings.last_phone_id = Some(id);
                    self.settings.last_phone_name = Some(name);
                    self.save();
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
        self.look = Look {
            white_balance: st.white_balance.unwrap_or_default(),
            white_balances: st.white_balances.clone().unwrap_or_default(),
            exposure_lock: st.exposure_lock,
            focus_lock: st.focus_lock,
            stabilization: st.stabilization,
        };
        self.audio = st.audio;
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
        let Some((_, power)) = &self.power else { return };
        let action = self.saver.update(&self.settings, power);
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
                self.pipeline.frames.clear();
            }
        }
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    fn send_audio(&self) {
        let s = &self.settings;
        self.send(Control::SetAudio { enabled: s.audio_enabled && !s.mic_muted, source: s.audio_source });
    }

    /// Меняет настройки и применяет те, что действуют сразу.
    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let old = self.settings.clone();
        change(&mut self.settings);
        if self.settings == old {
            return;
        }
        self.save_later.touch(SAVE_DELAY);
        let s = &self.settings;
        if s.overlay != old.overlay {
            self.pipeline.set_overlay(&s.overlay);
        }
        if s.language != old.language {
            self.lang = s.language.lang();
        }
        if s.mirror_for(self.camera) != old.mirror_for(self.camera) {
            self.pipeline.set_mirror(s.mirror_for(self.camera));
        }
        let audio = |s: &Settings| (s.audio_enabled && !s.mic_muted, s.audio_source);
        if audio(s) != audio(&old) {
            self.pipeline.audio.set_muted(!audio(s).0);
            self.send_audio();
        }
        if old.adaptive_bitrate && !s.adaptive_bitrate && self.target_bitrate() != self.request.bitrate {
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
        }
    }

    pub fn toggle_exposure_lock(&mut self) {
        if let Some(on) = self.look.exposure_lock.as_mut().filter(|_| self.streaming) {
            *on = !*on;
            let locked = *on;
            self.send(Control::SetExposureLock { locked });
        }
    }

    pub fn toggle_focus_lock(&mut self) {
        if let Some(on) = self.look.focus_lock.as_mut().filter(|_| self.streaming) {
            *on = !*on;
            let locked = *on;
            self.send(Control::SetFocusLock { locked });
        }
    }

    pub fn toggle_stabilization(&mut self) {
        if let Some(on) = self.look.stabilization.as_mut().filter(|_| self.streaming) {
            *on = !*on;
            let enabled = *on;
            self.send(Control::SetStabilization { enabled });
        }
    }

    pub fn select_phone(&mut self, phone: &Phone) {
        if !self.want_connected {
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
        self.reconnect();
    }

    pub fn set_fps(&mut self, fps: u32) {
        if self.settings.fps == fps {
            return;
        }
        self.settings.fps = fps;
        self.save();
        self.reconnect();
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
        self.reconnect();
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
            self.zoom.value = preset.clamp(self.zoom.min, self.zoom.max);
            self.zoom.send = Debounce::default();
            self.send(Control::SetZoom { zoom: self.zoom.value });
        }
    }

    /// Ползунок или колесо мыши: команда уйдёт после паузы.
    pub fn drag_zoom(&mut self, value: f64) {
        if self.can_zoom() && value.is_finite() {
            self.zoom.value = ((value * 100.0).round() / 100.0).clamp(self.zoom.min, self.zoom.max);
            self.zoom.send.touch(ZOOM_SEND_DELAY);
        }
    }

    pub fn can_expose(&self) -> bool {
        self.link == Link::Connected && self.exposure.supported
    }

    pub fn drag_exposure(&mut self, value: f64) {
        if self.can_expose() && value.is_finite() {
            self.exposure.value = value.clamp(self.exposure.min, self.exposure.max);
            self.exposure.send.touch(EXPOSURE_SEND_DELAY);
        }
    }

    /// Клик по превью: `nx`, `ny` — точка (0..1) внутри отображённой картинки.
    pub fn focus_at(&self, nx: f64, ny: f64) {
        if self.streaming {
            let (x, y) = displayed_to_raw(nx, ny, self.pipeline.mirror(), self.pipeline.rotation());
            self.send(Control::FocusAt { x, y });
        }
    }

    pub fn reset_focus(&self) {
        self.send(Control::ResetFocus);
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
        assert_eq!(command(&mut phone), Control::SetAudio { enabled: true, source: AudioSource::Mic });

        // до первого STATUS управление недоступно
        assert!(!s.can_zoom() && !s.can_expose() && !s.can_torch());
        status(
            &mut phone,
            r#"{"state":"streaming","camera":"front","zoom":1.0,"zoomMin":1.0,"zoomMax":4.0,
            "torchAvailable":false,"exposure":0.0,"exposureMin":-2.0,"exposureMax":2.0,"exposureStep":0.5}"#,
        );
        tick_until(&mut s, "streaming", |s| s.streaming);
        assert!(s.can_zoom() && s.can_expose() && !s.can_torch());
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
        s.select_camera(CameraSide::Back);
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
        tick_until(&mut s, "connected again", |s| s.link == Link::Connected);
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
    struct Gate(TcpStream, Arc<std::sync::Mutex<String>>);

    impl pairing::Host for Gate {
        fn receive(&mut self) -> std::io::Result<Option<pairing::Auth>> {
            let (kind, p) = read_message(&mut self.0, 10_000)?;
            Ok((kind == MSG_AUTH).then(|| serde_json::from_slice(&p).unwrap()))
        }
        fn send(&mut self, auth: &pairing::Auth) -> std::io::Result<()> {
            write_message(&mut self.0, MSG_AUTH, &[&to_json(auth)])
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
                let mut gate = Gate(stream, shown);
                (pairing::guard(&mut gate, &keys, "phone", &hello, "ip", allowed).unwrap(), gate.0)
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
        let (access, phone) = thread.join().unwrap();
        assert_eq!(access, pairing::Access::Granted);

        // после обрыва связи код уже не нужен
        drop(phone);
        tick_until(&mut s, "lost", |s| s.link == Link::Idle);
        tick_until(&mut s, "retry", |s| s.link == Link::Connecting);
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
    fn sound_settings_reach_the_phone() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = session(listener.local_addr().unwrap());
        s.update_settings(|s| s.mic_muted = true);
        s.tick();
        let (mut phone, _) = accept(&listener);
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
