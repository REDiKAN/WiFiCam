//! TCP-соединение с телефоном: управление → телефону, видео и статусы ← от телефона.

use crate::discovery::Phone;
use crate::pipeline::Pipeline;
use socket2::{SockRef, TcpKeepalive};
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use wificam_core::lang::Lang;
use wificam_core::pairing::{self, Auth, Keys, Reply};
use wificam_core::proto::*;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub enum Event {
    Connected,
    Status(Box<Status>),
    Pairing(Pairing),
    /// Ошибка, о которой сообщил телефон или декодер; соединение остаётся.
    Error(String),
    /// Соединение не установлено или потеряно (не по нашей инициативе).
    Closed(String),
}

/// Чего ждёт телефон, прежде чем показать камеру.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pairing {
    /// Приложение на телефоне нужно открыть: код появится на его экране.
    Open,
    /// Нужен код с экрана телефона.
    Code {
        wrong: bool,
    },
    /// Код отправлен, ответа ещё нет.
    Checking,
    Done,
    Refused,
}

/// Доставляет события в поток интерфейса; `u64` — номер сессии.
#[derive(Clone)]
pub struct EventSink {
    pub tx: Sender<(u64, Event)>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

impl EventSink {
    fn send(&self, session: u64, event: Event) {
        let _ = self.tx.send((session, event));
        (self.wake)();
    }
}

struct Shared {
    stopped: AtomicBool,
    stream: Mutex<Option<TcpStream>>,
    keys: Arc<Keys>,
    pairing: Mutex<PairingState>,
}

#[derive(Default)]
struct PairingState {
    /// Идентификатор телефона и его часть обмена: ждёт кода от пользователя.
    asked: Option<(String, String)>,
    /// Отправленный ответ: телефон должен его подтвердить.
    sent: Option<Reply>,
}

pub struct Client {
    pub session: u64,
    shared: Arc<Shared>,
}

impl Client {
    /// Подключается в фоне; результат придёт событием `Connected` или `Closed`.
    pub fn connect(
        session: u64,
        phone: &Phone,
        hello: Hello,
        keys: Arc<Keys>,
        pipeline: Arc<Pipeline>,
        events: EventSink,
        lang: Lang,
    ) -> Self {
        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            stream: Mutex::new(None),
            keys,
            pairing: Mutex::default(),
        });
        let (sh, addr) = (shared.clone(), phone.addr);
        thread::Builder::new()
            .name("stream".into())
            .spawn(move || {
                let err = run(session, addr, &hello, &sh, &pipeline, &events).unwrap_err();
                if !sh.stopped.load(Ordering::Acquire) {
                    events.send(session, Event::Closed(describe(&err, lang)));
                }
            })
            .expect("spawn stream thread");
        Self { session, shared }
    }

    /// Отправляет команду. Ошибку записи заметит и обработает поток чтения.
    pub fn send(&self, cmd: &Control) {
        self.shared.send(MSG_CONTROL, &to_json(cmd));
    }

    /// Код, введённый пользователем; `false` — телефон его сейчас не ждёт.
    pub fn enter_code(&self, code: &str) -> bool {
        let mut p = self.shared.pairing.lock().unwrap();
        let Some((phone, message)) = p.asked.take() else { return false };
        let Some(reply) = pairing::answer(code, &self.shared.keys.own_id(), &phone, &message) else {
            return false;
        };
        self.shared.send(MSG_AUTH, &to_json(&reply.auth));
        p.sent = Some(reply);
        true
    }
}

