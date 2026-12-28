//! Сопряжение ПК с телефоном.
//!
//! При первом подключении телефон показывает шестизначный код, который вводят на ПК. Из кода обе стороны
//! получают общий ключ по SPAKE2: подслушанный обмен не позволяет подобрать код перебором, на каждую
//! попытку нужен новый запрос к телефону. Дальше ПК доказывает знание ключа (HMAC), не передавая его.
//!
//! Из того же ключа и случайных данных обеих сторон получаются ключи, которыми после `Done` шифруется
//! всё соединение (`secure`).

use crate::proto::Hello;
use crate::secure::{Cipher, Ciphers, Key};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Значение `Hello::pairing` у ПК, который умеет сопряжение.
pub const VERSION: u32 = 1;
pub const CODE_LEN: usize = 6;
const ATTEMPTS: usize = 3;
const PROOF_TIMEOUT: Duration = Duration::from_secs(10);
/// Сколько телефон ждёт ввода кода или ответа пользователя.
const USER_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_NAME: usize = 40;

/// Сообщение AUTH; двоичные данные — в шестнадцатеричном виде.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Auth {
    /// Телефон: откройте приложение, код появится на экране.
    Open,
    /// Телефон: докажите, что знаете ключ.
    Challenge { id: String, nonce: String },
    /// ПК: доказательство.
    Proof { nonce: String, mac: String },
    /// ПК: ключа нет, нужно сопряжение.
    Pair,
    /// Телефон: код на экране; `wrong` — прошлый был неверным.
    Code { id: String, message: String, wrong: bool },
    /// ПК: код введён.
    Answer { message: String, mac: String },
    /// Телефон: доступ открыт; `mac` доказывает, что ключ знает и он.
    Done { mac: String },
    /// Телефон: доступа нет, сам ПК повторять попытки не должен.
    Refused,
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() || text.len() % 2 != 0 {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    getrandom::fill(&mut out).expect("system random generator");
    out
}

pub fn random_id() -> String {
    hex(&random::<16>())
}

/// Кто подключается и что при этом передали стороны: MAC относится только к этому обмену.
struct Exchange<'a> {
    pc: &'a str,
    phone: &'a str,
    from_phone: &'a str,
    from_pc: &'a str,
}

impl Exchange<'_> {
    fn hmac(&self, key: &Key, role: &str) -> Hmac<Sha256> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length is valid");
        for part in [role, self.pc, self.phone, self.from_phone, self.from_pc] {
            mac.update(&(part.len() as u32).to_le_bytes());
            mac.update(part.as_bytes());
        }
        mac
    }

    fn mac(&self, key: &Key, role: &str) -> String {
        hex(&self.hmac(key, role).finalize().into_bytes())
    }

    /// Шифры соединения глазами ПК.
    fn ciphers(&self, key: &Key) -> Ciphers {
        let cipher = |direction| Cipher::new(&self.hmac(key, direction).finalize().into_bytes().into());
        Ciphers { send: cipher("pc-to-phone"), receive: cipher("phone-to-pc") }
    }

    fn verify(&self, key: &Key, role: &str, mac: &str) -> bool {
        unhex(mac).is_some_and(|m| self.hmac(key, role).verify_slice(&m).is_ok())
    }
}

fn finish(state: Spake2<Ed25519Group>, message: &str) -> Option<Key> {
    let shared = state.finish(&unhex(message)?).ok()?;
    Some(Sha256::new().chain_update(b"wificam-pairing-v1").chain_update(shared).finalize().into())
}

fn identities(phone: &str, pc: &str) -> (Identity, Identity) {
    (Identity::new(phone.as_bytes()), Identity::new(pc.as_bytes()))
}

// ---------------------------------------------------------------- ПК

/// Ответ ПК и то, чем телефон должен его подтвердить.
pub struct Reply {
    pub auth: Auth,
    pub key: Key,
    pub phone: String,
    /// Действуют с подтверждения.
    pub ciphers: Ciphers,
    done: String,
}

impl Reply {
    pub fn confirmed_by(&self, mac: &str) -> bool {
        self.done == mac
    }
}

