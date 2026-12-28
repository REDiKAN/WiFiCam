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
use wificam_core::secure::{self, Cipher, PasswordClient};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Телефон отвечает на пароль не сразу: он считает ключ.
const PASSWORD_TIMEOUT: Duration = Duration::from_secs(10);

pub enum Event {
    Connected,
    Status(Box<Status>),
    Pairing(Pairing),
    /// Телефону версии 1.6–1.7 нужен пароль; `wrong` — отправленный не подошёл. Соединения больше нет.
    Password {
        wrong: bool,
    },
    /// Пароль для телефона есть, а на самом телефоне его нет. Соединения больше нет.
    NoPassword,
    /// Приложение на телефоне не умеет шифровать (ранние сборки 2.0). Соединения больше нет.
    Outdated,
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
    /// Нужен пароль, заданный на телефоне с версией 1.6–1.7.
    Password {
        wrong: bool,
    },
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
    out: Mutex<Out>,
    encrypted: AtomicBool,
    keys: Arc<Keys>,
    pairing: Mutex<PairingState>,
}

/// Исходящая часть соединения.
#[derive(Default)]
struct Out {
    stream: Option<TcpStream>,
    cipher: Option<Cipher>,
    /// Телефон принял ПК, и уже известно, шифруется ли соединение. Команды до этого ждут в `queue`.
    ready: bool,
    queue: Vec<Vec<u8>>,
}

impl Out {
    fn write(&mut self, kind: u8, json: &[u8]) {
        let Some(s) = &mut self.stream else { return };
        if let Err(e) = secure::write(s, self.cipher.as_mut(), kind, &[json]) {
            crate::log!("send: {e}");
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn open(&mut self, cipher: Option<Cipher>) {
        self.cipher = cipher;
        self.ready = true;
        for json in std::mem::take(&mut self.queue) {
            self.write(MSG_CONTROL, &json);
        }
    }
}

#[derive(Default)]
struct PairingState {
    /// Идентификатор телефона и его часть обмена: ждёт кода от пользователя.
    asked: Option<(String, String)>,
    /// Отправленный ответ: телефон должен его подтвердить.
    sent: Option<Reply>,
    /// Телефон начал сопряжение: до его конца ничего другого от него не принимается.
    started: bool,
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
        password: Option<String>,
        keys: Arc<Keys>,
        pipeline: Arc<Pipeline>,
        events: EventSink,
        lang: Lang,
    ) -> Self {
        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            out: Mutex::default(),
            encrypted: AtomicBool::new(false),
            keys,
            pairing: Mutex::default(),
        });
        let (sh, addr) = (shared.clone(), phone.addr);
        thread::Builder::new()
            .name("stream".into())
            .spawn(move || {
                let end =
                    run(session, addr, &hello, password.as_deref(), &sh, &pipeline, &events).unwrap_err();
                if !sh.stopped.load(Ordering::Acquire) {
                    events.send(
                        session,
                        match end {
                            End::Lost(e) => Event::Closed(describe(&e, lang)),
                            End::Password { wrong } => Event::Password { wrong },
                            End::NoPassword => Event::NoPassword,
                            End::Outdated => Event::Outdated,
                        },
                    );
                }
            })
            .expect("spawn stream thread");
        Self { session, shared }
    }

    /// Отправляет команду. Ошибку записи заметит и обработает поток чтения.
    pub fn send(&self, cmd: &Control) {
        let mut out = self.shared.out.lock().unwrap();
        if out.ready {
            out.write(MSG_CONTROL, &to_json(cmd));
        } else {
            out.queue.push(to_json(cmd));
        }
    }

    /// Соединение зашифровано.
    pub fn encrypted(&self) -> bool {
        self.shared.encrypted.load(Ordering::Acquire)
    }

    /// Код, введённый пользователем; `false` — телефон его сейчас не ждёт.
    pub fn enter_code(&self, code: &str) -> bool {
        let mut p = self.shared.pairing.lock().unwrap();
        let Some((phone, message)) = p.asked.take() else { return false };
        let Some(reply) = pairing::answer(code, &self.shared.keys.own_id(), &phone, &message) else {
            return false;
        };
        self.shared.send_auth(&reply.auth);
        p.sent = Some(reply);
        true
    }
}

impl Shared {
    fn send_auth(&self, auth: &Auth) {
        self.out.lock().unwrap().write(MSG_AUTH, &to_json(auth));
    }

