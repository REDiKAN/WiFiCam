//! Сетевая часть: ответ на поиск (UDP 45890) и трансляция одному ПК (TCP 45891).

use crate::camera::{Camera, Command, Events, Params, Phase, State};
use crate::encoder::{EncoderInfo, Packet};
use crate::service;
use crate::sound::{self, Sound};
use socket2::{SockRef, TcpKeepalive};
use std::collections::{HashSet, VecDeque};
use std::io::{self, BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wificam_core::lang::Lang;
use wificam_core::pairing::{self, Access, Auth, Keys, Prompt};
use wificam_core::proto::*;
use wificam_core::secure::{self, Cipher, Ciphers, PasswordServer};

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// Старые версии для ПК не знают об отключении с телефона и переподключаются каждые секунду-две.
/// Им отказывают, пока они не прекратят попытки хотя бы на это время.
const QUIET: Duration = Duration::from_secs(6);
/// Сколько не показывать новый код после нескольких неверных.
const PAIRING_LOCK: Duration = Duration::from_secs(30);
/// Сколько виден пароль после неудачной попытки. Версии 1.6–1.7 повторяют её каждые 4 секунды.
const PASSWORD_SHOWN: Duration = Duration::from_secs(20);
/// Столько ПК может считать ключ из пароля.
const PASSWORD_TIMEOUT: Duration = Duration::from_secs(10);
const GATE_POLL: Duration = Duration::from_millis(300);
/// Больше команд ещё не проверенный ПК прислать не может.
const MAX_EARLY: usize = 16;
const MAX_AUTH_LEN: usize = 16_384;
const DISCOVERY_POLL: Duration = Duration::from_millis(500);

/// Что показать на экране телефона.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    pub pc: Option<String>,
    pub camera: CameraSide,
    /// Размер кадра, пока идёт трансляция.
    pub streaming: Option<(i32, i32)>,
    pub error: Option<String>,
    /// Камера выключена по просьбе компьютера.
    pub paused: bool,
    /// Вопрос о новом компьютере.
    pub prompt: Option<Prompt>,
    /// Есть сопряжённые компьютеры.
    pub paired: bool,
}

pub struct Config {
    pub id: String,
    pub name: String,
    pub sdk: i32,
    pub lang: Lang,
    pub encoders: Vec<EncoderInfo>,
    pub keys: Keys,
    /// Видно ли окно приложения.
    pub visible: fn() -> bool,
    /// Текущий поворот экрана в градусах.
    pub display_degrees: Box<dyn Fn() -> i32 + Send + Sync>,
    pub on_state: Box<dyn Fn(UiState) + Send + Sync>,
}

struct Shared {
    config: Config,
    running: AtomicBool,
    current: Mutex<Option<TcpStream>>,
    /// Соединение, которое можно закрыть кнопкой: ПК уже представился.
    connection: Mutex<Option<Arc<Connection>>>,
    /// Отключённый кнопкой старый ПК и время его последней попытки.
    refused: Mutex<Option<(IpAddr, Instant)>>,
    /// Старые ПК, которые пользователь разрешил; до выключения камеры.
    allowed: Mutex<HashSet<IpAddr>>,
    decision: Mutex<Option<bool>>,
    pairing_locked: Mutex<Option<Instant>>,
    /// ПК версии 1.6–1.7 с неподходящим паролем: какой нужен, показывается на экране.
    password: Mutex<Option<PasswordRequest>>,
}

struct PasswordRequest {
    ip: IpAddr,
    prompt: Prompt,
    at: Instant,
}

pub struct Server {
    shared: Arc<Shared>,
    listener: TcpListener,
    threads: Vec<JoinHandle<()>>,
}