/// Доказывает знание ключа.
pub fn prove(key: Key, pc: &str, phone: &str, challenge: &str) -> Reply {
    let nonce = random_id();
    let e = Exchange { pc, phone, from_phone: challenge, from_pc: &nonce };
    let (mac, done) = (e.mac(&key, "pc"), e.mac(&key, "phone"));
    let ciphers = e.ciphers(&key);
    Reply { auth: Auth::Proof { nonce, mac }, key, phone: phone.into(), ciphers, done }
}

/// Ответ на введённый код; `None` — телефон прислал испорченные данные.
pub fn answer(code: &str, pc: &str, phone: &str, message: &str) -> Option<Reply> {
    let (a, b) = identities(phone, pc);
    let (state, ours) = Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &a, &b);
    let ours = hex(&ours);
    let key = finish(state, message)?;
    let e = Exchange { pc, phone, from_phone: message, from_pc: &ours };
    let (mac, done) = (e.mac(&key, "pc"), e.mac(&key, "phone"));
    let ciphers = e.ciphers(&key);
    Some(Reply { auth: Auth::Answer { message: ours, mac }, key, phone: phone.into(), ciphers, done })
}

// ---------------------------------------------------------------- телефон

/// Что показать на экране телефона.
#[derive(Clone, Debug, PartialEq)]
pub enum Prompt {
    /// Код, который нужно ввести на ПК.
    Code { pc: String, code: String },
    /// Версия для ПК не умеет сопряжение: решает пользователь телефона.
    Allow { pc: String },
    /// Версия 1.6–1.7 для ПК подключается с паролем, но не с тем, что у телефона.
    Password { pc: String, password: String },
}

/// Соединение и экран телефона.
pub trait Host {
    /// Ждёт сообщение недолго (доли секунды); `None` — его пока нет.
    fn receive(&mut self) -> io::Result<Option<Auth>>;
    fn send(&mut self, auth: &Auth) -> io::Result<()>;
    /// `Done` отправлено: всё следующее в обе стороны шифруется.
    fn secure(&mut self, ciphers: Ciphers);
    /// Экран приложения виден: только тогда есть смысл принимать код.
    fn visible(&self) -> bool;
    fn show(&mut self, prompt: Option<Prompt>);
    /// Нажатая кнопка: разрешить или отказать.
    fn decision(&mut self) -> Option<bool>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    Granted,
    Refused,
    /// Код несколько раз ввели неверно: новых попыток какое-то время быть не должно.
    TooManyAttempts,
}

/// Имя, присланное ещё не проверенным ПК: одна короткая строка.
pub fn pc_label(name: &str, address: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    match clean.trim() {
        "" => address.into(),
        name => format!("{name} ({address})"),
    }
}

/// Решает, пускать ли ПК. `new_allowed` — можно ли сейчас сопрягать новые.
pub fn guard(
    host: &mut impl Host,
    keys: &Keys,
    phone: &str,
    hello: &Hello,
    address: &str,
    new_allowed: bool,
) -> io::Result<Access> {
    let label = pc_label(&hello.pc_name, address);
    let valid_id = (1..=64).contains(&hello.pc_id.len()) && hello.pc_id.chars().all(|c| c.is_ascii_graphic());
    let result = if hello.pairing == 0 || !valid_id {
        host.show(Some(Prompt::Allow { pc: label }));
        wait(host, USER_TIMEOUT, |_, _| None::<()>).map(|_| Access::Granted)
    } else {
        known(host, keys, phone, &hello.pc_id).and_then(|known| match known {
            true => Ok(Access::Granted),
            false if !new_allowed => Err(Stop::Refused),
            false => pair(host, keys, phone, &hello.pc_id, label),
        })
    };
    host.show(None);
    match result {
        Ok(Access::Granted) => Ok(Access::Granted),
        Ok(other) => refuse(host, hello, other),
        Err(Stop::Refused) => refuse(host, hello, Access::Refused),
        Err(Stop::Io(e)) => Err(e),
    }
}