impl Shared {
    fn send(&self, kind: u8, json: &[u8]) {
        if let Some(s) = self.stream.lock().unwrap().as_mut() {
            if let Err(e) = write_message(s, kind, &[json]) {
                crate::log!("send: {e}");
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }

    /// Шаг сопряжения; возвращает то, о чём нужно знать пользователю.
    fn on_auth(&self, auth: Auth) -> Option<Pairing> {
        let mut p = self.pairing.lock().unwrap();
        match auth {
            Auth::Open => Some(Pairing::Open),
            Auth::Challenge { id, nonce } => {
                match self.keys.get(&id) {
                    Some(key) => {
                        let reply = pairing::prove(key, &self.keys.own_id(), &id, &nonce);
                        self.send(MSG_AUTH, &to_json(&reply.auth));
                        p.sent = Some(reply);
                    }
                    None => self.send(MSG_AUTH, &to_json(&Auth::Pair)),
                }
                None
            }
            Auth::Code { id, message, wrong } => {
                (p.asked, p.sent) = (Some((id, message)), None);
                Some(Pairing::Code { wrong })
            }
            Auth::Done { mac } => {
                let reply = p.sent.take().filter(|r| r.confirmed_by(&mac))?;
                if self.keys.get(&reply.phone) != Some(reply.key) {
                    self.keys.remember(&reply.phone, "", &reply.key);
                }
                Some(Pairing::Done)
            }
            Auth::Refused => Some(Pairing::Refused),
            // это говорит только ПК
            Auth::Proof { .. } | Auth::Pair | Auth::Answer { .. } => None,
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        if let Some(s) = self.shared.stream.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// Возвращается только с ошибкой: конец потока — тоже ошибка чтения.
fn run(
    session: u64,
    addr: std::net::SocketAddr,
    hello: &Hello,
    shared: &Shared,
    pipeline: &Pipeline,
    events: &EventSink,
) -> io::Result<std::convert::Infallible> {
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    // Телефон может исчезнуть из сети без FIN — keepalive заметит это за несколько секунд.
    let sock = SockRef::from(&stream);
    let _ = sock.set_recv_buffer_size(1 << 20);
    sock.set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(Duration::from_secs(3))
            .with_interval(Duration::from_secs(1))
            .with_retries(4),
    )?;
    write_message(&mut stream, MSG_HELLO, &[&to_json(hello)])?;
    *shared.stream.lock().unwrap() = Some(stream.try_clone()?);
    if shared.stopped.load(Ordering::Acquire) {
        let _ = stream.shutdown(Shutdown::Both);
    }
    events.send(session, Event::Connected);

    let mut reader = io::BufReader::with_capacity(1 << 18, stream);
    let mut decode_error = None;
    // телефоны версий 1.x не сообщают кодек
    let mut announced = false;
    loop {
        let (kind, payload) = read_message(&mut reader, MAX_VIDEO_LEN)?;
        let decoded = match kind {
            MSG_VIDEO => match parse_video(&payload) {
                Some((key, data)) => pipeline.on_video(session, data, key, video_pts(&payload)),
                None => Ok(()),
            },
            MSG_CONFIG => pipeline.on_config(session, &payload, announced),
            MSG_AUDIO_CONFIG => pipeline.audio.on_config(session, &payload),
            MSG_AUDIO => {
                if let Some((_, frame)) = parse_video(&payload) {
                    pipeline.on_audio(session, frame, video_pts(&payload));
                }
                Ok(())
            }
            MSG_STATUS => {
                if let Ok(st) = serde_json::from_slice::<Status>(&payload) {
                    // здесь, а не в интерфейсе: порядок относительно видео важен
                    if let Some(codec) = st.codec {
                        announced = true;
                        pipeline.set_codec(session, codec);
                    }
                    pipeline.set_stream_size(session, st.width, st.height);
                    events.send(session, Event::Status(Box::new(st)));
                }
                Ok(())
            }
            MSG_AUTH => {
                let step = serde_json::from_slice(&payload).ok().and_then(|a| shared.on_auth(a));
                if let Some(p) = step {
                    events.send(session, Event::Pairing(p));
                }
                Ok(())
            }
            MSG_ERROR => {
                let msg = serde_json::from_slice::<serde_json::Value>(&payload)
                    .ok()
                    .and_then(|v| Some(v.get("error")?.as_str()?.to_owned()));
                events.send(session, Event::Error(msg.unwrap_or_else(|| "unknown phone error".into())));
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = decoded {
            // одно сообщение, а не 30 в секунду
            if decode_error.as_ref() != Some(&e) {
                events.send(session, Event::Error(e.clone()));
                decode_error = Some(e);
            }
        }
    }
}

fn describe(e: &io::Error, lang: Lang) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        UnexpectedEof => lang.pick("Телефон закрыл соединение", "The phone closed the connection").into(),
        TimedOut => lang.pick("Телефон не отвечает", "The phone is not responding").into(),
        ConnectionRefused => {
            lang.pick("Телефон отклонил подключение", "The phone refused the connection").into()
        }
        _ => format!("{}: {e}", lang.pick("Обрыв связи", "Connection lost")),
    }
}