impl Server {
    pub fn start(config: Config) -> io::Result<Self> {
        // SO_REUSEADDR в std для TcpListener на Unix уже включён
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT))?;
        udp.set_read_timeout(Some(DISCOVERY_POLL))?;
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, VIDEO_PORT))?;
        let accept = listener.try_clone()?;
        let shared = Arc::new(Shared {
            config,
            running: AtomicBool::new(true),
            current: Mutex::new(None),
            connection: Mutex::new(None),
            refused: Mutex::new(None),
            allowed: Mutex::default(),
            decision: Mutex::default(),
            pairing_locked: Mutex::default(),
            password: Mutex::default(),
        });
        shared.show(None);
        let (a, b) = (shared.clone(), shared.clone());
        let threads = vec![
            thread::Builder::new().name("discovery".into()).spawn(move || discovery_loop(&a, &udp))?,
            thread::Builder::new().name("server".into()).spawn(move || accept_loop(&b, &accept))?,
        ];
        Ok(Self { shared, listener, threads })
    }

    /// Кнопка под вопросом о новом компьютере.
    pub fn answer(&self, allow: bool) {
        let request = self.shared.password.lock().unwrap().take();
        if let Some(p) = request {
            if !allow {
                *self.shared.refused.lock().unwrap() = Some((p.ip, Instant::now()));
            }
            self.shared.show(None);
            return;
        }
        *self.shared.decision.lock().unwrap() = Some(allow);
    }

    pub fn forget_computers(&self) {
        self.shared.config.keys.forget_all();
        self.shared.allowed.lock().unwrap().clear();
        self.shared.show(None);
    }

    /// Отключает ПК по просьбе пользователя телефона. Не ждёт сети: вызывается из потока интерфейса.
    pub fn disconnect_pc(&self) {
        let Some(c) = self.shared.connection.lock().unwrap().take() else { return };
        log::info!("disconnecting {} (understands: {})", c.pc, c.understands_disconnect);
        if !c.understands_disconnect {
            *self.shared.refused.lock().unwrap() = c.pc.parse().ok().map(|ip| (ip, Instant::now()));
        }
        thread::spawn(move || {
            let bye = Status { state: STATE_DISCONNECTED.into(), ..Status::default() };
            c.send(MSG_STATUS, &[&to_json(&bye)]);
            let _ = c.out.lock().unwrap().stream.shutdown(Shutdown::Both);
        });
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.running.store(false, Ordering::SeqCst);
        // shutdown() будит accept() и чтение текущего соединения
        let _ = SockRef::from(&self.listener).shutdown(Shutdown::Both);
        if let Some(s) = self.shared.current.lock().unwrap().as_ref() {
            let _ = s.shutdown(Shutdown::Both);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Shared {
    /// Экран, пока никто не подключён.
    fn show(&self, prompt: Option<Prompt>) {
        let password = self.password.lock().unwrap().as_ref().map(|p| p.prompt.clone());
        let prompt = prompt.or(password);
        (self.config.on_state)(UiState {
            prompt,
            paired: !self.config.keys.is_empty(),
            ..UiState::default()
        });
    }

    /// Убирает с экрана пароль, который больше никто не спрашивает.
    fn expire_password(&self) {
        // пока идёт соединение, экран занят им
        if self.current.lock().unwrap().is_some() {
            return;
        }
        let expired = self.password.lock().unwrap().take_if(|p| p.at.elapsed() >= PASSWORD_SHOWN);
        if expired.is_some() {
            self.show(None);
        }
    }

    /// ПК версии 1.6–1.7 с паролем: доказывает, что знает тот же пароль, и дальше всё шифруется.
    fn check_password(
        &self,
        reader: &mut BufReader<TcpStream>,
        init: &[u8],
        ip: IpAddr,
    ) -> io::Result<Ciphers> {
        let refuse = |reader: &BufReader<TcpStream>, text: &str| {
            let error = serde_json::json!({ "error": text }).to_string();
            let _ = write_message(&mut reader.get_ref(), MSG_ERROR, &[error.as_bytes()]);
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "password handshake failed"))
        };
        let password = self.config.keys.own_password();
        let Some(server) = PasswordServer::new(&password, init) else {
            return refuse(reader, "Некорректные параметры шифрования");
        };
        write_message(&mut reader.get_ref(), MSG_AUTH_CHALLENGE, &[&server.challenge()])?;
        reader.get_ref().set_read_timeout(Some(PASSWORD_TIMEOUT))?;
        // с другим паролем ПК отключается сам, не ответив
        let ciphers = match read_message(reader, MAX_AUTH_LEN) {
            Ok((MSG_AUTH_FINISH, finish)) => server.finish(&finish),
            _ => None,
        };
        if let Some(c) = ciphers {
            *self.password.lock().unwrap() = None;
            return Ok(c);
        }
        let prompt = Prompt::Password { pc: ip.to_string(), password };
        *self.password.lock().unwrap() = Some(PasswordRequest { ip, prompt, at: Instant::now() });
        self.show(None);
        thread::sleep(Duration::from_millis(300)); // против перебора
        refuse(reader, "Неверный пароль для подключения")
    }

    /// Пускает сопряжённые ПК, остальным нужно согласие пользователя. Возвращает шифры (их нет только у
    /// версий без сопряжения) и команды, которые такая версия прислала, не дожидаясь ответа.
    fn authorize(
        &self,
        reader: &mut BufReader<TcpStream>,
        hello: &Hello,
        ip: IpAddr,
    ) -> io::Result<(Option<Ciphers>, VecDeque<Vec<u8>>)> {
        if hello.pairing == 0 && self.allowed.lock().unwrap().contains(&ip) {
            return Ok((None, VecDeque::new()));
        }
        *self.decision.lock().unwrap() = None;
        let mut gate = Gate { shared: self, reader, ciphers: None, early: VecDeque::new() };
        let c = &self.config;
        let free = self.pairing_locked.lock().unwrap().is_none_or(|t| t.elapsed() >= PAIRING_LOCK);
        let access = pairing::guard(&mut gate, &c.keys, &c.id, hello, &ip.to_string(), free)?;
        log::info!("{ip}: {access:?}");
        match access {
            Access::Granted if hello.pairing == 0 => {
                self.allowed.lock().unwrap().insert(ip);
            }
            Access::Granted => {}
            Access::Refused | Access::TooManyAttempts => {
                if access == Access::TooManyAttempts {
                    *self.pairing_locked.lock().unwrap() = Some(Instant::now());
                }
                if hello.pairing == 0 {
                    // иначе старая версия сразу переподключится и спросит снова
                    *self.refused.lock().unwrap() = Some((ip, Instant::now()));
                }
                return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "not allowed"));
            }
        }
        // незашифрованные команды сопряжённого ПК мог подставить кто угодно
        let early = if gate.ciphers.is_some() { VecDeque::new() } else { gate.early };
        Ok((gate.ciphers, early))
    }

    /// Продолжает ли этот ПК сам переподключаться после отключения кнопкой.
    fn refuses(&self, ip: IpAddr) -> bool {
        let mut refused = self.refused.lock().unwrap();
        match &mut *refused {
            Some((r, last)) if *r == ip && last.elapsed() < QUIET => {
                *last = Instant::now();
                true
            }
            _ => false,
        }
    }

    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