    /// Шаг сопряжения; возвращает то, о чём нужно знать пользователю. В `receive` попадает шифр, если
    /// дальше телефон шифрует.
    fn on_auth(&self, auth: Auth, receive: &mut Option<Cipher>) -> Option<Pairing> {
        let mut p = self.pairing.lock().unwrap();
        p.started = true;
        match auth {
            Auth::Open => Some(Pairing::Open),
            Auth::Challenge { id, nonce } => {
                match self.keys.get(&id) {
                    Some(key) => {
                        let reply = pairing::prove(key, &self.keys.own_id(), &id, &nonce);
                        self.send_auth(&reply.auth);
                        p.sent = Some(reply);
                    }
                    None => self.send_auth(&Auth::Pair),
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
                p.started = false;
                self.encrypted.store(true, Ordering::Release);
                *receive = Some(reply.ciphers.receive);
                self.out.lock().unwrap().open(Some(reply.ciphers.send));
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
        if let Some(s) = self.shared.out.lock().unwrap().stream.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// Почему соединение закончилось.
enum End {
    Lost(io::Error),
    Password { wrong: bool },
    NoPassword,
    Outdated,
}

impl From<io::Error> for End {
    fn from(e: io::Error) -> Self {
        Self::Lost(e)
    }
}

fn error_text(payload: &[u8]) -> Option<String> {
    Some(serde_json::from_slice::<serde_json::Value>(payload).ok()?.get("error")?.as_str()?.to_owned())
}

/// Версии 1.6–1.7 сообщают о пароле только текстом. Вместо остальных отказов они шлют другие тексты,
/// в которых пароль не упоминается.
fn about_password(payload: &[u8]) -> bool {
    error_text(payload).is_some_and(|e| e.to_lowercase().contains("пароль"))
}

/// Ранние сборки 2.0 после сопряжения продолжали без шифрования. Соединяться так нельзя, но можно
/// объяснить, в чём дело.
fn is_plain_status(kind: u8, payload: &[u8]) -> bool {
    kind == MSG_STATUS && serde_json::from_slice::<Status>(payload).is_ok_and(|s| !s.state.is_empty())
}

/// Проверяет пароль вместе с телефоном версии 1.6–1.7 и включает шифрование.
fn enter_password(stream: &mut TcpStream, password: &str, shared: &Shared) -> Result<Cipher, End> {
    stream.set_read_timeout(Some(PASSWORD_TIMEOUT))?;
    let client = PasswordClient::new(password);
    write_message(stream, MSG_AUTH_INIT, &[&client.init()])?;
    let (kind, payload) = read_message(stream, MAX_CONTROL_LEN)?;
    match kind {
        MSG_AUTH_CHALLENGE => {}
        MSG_ERROR if about_password(&payload) => return Err(End::NoPassword),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "AUTH_CHALLENGE expected").into()),
    }
    let Some((finish, ciphers)) = client.finish(&payload)? else {
        return Err(End::Password { wrong: true });
    };
    write_message(stream, MSG_AUTH_FINISH, &[&finish])?;
    stream.set_read_timeout(None)?;
    shared.out.lock().unwrap().cipher = Some(ciphers.send);
    shared.encrypted.store(true, Ordering::Release);
    Ok(ciphers.receive)
}

/// Возвращается только с ошибкой: конец потока — тоже ошибка чтения.
fn run(
    session: u64,
    addr: std::net::SocketAddr,
    hello: &Hello,
    password: Option<&str>,
    shared: &Shared,
    pipeline: &Pipeline,
    events: &EventSink,
) -> Result<std::convert::Infallible, End> {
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
    // с этого места соединение можно прервать из другого потока
    shared.out.lock().unwrap().stream = Some(stream.try_clone()?);
    if shared.stopped.load(Ordering::Acquire) {
        let _ = stream.shutdown(Shutdown::Both);
    }
    let mut cipher = match password {
        Some(p) => Some(enter_password(&mut stream, p, shared)?),
        None => None,
    };
    {
        let mut out = shared.out.lock().unwrap();
        out.write(MSG_HELLO, &to_json(hello));
        if cipher.is_some() {
            let send = out.cipher.take();
            out.open(send);
        }
    }
    events.send(session, Event::Connected);

    let mut reader = io::BufReader::with_capacity(1 << 18, stream);
    let mut decode_error = None;
    // телефоны версий 1.x не сообщают кодек
    let mut announced = false;
    // уже пришло хотя бы одно зашифрованное сообщение
    let mut proven = password.is_some();
    loop {
        let (kind, payload) = read_message(&mut reader, MAX_VIDEO_LEN)?;
        let payload = match cipher.as_mut() {
            Some(_) if !proven && is_plain_status(kind, &payload) => return Err(End::Outdated),
            Some(c) => {
                let payload = c.open(kind, payload)?;
                proven = true;
                payload
            }
            None => payload,
        };
        if cipher.is_none() && !matches!(kind, MSG_AUTH | MSG_ERROR) {
            // телефон без сопряжения (1.x) или тот, кто выдаёт себя за сопряжённый
            if shared.pairing.lock().unwrap().started {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
            }
            let mut out = shared.out.lock().unwrap();
            if !out.ready {
                out.open(None);
            }
        }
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
                let step = match serde_json::from_slice(&payload) {
                    // сопряжение уже закончено или вместо него был пароль
                    Ok(auth) if cipher.is_none() => shared.on_auth(auth, &mut cipher),
                    _ => None,
                };
                if let Some(p) = step {
                    events.send(session, Event::Pairing(p));
                }
                Ok(())
            }
            MSG_ERROR
                if password.is_none() && !shared.out.lock().unwrap().ready && about_password(&payload) =>
            {
                return Err(End::Password { wrong: false });
            }
            MSG_ERROR => {
                let msg = error_text(&payload);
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
        PermissionDenied => lang
            .pick(
                "Не удалось расшифровать данные телефона. Обновите WiFiCam на телефоне и компьютере",
                "Could not decrypt the phone's data. Update WiFiCam on the phone and the computer",
            )
            .into(),
        TimedOut | WouldBlock => lang.pick("Телефон не отвечает", "The phone is not responding").into(),
        ConnectionRefused => {
            lang.pick("Телефон отклонил подключение", "The phone refused the connection").into()
        }
        _ => format!("{}: {e}", lang.pick("Обрыв связи", "Connection lost")),
    }
}