/// Подтверждает доступ и включает шифрование.
fn admit(host: &mut impl Host, e: &Exchange, key: &Key) -> io::Result<()> {
    host.send(&Auth::Done { mac: e.mac(key, "phone") })?;
    let Ciphers { send, receive } = e.ciphers(key);
    host.secure(Ciphers { send: receive, receive: send });
    Ok(())
}

fn refuse(host: &mut impl Host, hello: &Hello, access: Access) -> io::Result<Access> {
    if hello.pairing != 0 {
        host.send(&Auth::Refused)?;
    }
    Ok(access)
}

enum Stop {
    Refused,
    Io(io::Error),
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Ждёт подходящее сообщение (`Some`) или нажатие «Разрешить» (`None`). Отказ и тайм-аут — `Stop::Refused`.
fn wait<H: Host, T>(
    host: &mut H,
    timeout: Duration,
    mut step: impl FnMut(&mut H, Option<Auth>) -> Option<T>,
) -> Result<Option<T>, Stop> {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        let message = host.receive()?;
        if let Some(t) = step(host, message) {
            return Ok(Some(t));
        }
        match host.decision() {
            Some(true) => return Ok(None),
            Some(false) => return Err(Stop::Refused),
            None => {}
        }
    }
    Err(Stop::Refused)
}

/// `true` — ПК доказал, что уже сопряжён.
fn known(host: &mut impl Host, keys: &Keys, phone: &str, pc: &str) -> Result<bool, Stop> {
    let Some(key) = keys.get(pc) else { return Ok(false) };
    let challenge = random_id();
    host.send(&Auth::Challenge { id: phone.into(), nonce: challenge.clone() })?;
    let end = Instant::now() + PROOF_TIMEOUT;
    while Instant::now() < end {
        match host.receive()? {
            Some(Auth::Proof { nonce, mac }) => {
                let e = Exchange { pc, phone, from_phone: &challenge, from_pc: &nonce };
                let ok = e.verify(&key, "pc", &mac);
                if ok {
                    admit(host, &e, &key)?;
                }
                return Ok(ok);
            }
            Some(Auth::Pair) => return Ok(false),
            _ => {}
        }
    }
    Err(Stop::Refused)
}

fn pair(host: &mut impl Host, keys: &Keys, phone: &str, pc: &str, label: String) -> Result<Access, Stop> {
    let code = format!("{:06}", u64::from_le_bytes(random()) % 1_000_000);
    host.show(Some(Prompt::Code { pc: label.clone(), code: code.clone() }));
    if !host.visible() {
        host.send(&Auth::Open)?;
        wait(host, USER_TIMEOUT, |h, _| h.visible().then_some(()))?;
    }
    let (a, b) = identities(phone, pc);
    for attempt in 0..ATTEMPTS {
        // новый обмен на каждую попытку: одно сообщение ПК проверяет ровно один код
        let (state, ours) = Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &a, &b);
        let ours = hex(&ours);
        host.send(&Auth::Code { id: phone.into(), message: ours.clone(), wrong: attempt > 0 })?;
        let got = wait(host, USER_TIMEOUT, |_, m| match m {
            Some(Auth::Answer { message, mac }) => Some((message, mac)),
            _ => None,
        })?;
        // «Разрешить» при вводе кода не бывает: нового ПК без кода не пускаем
        let Some((message, mac)) = got else { return Err(Stop::Refused) };
        let e = Exchange { pc, phone, from_phone: &ours, from_pc: &message };
        if let Some(key) = finish(state, &message).filter(|k| e.verify(k, "pc", &mac)) {
            keys.remember(pc, &label, &key);
            admit(host, &e, &key)?;
            return Ok(Access::Granted);
        }
    }
    Ok(Access::TooManyAttempts)
}

// ---------------------------------------------------------------- хранение

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Peer {
    name: String,
    key: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    /// Собственный идентификатор ПК.
    id: String,
    peers: BTreeMap<String, Peer>,
    /// ПК: пароли телефонов с версией 1.6–1.7. Пустой ключ — пароль из настроек ПК-версии 1.6–1.7.
    passwords: BTreeMap<String, String>,
    /// Телефон: пароль для ПК с версией 1.6–1.7.
    own_password: String,
}