/// Соединение с ПК, которому ещё не разрешили доступ.
struct Gate<'a> {
    shared: &'a Shared,
    reader: &'a mut BufReader<TcpStream>,
    ciphers: Option<Ciphers>,
    early: VecDeque<Vec<u8>>,
}

impl pairing::Host for Gate<'_> {
    fn receive(&mut self) -> io::Result<Option<Auth>> {
        self.reader.get_ref().set_read_timeout(Some(GATE_POLL))?;
        // до прихода первого байта ничего не читаем, чтобы тайм-аут не разрезал сообщение
        match self.reader.fill_buf() {
            Ok([]) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Ok(None)
            }
            Err(e) => return Err(e),
        }
        self.reader.get_ref().set_read_timeout(Some(HELLO_TIMEOUT))?;
        let (kind, payload) = read_message(self.reader, MAX_AUTH_LEN)?;
        match kind {
            MSG_AUTH => return Ok(serde_json::from_slice(&payload).ok()),
            MSG_CONTROL if self.early.len() < MAX_EARLY => self.early.push_back(payload),
            _ => {}
        }
        Ok(None)
    }

    fn send(&mut self, auth: &Auth) -> io::Result<()> {
        write_message(&mut self.reader.get_ref(), MSG_AUTH, &[&to_json(auth)])
    }

    fn secure(&mut self, ciphers: Ciphers) {
        self.ciphers = Some(ciphers);
    }

    fn visible(&self) -> bool {
        (self.shared.config.visible)()
    }

    fn show(&mut self, prompt: Option<Prompt>) {
        self.shared.show(prompt);
    }

    fn decision(&mut self) -> Option<bool> {
        self.shared.decision.lock().unwrap().take()
    }
}

