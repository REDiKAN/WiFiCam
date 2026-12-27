//! Сетевая часть: ответ на поиск (UDP 45890) и трансляция одному ПК (TCP 45891).

use crate::camera::{Camera, Command, Events, Params, Phase, State};
use crate::encoder::{EncoderInfo, Packet};
use crate::service;
use crate::sound::{self, Sound};
use socket2::{SockRef, TcpKeepalive};
use std::io::{self, BufReader};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wificam_core::lang::Lang;
use wificam_core::proto::*;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// Старые версии для ПК не знают об отключении с телефона и переподключаются каждые секунду-две.
/// Им отказывают, пока они не прекратят попытки хотя бы на это время.
const QUIET: Duration = Duration::from_secs(6);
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
}

pub struct Config {
    pub id: String,
    pub name: String,
    pub sdk: i32,
    pub lang: Lang,
    pub encoders: Vec<EncoderInfo>,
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
        });
        (shared.config.on_state)(UiState::default());
        let (a, b) = (shared.clone(), shared.clone());
        let threads = vec![
            thread::Builder::new().name("discovery".into()).spawn(move || discovery_loop(&a, &udp))?,
            thread::Builder::new().name("server".into()).spawn(move || accept_loop(&b, &accept))?,
        ];
        Ok(Self { shared, listener, threads })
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
            let _ = c.stream.lock().unwrap().shutdown(Shutdown::Both);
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

fn discovery_loop(shared: &Shared, udp: &UdpSocket) {
    let offer = to_json(&Offer::new(shared.config.id.clone(), shared.config.name.clone()));
    let mut buf = [0u8; 1024];
    while shared.running() {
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
                (shared.config.on_state)(UiState::default());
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
    let (kind, payload) = read_message(&mut reader, MAX_CONTROL_LEN)?;
    if kind != MSG_HELLO {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "HELLO expected"));
    }
    stream.set_read_timeout(None)?;
    let mut hello: Hello = serde_json::from_slice::<Hello>(&payload)?.sanitized();
    log::info!("{hello:?}");
    if !hello.phone_disconnect && shared.refuses(ip) {
        return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "disconnected by the user"));
    }

    let conn = Arc::new(Connection {
        shared: shared.clone(),
        stream: Mutex::new(stream),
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
        let (kind, payload) = read_message(&mut reader, MAX_CONTROL_LEN)?;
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

struct Connection {
    shared: Arc<Shared>,
    stream: Mutex<TcpStream>,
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
        let mut s = self.stream.lock().unwrap();
        if let Err(e) = write_message(&mut *s, kind, parts) {
            log::info!("send: {e}");
            // разбудит цикл чтения, который завершит соединение
            let _ = s.shutdown(Shutdown::Both);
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
        codec: Some(s.codec),
        codecs: Some(s.codecs.clone()),
        bitrate: Some(s.bitrate as u32),
        sizes: (!s.sizes.is_empty()).then(|| s.sizes.clone()),
        ..Status::default()
    }
}