/// Ключи сопряжённых устройств. Файл доступен только владельцу.
#[derive(Debug)]
pub struct Keys {
    path: Option<PathBuf>,
    data: Mutex<Stored>,
}

impl Keys {
    /// `None` — хранить только в памяти.
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut data: Stored = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if data.id.is_empty() {
            data.id = random_id();
        }
        Self { path, data: Mutex::new(data) }
    }

    pub fn own_id(&self) -> String {
        self.data.lock().unwrap().id.clone()
    }

    pub fn get(&self, peer: &str) -> Option<Key> {
        unhex(&self.data.lock().unwrap().peers.get(peer)?.key)?.try_into().ok()
    }

    /// Пароль телефона с версией 1.6–1.7.
    pub fn password(&self, phone: &str) -> Option<String> {
        self.data.lock().unwrap().passwords.get(phone).cloned()
    }

    pub fn set_password(&self, phone: &str, password: Option<&str>) {
        if self.password(phone).as_deref() == password {
            return;
        }
        self.change(|d| match password {
            Some(p) => drop(d.passwords.insert(phone.into(), p.into())),
            None => drop(d.passwords.remove(phone)),
        });
    }

    /// Пароль, который телефон называет компьютерам с версией 1.6–1.7. Придумывается один раз и
    /// достаточно длинный, чтобы его не подобрали по подслушанному обмену.
    pub fn own_password(&self) -> String {
        if self.data.lock().unwrap().own_password.is_empty() {
            // без похожих друг на друга знаков; лёгкая неравномерность остатка здесь неважна
            const CHARS: &[u8] = b"abcdefghkmnpqrstuvwxyz23456789";
            let password = random::<10>().map(|b| CHARS[b as usize % CHARS.len()] as char);
            self.change(|d| d.own_password = password.iter().collect());
        }
        self.data.lock().unwrap().own_password.clone()
    }

    pub fn is_empty(&self) -> bool {
        self.data.lock().unwrap().peers.is_empty()
    }

    pub fn remember(&self, peer: &str, name: &str, key: &Key) {
        let peer_data = Peer { name: name.into(), key: hex(key) };
        self.change(|d| drop(d.peers.insert(peer.into(), peer_data)));
    }

    pub fn forget_all(&self) {
        // и пароль: компьютеры, которые его знают, тоже больше не подключатся
        self.change(|d| {
            d.peers.clear();
            d.own_password.clear();
        });
    }

    fn change(&self, f: impl FnOnce(&mut Stored)) {
        let mut data = self.data.lock().unwrap();
        f(&mut data);
        if let Some(path) = &self.path {
            // без записи сопряжение проработает до перезапуска, это не повод рвать связь
            if let Err(e) = write_private(path, &serde_json::to_vec_pretty(&*data).unwrap_or_default()) {
                eprintln!("pairing keys not saved: {e}");
            }
        }
    }
}