fn discovery_loop(shared: &Shared, udp: &UdpSocket) {
    let offer = to_json(&Offer::new(shared.config.id.clone(), shared.config.name.clone()));
    let mut buf = [0u8; 1024];
    while shared.running() {
        shared.expire_password();
        // таймаут чтения и посторонние пакеты — обычное дело
        if let Ok((n, from)) = udp.recv_from(&mut buf) {
            if &buf[..n] == DISCOVER_REQUEST {
                let _ = udp.send_to(&offer, from);
            }
        }
    }
}

fn accept_loop(shared: &Arc<Shared>, listener: &TcpListener) {
    while shared.running() {
        match listener.accept() {
            Ok((stream, addr)) => {
                *shared.current.lock().unwrap() = stream.try_clone().ok();
                // сервер могли остановить между accept() и записью current
                if !shared.running() {
                    break;
                }
                log::info!("PC connected: {addr}");
                if let Err(e) = serve(shared, stream, addr.ip()) {
                    log::info!("PC disconnected: {e}");
                }
                *shared.current.lock().unwrap() = None;
                *shared.connection.lock().unwrap() = None;
                shared.show(None);
            }
            Err(e) if shared.running() => {
                log::warn!("accept: {e}");
                thread::sleep(Duration::from_millis(200));
            }
            Err(_) => break,
        }
    }
}

