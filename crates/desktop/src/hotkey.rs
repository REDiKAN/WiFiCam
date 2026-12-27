//! Глобальное сочетание клавиш для шторки. В Windows его занимает окно трея, в Linux —
//! портал GlobalShortcuts (GNOME, KDE, Hyprland). Где его нет, сочетание можно назначить
//! в настройках рабочего стола на команду `wificam --shutter`.

use crate::engine::Action;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Off,
    /// Система спрашивает пользователя.
    #[cfg_attr(windows, allow(dead_code))]
    Waiting,
    /// Работает; сочетание, как его называет система.
    Active(String),
    /// Занято или не поддерживается.
    Unavailable,
    /// Пользователь отказался; больше не спрашивать, пока он сам не попросит.
    #[cfg_attr(windows, allow(dead_code))]
    Declined,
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
            Some(name) => State::Active(name.into()),
            None => State::Unavailable,
        };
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
                // возвращается только с ошибкой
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
    use super::{Actions, State};
    use crate::engine::Action;
    use std::collections::HashMap;
    use std::convert::Infallible;
    use std::sync::Mutex;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const NAME: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const SHORTCUT: &str = "shutter";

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
            let shortcut = Options::from([
                ("description", Value::from("WiFiCam: шторка / shutter")),
                ("preferred_trigger", Value::from("CTRL+ALT+s")),
            ]);
            let options = Options::from([("handle_token", token)]);
            portal.call("BindShortcuts", &(&session, vec![(SHORTCUT, shortcut)], "", options))
        })?;
        let trigger = bound
            .get("shortcuts")
            .and_then(|v| Vec::<(String, Results)>::try_from(v.try_clone().ok()?).ok())
            .and_then(|list| {
                String::try_from(list.first()?.1.get("trigger_description")?.try_clone().ok()?).ok()
            });
        *state.lock().unwrap() = State::Active(trigger.unwrap_or_default());

        for signal in activated.by_ref() {
            let (_, id): (OwnedObjectPath, String) =
                match signal.body().deserialize::<(OwnedObjectPath, String, u64, Results)>() {
                    Ok(b) => (b.0, b.1),
                    Err(_) => continue,
                };
            if id == SHORTCUT {
                act(Action::Shutter);
            }
        }
        Err(zbus::Error::InvalidReply)
    }
}