/// Через временный файл, чтобы сбой не оставил половину ключей.
fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&tmp)?.write_all(data)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure;
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::sync::Arc;

    struct Fake {
        rx: Receiver<Auth>,
        tx: Sender<Auth>,
        shown: Arc<Mutex<Vec<Option<Prompt>>>>,
        visible: bool,
        decision: Option<bool>,
        ciphers: Arc<Mutex<Option<Ciphers>>>,
    }

    impl Host for Fake {
        fn receive(&mut self) -> io::Result<Option<Auth>> {
            match self.rx.recv_timeout(Duration::from_millis(20)) {
                Ok(a) => Ok(Some(a)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(_) => Err(io::ErrorKind::UnexpectedEof.into()),
            }
        }
        fn send(&mut self, auth: &Auth) -> io::Result<()> {
            // через JSON, как в сети
            let json = serde_json::to_vec(auth).unwrap();
            self.tx.send(serde_json::from_slice(&json).unwrap()).map_err(|_| io::ErrorKind::BrokenPipe.into())
        }
        fn secure(&mut self, ciphers: Ciphers) {
            *self.ciphers.lock().unwrap() = Some(ciphers);
        }
        fn visible(&self) -> bool {
            self.visible
        }
        fn show(&mut self, prompt: Option<Prompt>) {
            self.shown.lock().unwrap().push(prompt);
            self.visible = true; // пользователь открыл приложение
        }
        fn decision(&mut self) -> Option<bool> {
            self.decision
        }
    }

    struct Pc {
        tx: Sender<Auth>,
        rx: Receiver<Auth>,
        shown: Arc<Mutex<Vec<Option<Prompt>>>>,
        phone: std::thread::JoinHandle<io::Result<Access>>,
        ciphers: Arc<Mutex<Option<Ciphers>>>,
    }

    impl Pc {
        fn connect(keys: &Arc<Keys>, hello: Hello, allowed: bool, decision: Option<bool>) -> Self {
            let ((tx, rx), (tx2, rx2)) = (channel(), channel());
            let shown = Arc::new(Mutex::new(Vec::new()));
            let ciphers = Arc::new(Mutex::new(None));
            let mut host =
                Fake { rx, tx: tx2, shown: shown.clone(), visible: true, decision, ciphers: ciphers.clone() };
            let keys = keys.clone();
            let phone =
                std::thread::spawn(move || guard(&mut host, &keys, "phone", &hello, "10.0.0.2", allowed));
            Self { tx, rx: rx2, shown, phone, ciphers }
        }
        /// Обе стороны получили одни и те же ключи.
        fn check_encryption(&self, mut ours: Ciphers) {
            let mut theirs = self.ciphers.lock().unwrap().take().unwrap();
            for (from, to) in [(&mut ours.send, &mut theirs.receive), (&mut theirs.send, &mut ours.receive)] {
                let mut wire = Vec::new();
                secure::write(&mut wire, Some(from), 1, &[b"text"]).unwrap();
                assert_eq!(secure::read(&mut &wire[..], Some(to), 100).unwrap(), (1, b"text".to_vec()));
            }
        }
        fn code(&self) -> String {
            match self.shown.lock().unwrap().last().unwrap() {
                Some(Prompt::Code { code, .. }) => code.clone(),
                other => panic!("{other:?}"),
            }
        }
    }

    fn hello() -> Hello {
        Hello { pairing: VERSION, pc_id: "pc".into(), pc_name: "Desk\ntop".into(), ..Hello::default() }
    }

    fn other(code: &str) -> &'static str {
        if code == "000000" {
            "000001"
        } else {
            "000000"
        }
    }

    #[test]
    fn pairs_once_then_connects_by_key() {
        let keys = Arc::new(Keys::load(None));
        let pc = Pc::connect(&keys, hello(), true, None);
        let Auth::Code { id, message, wrong: false } = pc.rx.recv().unwrap() else { panic!() };
        // опечатка: телефон даёт ещё попытку с новым обменом
        let bad = answer(other(&pc.code()), "pc", &id, &message).unwrap();
        pc.tx.send(bad.auth).unwrap();
        let Auth::Code { message: second, wrong: true, .. } = pc.rx.recv().unwrap() else { panic!() };
        assert_ne!(message, second);
        let good = answer(&pc.code(), "pc", &id, &second).unwrap();
        pc.tx.send(good.auth.clone()).unwrap();
        let Auth::Done { mac } = pc.rx.recv().unwrap() else { panic!() };
        assert!(good.confirmed_by(&mac) && !good.confirmed_by("00"));
        while pc.ciphers.lock().unwrap().is_none() {
            std::thread::yield_now();
        }
        pc.check_encryption(good.ciphers);
        assert_eq!(pc.phone.join().unwrap().unwrap(), Access::Granted);
        assert_eq!(keys.get("pc"), Some(good.key));
        let shown = pc.shown.lock().unwrap();
        assert!(matches!(&shown[0], Some(Prompt::Code { pc, .. }) if pc == "Desktop (10.0.0.2)"));
        assert_eq!(shown.last(), Some(&None));

        // в следующий раз код не нужен, даже когда новых не пускают
        let pc = Pc::connect(&keys, hello(), false, None);
        let Auth::Challenge { id, nonce } = pc.rx.recv().unwrap() else { panic!() };
        let proof = prove(good.key, "pc", &id, &nonce);
        pc.tx.send(proof.auth.clone()).unwrap();
        let Auth::Done { mac } = pc.rx.recv().unwrap() else { panic!() };
        assert!(proof.confirmed_by(&mac));
        assert_eq!(pc.phone.join().unwrap().unwrap(), Access::Granted);

        // повтор подслушанного доказательства не проходит
        let pc = Pc::connect(&keys, hello(), false, None);
        assert!(matches!(pc.rx.recv().unwrap(), Auth::Challenge { .. }));
        pc.tx.send(proof.auth).unwrap();
        assert_eq!(pc.rx.recv().unwrap(), Auth::Refused);
        assert_eq!(pc.phone.join().unwrap().unwrap(), Access::Refused);
    }

    #[test]
    fn guessing_is_limited() {
        let keys = Arc::new(Keys::load(None));
        let pc = Pc::connect(&keys, hello(), true, None);
        for _ in 0..ATTEMPTS {
            let Auth::Code { id, message, .. } = pc.rx.recv().unwrap() else { panic!() };
            pc.tx.send(answer(other(&pc.code()), "pc", &id, &message).unwrap().auth).unwrap();
        }
        assert_eq!(pc.rx.recv().unwrap(), Auth::Refused);
        assert_eq!(pc.phone.join().unwrap().unwrap(), Access::TooManyAttempts);
        assert!(keys.is_empty());
    }

    #[test]
    fn lost_key_and_garbage() {
        let keys = Arc::new(Keys::load(None));
        keys.remember("pc", "", &[7; 32]);
        // ПК потерял свой ключ — снова код; испорченный ответ считается неверным
        let pc = Pc::connect(&keys, hello(), true, None);
        assert!(matches!(pc.rx.recv().unwrap(), Auth::Challenge { .. }));
        pc.tx.send(Auth::Pair).unwrap();
        assert!(matches!(pc.rx.recv().unwrap(), Auth::Code { wrong: false, .. }));
        pc.tx.send(Auth::Answer { message: "zz".into(), mac: "é".into() }).unwrap();
        assert!(matches!(pc.rx.recv().unwrap(), Auth::Code { wrong: true, .. }));
        drop(pc.tx);
        assert!(pc.phone.join().unwrap().is_err());
        assert!(answer("123456", "pc", "phone", "00ff").is_none());
    }

    #[test]
    fn old_computers_need_a_tap() {
        for (tap, access) in [(true, Access::Granted), (false, Access::Refused)] {
            let keys = Arc::new(Keys::load(None));
            let pc = Pc::connect(&keys, Hello::default(), true, Some(tap));
            assert_eq!(pc.phone.join().unwrap().unwrap(), access);
            assert!(pc.rx.try_recv().is_err(), "старый ПК не знает этих сообщений");
            assert_eq!(pc.shown.lock().unwrap()[0], Some(Prompt::Allow { pc: "10.0.0.2".into() }));
        }
        // а новый ПК кнопкой «Разрешить» не пустить
        let pc = Pc::connect(&Arc::new(Keys::load(None)), hello(), true, Some(true));
        assert_eq!(pc.phone.join().unwrap().unwrap(), Access::Refused);
    }

    #[test]
    fn keys_survive_restart() {
        let dir = std::env::temp_dir().join(format!("wificam-keys-{}", random_id()));
        let path = dir.join("pairing.json");
        let keys = Keys::load(Some(path.clone()));
        keys.remember("phone", "Pixel", &[9; 32]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let again = Keys::load(Some(path));
        assert_eq!((again.own_id(), again.get("phone")), (keys.own_id(), Some([9; 32])));
        let password = again.own_password();
        assert!(password.len() == 10 && password == again.own_password());
        again.set_password("old", Some("1234"));
        assert_eq!(again.password("old").as_deref(), Some("1234"));
        again.set_password("old", None);
        assert_eq!(again.password("old"), None);
        again.forget_all();
        assert_ne!(password, again.own_password());
        assert!(again.is_empty() && again.get("phone").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