/// Обслуживает одно соединение; возвращается, когда ПК отключился.
fn serve(shared: &Arc<Shared>, stream: TcpStream, ip: IpAddr) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let sock = SockRef::from(&stream);
    let _ = sock.set_send_buffer_size(1 << 20);
    sock.set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(Duration::from_secs(3))
            .with_interval(Duration::from_secs(1))
            .with_retries(4),
    )?;

    let mut reader = BufReader::new(stream.try_clone()?);
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let (mut kind, mut payload) = read_message(&mut reader, MAX_CONTROL_LEN)?;
    let mut ciphers = None;
    if kind == MSG_AUTH_INIT {
        if shared.refuses(ip) {
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "denied by the user"));
        }
        let c = ciphers.insert(shared.check_password(&mut reader, &payload, ip)?);
        (kind, payload) = secure::read(&mut reader, Some(&mut c.receive), MAX_CONTROL_LEN)?;
    }
    if kind != MSG_HELLO {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "HELLO expected"));
    }
    let mut hello: Hello = serde_json::from_slice::<Hello>(&payload)?.sanitized();
    log::info!("{hello:?}");
    if !hello.phone_disconnect && shared.refuses(ip) {
        return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "disconnected by the user"));
    }
    let mut early = VecDeque::new();
    // пароль уже доказал, что этого ПК ждали
    if ciphers.is_none() {
        (ciphers, early) = shared.authorize(&mut reader, &hello, ip)?;
    }
    stream.set_read_timeout(None)?;
    let (send, mut receive) = ciphers.map(|c| (c.send, c.receive)).unzip();

    let conn = Arc::new(Connection {
        shared: shared.clone(),
        out: Mutex::new(Out { stream, cipher: send }),
        pc: ip.to_string(),
        understands_disconnect: hello.phone_disconnect,
        view: Mutex::default(),
    });
    let sound = Sound::start(shared.config.lang, conn.clone());
    *shared.connection.lock().unwrap() = Some(conn.clone());
    let start = |side: CameraSide, hello: &Hello| {
        let c = &shared.config;
        let params = Params {
            side,
            size: (hello.width as i32, hello.height as i32),
            fps: hello.fps as i32,
            bitrate: hello.bitrate as i32,
            display_degrees: (c.display_degrees)(),
            sdk: c.sdk,
            lang: c.lang,
            codec: hello.codec,
            encoders: c.encoders.clone(),
        };
        Camera::start(params, conn.clone())
    };
    let mut side = hello.camera;
    let mut camera = Some(start(side, &hello));
    loop {
        let (kind, payload) = match early.pop_front() {
            Some(payload) => (MSG_CONTROL, payload),
            None => secure::read(&mut reader, receive.as_mut(), MAX_CONTROL_LEN)?,
        };
        if kind != MSG_CONTROL {
            continue;
        }
        // неизвестные и некорректные команды игнорируются
        let Ok(cmd) = serde_json::from_slice::<Control>(&payload) else { continue };
        log::info!("{cmd:?}");
        let cmd = match cmd {
            Control::SetCamera { camera: new } => {
                let paused = camera.is_none();
                if new != side {
                    side = new;
                    drop(camera.take()); // сначала полностью закрыть старую камеру
                    if !paused {
                        camera = Some(start(side, &hello));
                    }
                }
                continue;
            }
            Control::SetPaused { paused } => {
                if paused != camera.is_none() {
                    drop(camera.take());
                    conn.set_paused(paused);
                    sound.set_paused(paused);
                    if !paused {
                        camera = Some(start(side, &hello));
                    }
                }
                continue;
            }
            Control::SetAudio { enabled, source } => {
                sound.set(enabled.then_some(source));
                continue;
            }
            Control::SetZoom { zoom } => Command::Zoom(zoom),
            Control::SetTorch { enabled } => Command::Torch(enabled),
            Control::FocusAt { x, y } => Command::Focus(x, y),
            Control::ResetFocus => Command::ResetFocus,
            Control::SetExposure { ev } => Command::Exposure(ev),
            Control::SetWhiteBalance { mode } => Command::WhiteBalance(mode),
            Control::SetExposureLock { locked } => Command::ExposureLock(locked),
            Control::SetFocusLock { locked } => Command::FocusLock(locked),
            Control::SetStabilization { enabled } => Command::Stabilization(enabled),
            Control::SetManualExposure { enabled, iso, shutter } => {
                Command::ManualExposure { enabled, iso, shutter }
            }
            Control::SetManualFocus { enabled, distance } => Command::ManualFocus { enabled, distance },
            Control::SetFlicker { mode } => Command::Flicker(mode),
            Control::SetNoiseReduction { mode } => Command::NoiseReduction(mode),
            Control::SetSharpness { mode } => Command::Sharpness(mode),
            Control::SetEffect { mode } => Command::Effect(mode),
            Control::SetBitrate { bitrate } => {
                hello.bitrate = bitrate.clamp(BITRATE_RANGE.0, BITRATE_RANGE.1);
                Command::Bitrate(hello.bitrate as i32)
            }
        };
        if let Some(c) = &camera {
            c.send(cmd);
        }
    }
}

/// Исходящая часть соединения: номера зашифрованных сообщений должны идти подряд.
struct Out {
    stream: TcpStream,
    cipher: Option<Cipher>,
}

struct Connection {
    shared: Arc<Shared>,
    out: Mutex<Out>,
    pc: String,
    understands_disconnect: bool,
    view: Mutex<View>,
}

