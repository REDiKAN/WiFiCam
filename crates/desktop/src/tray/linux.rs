use super::{icon, State, ICON_SIZE};
use crate::engine::Action;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::MenuItem;
use std::collections::HashMap;
use std::sync::Arc;
use zbus::blocking::{fdo::DBusProxy, Connection};
use zbus::zvariant::Value;

type Actions = Arc<dyn Fn(Action) + Send + Sync>;

struct Item {
    act: Actions,
    state: State,
    icon: Vec<u8>,
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "wificam".into()
    }
    fn title(&self) -> String {
        "WiFiCam".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let size = ICON_SIZE as i32;
        vec![ksni::Icon { width: size, height: size, data: self.icon.clone() }]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "WiFiCam".into(), description: self.state.status.into(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.act)(Action::Open);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let l = self.state.lang;
        let item = |label: &str, action: Action| -> MenuItem<Self> {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |t: &mut Self| (t.act)(action.clone())),
                ..Default::default()
            }
            .into()
        };
        let check = |label: &str, checked: bool, action: Action| -> MenuItem<Self> {
            CheckmarkItem {
                label: label.into(),
                checked,
                activate: Box::new(move |t: &mut Self| (t.act)(action.clone())),
                ..Default::default()
            }
            .into()
        };
        vec![
            item(l.pick("Открыть WiFiCam", "Open WiFiCam"), Action::Open),
            MenuItem::Separator,
            check(l.pick("Шторка", "Shutter"), self.state.shutter, Action::Shutter),
            check(l.pick("Зеркало", "Mirror"), self.state.mirror, Action::Mirror),
            item(l.pick("Снимок в буфер обмена", "Copy a snapshot"), Action::Snapshot),
            item(l.pick("Настройки…", "Settings…"), Action::OpenSettings),
            MenuItem::Separator,
            item(l.pick("Выход", "Quit"), Action::Quit),
        ]
    }
}

pub struct Tray {
    handle: Handle<Item>,
    state: State,
}

impl Tray {
    /// Панель может запуститься позже программы: значок появится вместе с ней.
    pub fn start(act: Actions, state: State) -> Option<Self> {
        // ARGB32, старший байт первым
        let icon = icon().chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
        match (Item { act, state: state.clone(), icon }).assume_sni_available(true).spawn() {
            Ok(handle) => Some(Self { handle, state }),
            Err(e) => {
                crate::log!("tray: {e}");
                None
            }
        }
    }

    pub fn update(&mut self, state: State) {
        if self.state != state {
            self.state = state.clone();
            self.handle.update(|t| t.state = state);
        }
    }

    pub fn notify(&self, text: &str) {
        let result = Connection::session().and_then(|c| {
            let hints = HashMap::from([("desktop-entry", Value::from("wificam"))]);
            c.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &("WiFiCam", 0u32, "camera-web", "WiFiCam", text, Vec::<&str>::new(), hints, -1i32),
            )
        });
        if let Err(e) = result {
            crate::log!("notification: {e}");
        }
    }
}

/// Есть ли в этой среде трей. Без него закрытое окно было бы не вернуть.
pub fn available() -> bool {
    let check = || -> zbus::Result<bool> {
        let bus = DBusProxy::new(&Connection::session()?)?;
        Ok(bus.name_has_owner("org.kde.StatusNotifierWatcher".try_into()?)?)
    };
    check().unwrap_or(false)
}
