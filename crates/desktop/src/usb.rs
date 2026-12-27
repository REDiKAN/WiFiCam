//! Подключение по USB: `adb forward` пробрасывает порт телефона на этот компьютер.

use crate::discovery::Phone;
use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wificam_core::proto::VIDEO_PORT;

const POLL: Duration = Duration::from_millis(200);
const POLLS_PER_SCAN: u32 = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Searching,
    NoAdb,
    NoPhone,
    /// Телефон ждёт ответа на вопрос об отладке.
    Unauthorized,
    Ready,
}

#[derive(Default)]
struct Shared {
    enabled: AtomicBool,
    stop: AtomicBool,
    found: Mutex<(State, Vec<Phone>)>,
}

/// Поиск идёт, только когда пользователь его включил: adb запускает собственную службу.
pub struct Usb(Arc<Shared>);

impl Usb {
    pub fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        std::thread::Builder::new().name("usb".into()).spawn(move || run(&s)).expect("spawn usb thread");
        Self(shared)
    }

    pub fn set_enabled(&self, on: bool) {
        self.0.enabled.store(on, Ordering::Relaxed);
    }

    pub fn state(&self) -> State {
        self.0.found.lock().unwrap().0
    }

    pub fn phones(&self) -> Vec<Phone> {
        self.0.found.lock().unwrap().1.clone()
    }
}

impl Drop for Usb {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

fn run(shared: &Shared) {
    let mut wait = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        if !shared.enabled.load(Ordering::Relaxed) {
            *shared.found.lock().unwrap() = Default::default();
            wait = 0;
        } else if wait == 0 {
            let found = scan();
            *shared.found.lock().unwrap() = found;
            wait = POLLS_PER_SCAN;
        } else {
            wait -= 1;
        }
        std::thread::sleep(POLL);
    }
}

fn scan() -> (State, Vec<Phone>) {
    let Some(devices) = adb(&["devices", "-l"]) else { return (State::NoAdb, Vec::new()) };
    let (ready, unauthorized) = parse_devices(&devices);
    if ready.is_empty() {
        return (if unauthorized { State::Unauthorized } else { State::NoPhone }, Vec::new());
    }
    let forwards = adb(&["forward", "--list"]).unwrap_or_default();
    let phones: Vec<Phone> = ready
        .into_iter()
        .filter_map(|(serial, model)| {
            let port = find_forward(&forwards, &serial).or_else(|| {
                let target = format!("tcp:{VIDEO_PORT}");
                // порт выбирает adb: 45891 на этом компьютере может быть занят
                adb(&["-s", &serial, "forward", "tcp:0", &target])?.trim().parse().ok()
            })?;
            let addr = (Ipv4Addr::LOCALHOST, port).into();
            Some(Phone { id: format!("usb:{serial}"), name: format!("{model} (USB)"), addr })
        })
        .collect();
    (if phones.is_empty() { State::NoPhone } else { State::Ready }, phones)
}

/// Вывод команды; `None` — adb нет или он завершился с ошибкой.
fn adb(args: &[&str]) -> Option<String> {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let output = std::iter::once(PathBuf::from(name))
        .chain(sdk_dirs().into_iter().map(|d| d.join("platform-tools").join(name)))
        .find_map(|p| command(&p, args))?;
    if !output.status.success() {
        crate::log!("adb {args:?}: {}", String::from_utf8_lossy(&output.stderr).trim());
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn command(program: &std::path::Path, args: &[&str]) -> Option<Output> {
    let mut c = Command::new(program);
    c.args(args).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // без окна консоли
    c.output().ok()
}

fn sdk_dirs() -> Vec<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    let home = std::env::home_dir();
    [
        var("ANDROID_HOME"),
        var("ANDROID_SDK_ROOT"),
        var("LOCALAPPDATA").map(|d| d.join("Android/Sdk")),
        home.map(|h| h.join("Android/Sdk")),
    ]
    .into_iter()
    .flatten()
    .filter(|p| p.is_absolute())
    .collect()
}

/// Готовые устройства `(номер, модель)` и есть ли телефон, который ещё не разрешил отладку.
fn parse_devices(text: &str) -> (Vec<(String, String)>, bool) {
    let (mut ready, mut unauthorized) = (Vec::new(), false);
    let mut seen = HashSet::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(serial), Some(state)) = (words.next(), words.next()) else { continue };
        unauthorized |= state == "unauthorized";
        if state == "device" && seen.insert(serial) {
            let model = words.find_map(|w| w.strip_prefix("model:")).unwrap_or("Android");
            ready.push((serial.to_owned(), model.replace('_', " ")));
        }
    }
    (ready, unauthorized)
}

/// Порт, уже проброшенный раньше: после перезапуска программы новый не нужен.
fn find_forward(list: &str, serial: &str) -> Option<u16> {
    let target = format!("tcp:{VIDEO_PORT}");
    list.lines().find_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
        [s, local, remote] if s == serial && remote == target => local.strip_prefix("tcp:")?.parse().ok(),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_output() {
        let text = "* daemon started successfully\nList of devices attached\n\
                    1A2B  device usb:1-1 product:x model:Pixel_7_Pro device:cheetah transport_id:1\n\
                    9Z    unauthorized usb:1-2 transport_id:2\n8Y offline\n7X device\n\n";
        let (ready, unauthorized) = parse_devices(text);
        let ready: Vec<_> = ready.iter().map(|(s, m)| (s.as_str(), m.as_str())).collect();
        assert_eq!((&ready[..], unauthorized), (&[("1A2B", "Pixel 7 Pro"), ("7X", "Android")][..], true));
        assert_eq!(parse_devices("List of devices attached\n\n"), (vec![], false));
        let list = "1A2B tcp:5000 tcp:80\n7X tcp:40001 tcp:45891\n1A2B tcp:40000 tcp:45891\n";
        assert_eq!(find_forward(list, "1A2B"), Some(40000));
        assert_eq!(find_forward(list, "zz"), None);
    }
}