/// Из чего складывается STATUS.
#[derive(Default)]
struct View {
    camera: Option<State>,
    paused: bool,
    audio: Audio,
}

impl Connection {
    fn send(&self, kind: u8, parts: &[&[u8]]) {
        let mut out = self.out.lock().unwrap();
        let Out { stream, cipher } = &mut *out;
        if let Err(e) = secure::write(stream, cipher.as_mut(), kind, parts) {
            log::info!("send: {e}");
            // разбудит цикл чтения, который завершит соединение
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn set_paused(&self, paused: bool) {
        self.view.lock().unwrap().paused = paused;
        self.report();
    }

    /// Сообщает состояние компьютеру и экрану телефона.
    fn report(&self) {
        let power = service::power();
        // под блокировкой, чтобы старое состояние не ушло после нового
        let view = self.view.lock().unwrap();
        let Some(s) = &view.camera else { return };
        let mut status = Status { paused: Some(view.paused), power, audio: view.audio.clone(), ..status(s) };
        if view.paused {
            status.state = "paused".into();
            status.error = None;
        }
        self.send(MSG_STATUS, &[&to_json(&status)]);
        (self.shared.config.on_state)(UiState {
            pc: Some(self.pc.clone()),
            camera: s.side,
            streaming: (s.phase == Phase::Streaming).then_some(s.size),
            error: match &s.phase {
                Phase::Error(e) if !view.paused => Some(e.clone()),
                _ => None,
            },
            paused: view.paused,
            prompt: None,
            paired: true,
        });
    }
}

impl Events for Connection {
    fn packet(&self, packet: Packet) {
        match packet {
            Packet::Config(data) => self.send(MSG_CONFIG, &[data]),
            Packet::Frame { data, pts_us, keyframe } => {
                self.send(MSG_VIDEO, &[&video_header(keyframe, pts_us), data]);
            }
        }
    }

    fn state(&self, s: &State) {
        self.view.lock().unwrap().camera = Some(s.clone());
        self.report();
    }
}

impl sound::Events for Connection {
    fn config(&self) {
        self.send(MSG_AUDIO_CONFIG, &[&audio_config(&AUDIO_ASC)]);
    }

    fn frame(&self, aac: &[u8], pts_us: i64) {
        self.send(MSG_AUDIO, &[&video_header(false, pts_us), aac]);
    }

    fn sound_state(&self, audio: Audio) {
        self.view.lock().unwrap().audio = audio;
        self.report();
    }
}

fn status(s: &State) -> Status {
    let round2 = |v: f64| Some((v * 100.0).round() / 100.0);
    let (state, error) = match &s.phase {
        Phase::Starting => ("starting", None),
        Phase::Streaming => ("streaming", None),
        Phase::Error(e) => ("error", Some(e.clone())),
    };
    Status {
        state: state.into(),
        app_level: Some(APP_LEVEL),
        camera: Some(s.side),
        width: s.size.0 as u32,
        height: s.size.1 as u32,
        rotation: s.rotation,
        error,
        zoom: round2(s.zoom),
        zoom_min: round2(s.zoom_range.0),
        zoom_max: round2(s.zoom_range.1),
        torch: Some(s.torch),
        torch_available: Some(s.torch_available),
        focus_supported: Some(s.focus_supported),
        exposure: Some(s.exposure),
        exposure_min: Some(s.exposure_range.0),
        exposure_max: Some(s.exposure_range.1),
        exposure_step: Some(s.exposure_step),
        white_balance: Some(s.white_balance),
        white_balances: Some(s.white_balances.clone()),
        exposure_lock: s.exposure_lock,
        focus_lock: s.focus_lock,
        stabilization: s.stabilization,
        tuning: s.tuning.clone(),
        codec: Some(s.codec),
        codecs: Some(s.codecs.clone()),
        bitrate: Some(s.bitrate as u32),
        sizes: (!s.sizes.is_empty()).then(|| s.sizes.clone()),
        ..Status::default()
    }
}
