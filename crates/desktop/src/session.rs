//! Состояние подключения и управления камерой, без привязки к интерфейсу.

use crate::client::{Client, Event, EventSink};
use crate::decoder;
use crate::discovery::{parse_address, Discovery, Phone};
use crate::pipeline::Pipeline;
use crate::settings::{Resolution, Settings};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wificam_core::geometry::displayed_to_raw;
use wificam_core::lang::Lang;
use wificam_core::proto::{CameraSide, Codec, Control, Hello, Status, STATE_DISCONNECTED};

const RETRY_DELAY: Duration = Duration::from_millis(1200);
const ZOOM_SEND_DELAY: Duration = Duration::from_millis(300);
const EXPOSURE_SEND_DELAY: Duration = Duration::from_millis(150);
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
    pub zoom: Zoom,
    pub exposure: Exposure,
    pub torch: Torch,
    /// `false` в тестах, чтобы не трогать настройки пользователя.
    pub persist: bool,
    hello_camera: CameraSide,
    client: Option<Client>,
    last_attempt: Option<Instant>,
    discovery: Discovery,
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
        pipeline.set_mirror(settings.mirror_for(camera));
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
            zoom: Zoom::default(),
            exposure: Exposure::default(),
            torch: Torch::default(),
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
            if self.live_bitrate {
                self.send(Control::SetBitrate { bitrate: self.settings.bitrate() });
            } else {
                self.reconnect();
            }
        }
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
        let (width, height) = self.settings.resolution.size();
        let hello = Hello {
            width,
            height,
            fps: self.settings.fps,
            bitrate: self.settings.bitrate(),
            camera: self.camera,
            codec: self.wanted_codec(),
            phone_disconnect: true,
            ..Hello::default()
        };
        crate::log!("connecting to {} ({}) {width}x{height} {:?}", phone.name, phone.addr, self.camera);
        let session = self.pipeline.reset();
        self.client = Some(Client::connect(
            session,
            phone,
            hello,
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
        self.reset_controls();
        self.pipeline.reset();
    }

    fn reset_controls(&mut self) {
        self.zoom = Zoom::default();
        self.exposure = Exposure::default();
        self.torch = Torch::default();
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
            }
            Event::Status(st) => self.on_status(st),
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
        crate::log!("status: {st:?}");
        if st.state == STATE_DISCONNECTED {
            // на телефоне нажали «Отключить»: само не переподключается, только по кнопке
            self.want_connected = false;
            self.disconnect();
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
        self.active_codec = st.codec.unwrap_or_default();
        self.phone_codecs = Some(st.codecs.clone().unwrap_or_else(|| vec![Codec::H264]));
        self.streaming = st.state == "streaming";
        self.live_bitrate = st.bitrate.is_some();
        if self.streaming {
            // версии без этого поля умеют только 720p и 1080p при 30 к/с
            let old = || vec![(1280, 720, 30), (1920, 1080, 30)];
            self.phone_sizes = Some(st.sizes.clone().unwrap_or_else(old));
        }
        self.last_error = if self.streaming { None } else { st.error.clone().or(self.last_error.take()) };
        self.pipeline.set_phone_rotation(if st.rotation == 180 { 180 } else { 0 });
        self.torch.available = st.torch_available.unwrap_or(false);
        self.torch.on = self.torch.available && st.torch.unwrap_or(false);
        self.exposure.apply(&st);
        self.zoom.apply(&st);
    }

    fn send(&self, cmd: Control) {
        if let Some(c) = self.client.as_ref().filter(|_| self.link == Link::Connected) {
            crate::log!("send {cmd:?}");
            c.send(&cmd);
        }
    }

    fn save(&self) {
        if self.persist {
            self.settings.save();
        }
    }

    // ------------------------------------------------------------ действия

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
            self.want_connected = false;
            self.disconnect();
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

    pub fn set_default_camera(&mut self, camera: CameraSide) {
        self.settings.default_camera = camera;
        self.save();
    }

    pub fn set_default_mirror(&mut self, front: bool, back: bool) {
        self.settings.mirror_front = front;
        self.settings.mirror_back = back;
        self.save();
        self.pipeline.set_mirror(self.settings.mirror_for(self.camera));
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
