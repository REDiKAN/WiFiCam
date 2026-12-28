use super::{icon_with, State, ICON_SIZE};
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
        // ARGB32, старший байт первым
        let data =
            icon_with(self.state.badge).chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
        vec![ksni::Icon { width: size, height: size, data }]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "WiFiCam".into(),
            description: self.state.status.clone(),
            ..Default::default()
        }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.act)(Action::Open);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let l = self.state.lang;
        let item_if = |enabled: bool, label: &str, action: Action| -> MenuItem<Self> {
            StandardItem {
                label: label.into(),
                enabled,
                activate: Box::new(move |t: &mut Self| (t.act)(action.clone())),
                ..Default::default()
            }
            .into()
        };
        let item = |label: &str, action: Action| item_if(true, label, action);
        let check = |label: &str, checked: bool, action: Action| -> MenuItem<Self> {
            CheckmarkItem {
                label: label.into(),
                checked,
                activate: Box::new(move |t: &mut Self| (t.act)(action.clone())),
                ..Default::default()
            }
            .into()
        };
        let mut items = vec![
            item(l.pick("Открыть WiFiCam", "Open WiFiCam"), Action::Open),
            MenuItem::Separator,
            check(l.pick("Шторка", "Shutter"), self.state.shutter, Action::Shutter),
            check(l.pick("Зеркало", "Mirror"), self.state.mirror, Action::Mirror),
            item_if(self.state.recording || self.state.can_record, self.state.record_label(), Action::Record),
            item(l.pick("Снимок в буфер обмена", "Copy a snapshot"), Action::Snapshot),
            item(l.pick("Настройки…", "Settings…"), Action::OpenSettings),
            MenuItem::Separator,
            item(l.pick("Выход", "Quit"), Action::Quit),
        ];
        if let Some(label) = self.state.switch_label() {
            items.insert(2, item_if(self.state.can_switch, &label, Action::Switch));
        }
        items
    }
}

pub struct Tray {
    handle: Handle<Item>,
    state: State,
}

impl Tray {
    /// Панель может запуститься позже программы: значок появится вместе с ней.
    pub fn start(act: Actions, state: State) -> Option<Self> {
        match (Item { act, state: state.clone() }).assume_sni_available(true).spawn() {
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
