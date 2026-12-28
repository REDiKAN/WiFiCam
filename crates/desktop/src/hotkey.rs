//! Глобальные сочетания клавиш: шторка, второй телефон, смена камеры. В Windows их занимает окно трея,
//! в Hyprland — он сам по просьбе программы, в остальном Linux — портал GlobalShortcuts (GNOME, KDE).
//! Где его нет, клавиши можно назначить в настройках рабочего стола на команды `wificam --shutter`,
//! `--switch` и `--camera`.

use crate::engine::Action;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Off,
    /// Система спрашивает пользователя.
    #[cfg_attr(windows, allow(dead_code))]
    Waiting,
    /// Работают. Пустое название — неизвестно или занято другой программой.
    Active(Keys),
    /// Занято или не поддерживается.
    Unavailable,
    /// Пользователь отказался; больше не спрашивать, пока он сам не попросит.
    #[cfg_attr(windows, allow(dead_code))]
    Declined,
}

/// Сочетания, как их называет система.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    pub shutter: String,
    pub switch: String,
    pub camera: String,
}

type Actions = Arc<dyn Fn(Action) + Send + Sync>;

#[derive(Default)]
pub struct Hotkey {
    state: Arc<Mutex<State>>,
}

impl Hotkey {
    /// `true` один раз после отказа пользователя.
    pub fn take_declined(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        let declined = *s == State::Declined;
        if declined {
            *s = State::Off;
        }
        declined
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    #[cfg(windows)]
    pub fn enable(&self, _: Actions) {
        *self.state.lock().unwrap() = match crate::tray::register_hotkey() {
            Some(keys) => State::Active(keys),
            None => State::Unavailable,
        };
    }

    /// Программа завершается. В Windows и портале клавиши освобождаются сами.
    pub fn release(&self) {
        #[cfg(target_os = "linux")]
        if matches!(self.state(), State::Active(_)) {
            hyprland::release();
        }
    }

    #[cfg(target_os = "linux")]
    pub fn enable(&self, act: Actions) {
        let shared = self.state.clone();
        {
            let mut s = shared.lock().unwrap();
            if matches!(*s, State::Waiting | State::Active(_)) {
                return;
            }
            *s = State::Waiting;
        }
        std::thread::Builder::new()
            .name("hotkey".into())
            .spawn(move || {
                // оба возвращаются только с ошибкой
                let Err(error) = hyprland::listen(&shared);
                crate::log!("hyprland shortcuts: {error}");
                let error = portal::listen(&shared, &act).unwrap_err();
                crate::log!("global shortcut: {error}");
                let declined = matches!(error, zbus::Error::Failure(_));
                *shared.lock().unwrap() = if declined { State::Declined } else { State::Unavailable };
            })
            .expect("spawn hotkey thread");
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use super::{Actions, Keys, State};
    use crate::engine::Action;
    use std::collections::HashMap;
    use std::convert::Infallible;
    use std::sync::Mutex;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const NAME: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const SHUTTER: &str = "shutter";
    const SWITCH: &str = "switch";
    const CAMERA: &str = "camera";

    type Options<'a> = HashMap<&'a str, Value<'a>>;
    type Results = HashMap<String, OwnedValue>;

    /// Вызов портала: ответ приходит отдельным сигналом.
    fn request(
        c: &Connection,
        token: &str,
        call: impl FnOnce(Value<'static>) -> zbus::Result<OwnedObjectPath>,
    ) -> zbus::Result<Results> {
        let sender = c.unique_name().map(|n| n[1..].replace('.', "_")).unwrap_or_default();
        let path = format!("{PATH}/request/{sender}/{token}");
        // подписка раньше вызова, иначе ответ можно пропустить
        let request = Proxy::new(c, NAME, path, "org.freedesktop.portal.Request")?;
        let mut answers = request.receive_signal("Response")?;
        call(Value::from(token.to_owned()))?;
        let answer = answers.next().ok_or(zbus::Error::InvalidReply)?;
        let (code, results): (u32, Results) = answer.body().deserialize()?;
        if code == 0 {
            Ok(results)
        } else {
            Err(zbus::Error::Failure("declined".into()))
        }
    }

    pub fn listen(state: &Mutex<State>, act: &Actions) -> zbus::Result<Infallible> {
        let c = Connection::session()?;
        // без имени портал не сможет запомнить выбор; старые порталы этого не умеют
        let _ = c.call_method(
            Some(NAME),
            PATH,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &("wificam", Options::new()),
        );
        let portal = Proxy::new(&c, NAME, PATH, "org.freedesktop.portal.GlobalShortcuts")?;
        let created = request(&c, "wificam_session", |token| {
            let options = Options::from([
                ("handle_token", token),
                ("session_handle_token", Value::from("wificam_shortcuts")),
            ]);
            portal.call("CreateSession", &(options,))
        })?;
        let session: String = created
            .get("session_handle")
            .and_then(|v| v.try_clone().ok()?.try_into().ok())
            .ok_or(zbus::Error::InvalidReply)?;
        let session = OwnedObjectPath::try_from(session)?;

        let mut activated = portal.receive_signal("Activated")?;
        let bound = request(&c, "wificam_bind", |token| {
            let shortcut = |text: &'static str, trigger: &'static str| {
                Options::from([
                    ("description", Value::from(text)),
                    ("preferred_trigger", Value::from(trigger)),
                ])
            };
            let shortcuts = vec![
                (SHUTTER, shortcut("WiFiCam: шторка / shutter", "CTRL+ALT+s")),
                (SWITCH, shortcut("WiFiCam: второй телефон / switch phone", "CTRL+ALT+w")),
                (CAMERA, shortcut("WiFiCam: сменить камеру / flip camera", "CTRL+ALT+f")),
            ];
            let options = Options::from([("handle_token", token)]);
            portal.call("BindShortcuts", &(&session, shortcuts, "", options))
        })?;
        let list = bound
            .get("shortcuts")
            .and_then(|v| Vec::<(String, Results)>::try_from(v.try_clone().ok()?).ok())
            .unwrap_or_default();
        let trigger = |id: &str| {
            let (_, about) = list.iter().find(|(name, _)| name == id)?;
            String::try_from(about.get("trigger_description")?.try_clone().ok()?).ok()
        };
        *state.lock().unwrap() = State::Active(Keys {
            shutter: trigger(SHUTTER).unwrap_or_default(),
            switch: trigger(SWITCH).unwrap_or_default(),
            camera: trigger(CAMERA).unwrap_or_default(),
        });

        for signal in activated.by_ref() {
            let (_, id): (OwnedObjectPath, String) =
                match signal.body().deserialize::<(OwnedObjectPath, String, u64, Results)>() {
                    Ok(b) => (b.0, b.1),
                    Err(_) => continue,
                };
            match id.as_str() {
                SHUTTER => act(Action::Shutter),
                SWITCH => act(Action::Switch),
                CAMERA => act(Action::Camera),
                _ => {}
            }
        }
        Err(zbus::Error::InvalidReply)
    }
}

/// Hyprland назначает клавиши по запросу через свой сокет; файл настроек пользователя не меняется.
#[cfg(target_os = "linux")]
mod hyprland {
    use super::{Keys, State};
    use std::convert::Infallible;
    use std::io::{BufRead, BufReader, Error, ErrorKind, Read, Result, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Duration;

    /// Буква и параметр запуска; порядок как в `Keys`.
    const SHORTCUTS: [(char, &str); 3] = [('S', "--shutter"), ('W', "--switch"), ('F', "--camera")];
    const CTRL_ALT: u64 = 4 | 8;
    /// По описанию узнаём свои клавиши, в том числе оставшиеся после сбоя.
    const MARK: &str = "WiFiCam ";

    fn dir() -> Option<PathBuf> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
        Some(Path::new(&runtime).join("hypr").join(std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?))
    }

    fn ask(dir: &Path, request: &str) -> Result<String> {
        let mut s = UnixStream::connect(dir.join(".socket.sock"))?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        s.write_all(request.as_bytes())?;
        let mut reply = String::new();
        s.read_to_string(&mut reply)?;
        Ok(reply)
    }

    fn eval(dir: &Path, code: &str) -> Result<()> {
        match ask(dir, &format!("eval {code}"))?.trim() {
            "ok" => Ok(()),
            error => Err(Error::other(error.to_owned())),
        }
    }

    /// Чья клавиша: `None` — свободна, иначе — наша ли она.
    pub(super) fn owner(binds: &str, letter: char) -> Option<bool> {
        let binds: Vec<serde_json::Value> = serde_json::from_str(binds).ok()?;
        let mut same = binds
            .iter()
            .filter(|b| b["modmask"].as_u64() == Some(CTRL_ALT))
            .filter(|b| b["key"].as_str().is_some_and(|k| k.eq_ignore_ascii_case(&letter.to_string())))
            .map(|b| b["description"].as_str().is_some_and(|d| d.starts_with(MARK)))
            .peekable();
        same.peek()?;
        Some(same.all(|ours| ours))
    }

    pub(super) fn bind_code(letter: char, exe: &str, flag: &str) -> String {
        // сначала для оболочки, потом для строки Lua
        let command = format!("'{}' {flag}", exe.replace('\'', r"'\''"));
        let command = command.replace('\\', r"\\").replace('"', "\\\"").replace('\n', "\\n");
        format!(
            "hl.bind(\"CTRL + ALT + {letter}\", hl.dsp.exec_cmd(\"{command}\"), {{ description = \"{MARK}{flag}\" }})"
        )
    }

    fn unbind(dir: &Path, letter: char) -> Result<()> {
        eval(dir, &format!("hl.unbind(\"CTRL + ALT + {letter}\")"))
    }

    fn bind_all(dir: &Path, exe: &str) -> Result<Keys> {
        let binds = ask(dir, "j/binds")?;
        let mut names = [const { String::new() }; 3];
        for (name, (letter, flag)) in names.iter_mut().zip(SHORTCUTS) {
            match owner(&binds, letter) {
                // клавишу занял пользователь
                Some(false) => continue,
                Some(true) => unbind(dir, letter)?,
                None => {}
            }
            eval(dir, &bind_code(letter, exe, flag))?;
            *name = format!("Ctrl+Alt+{letter}");
        }
        let [shutter, switch, camera] = names;
        Ok(Keys { shutter, switch, camera })
    }

    pub fn listen(state: &Mutex<State>) -> Result<Infallible> {
        let dir = dir().ok_or_else(|| Error::new(ErrorKind::NotFound, "not running"))?;
        // путь запоминается сразу: после обновления файл программы уже другой
        let exe = std::env::current_exe()?;
        let exe = exe.to_str().ok_or(ErrorKind::InvalidData)?;
        // подписка раньше назначения, чтобы не пропустить перезагрузку настроек
        let events = BufReader::new(UnixStream::connect(dir.join(".socket2.sock"))?);
        *state.lock().unwrap() = State::Active(bind_all(&dir, exe)?);
        for event in events.split(b'\n') {
            // перезагрузка настроек стирает назначенное программами
            if event?.starts_with(b"configreloaded>>") {
                *state.lock().unwrap() = State::Active(bind_all(&dir, exe)?);
            }
        }
        Err(ErrorKind::UnexpectedEof.into())
    }

    pub fn release() {
        let Some(dir) = dir() else { return };
        let Ok(binds) = ask(&dir, "j/binds") else { return };
        for (letter, _) in SHORTCUTS {
            if owner(&binds, letter) == Some(true) {
                let _ = unbind(&dir, letter);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::hyprland::{self, bind_code, owner};
    use super::State;

    #[test]
    #[ignore = "нужен запущенный Hyprland; на секунду занимает Ctrl+Alt+S, W и F"]
    fn live_hyprland() {
        let state = std::sync::Arc::new(std::sync::Mutex::new(State::Off));
        let s = state.clone();
        std::thread::spawn(move || println!("{:?}", hyprland::listen(&s)));
        std::thread::sleep(std::time::Duration::from_secs(1));
        println!("{:?}", state.lock().unwrap());
        let binds = || std::process::Command::new("hyprctl").args(["binds", "-j"]).output().unwrap().stdout;
        let owners = || ['S', 'W', 'F'].map(|k| owner(&String::from_utf8(binds()).unwrap(), k));
        assert_eq!(owners(), [Some(true); 3]);
        hyprland::release();
        assert_eq!(owners(), [None; 3]);
    }

    #[test]
    fn hyprland_keys() {
        let binds = r#"[{"modmask":64,"key":"F","description":""},
            {"modmask":12,"key":"s","description":""},
            {"modmask":12,"key":"W","description":"WiFiCam --switch"}]"#;
        assert_eq!(['F', 'S', 'W'].map(|k| owner(binds, k)), [None, Some(false), Some(true)]);
        assert_eq!(
            bind_code('F', r#"/a b/it's "x""#, "--camera"),
            r#"hl.bind("CTRL + ALT + F", hl.dsp.exec_cmd("'/a b/it'\\''s \"x\"' --camera"), { description = "WiFiCam --camera" })"#
        );
    }
}
