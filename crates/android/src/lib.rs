//! WiFiCam для Android: приложение целиком на Rust поверх `NativeActivity`.
#![cfg(target_os = "android")]

mod camera;
mod encoder;
mod ffi;
mod java;
mod screen;
mod server;
mod service;
mod sound;

use android_activity::input::{InputEvent, MotionAction};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
use screen::{Area, Button, Color, Line, Screen};
use server::{Config, Server, UiState};
use std::net::Ipv4Addr;
use std::time::Duration;
use wificam_core::lang::Lang;
use wificam_core::pairing::{Keys, Prompt};
use wificam_core::proto::CameraSide;

const WHITE: Color = [0xFF; 3];
const MUTED: Color = [0x8B, 0x95, 0xA7];
const HINT: Color = [0x6B, 0x76, 0x89];
const TEXT: Color = [0xDC, 0xE3, 0xEE];
const YELLOW: Color = [0xF0, 0xB4, 0x3C];
const GREEN: Color = [0x3F, 0xD1, 0x8A];
const RED: Color = [0xFF, 0x6B, 0x6B];
const BUTTON: Color = [0xB3, 0x3A, 0x3A];
const ALLOW: Color = [0x2F, 0x66, 0xDB];
const QUIET_BUTTON: Color = [0x2E, 0x36, 0x46];

#[derive(Clone, Copy, PartialEq)]
enum Permission {
    Unknown,
    Requested,
    Granted,
    Denied,
}

struct App {
    app: AndroidApp,
    lang: Lang,
    screen: Screen,
    permission: Permission,
    /// Activity видима (между Start и Stop).
    visible: bool,
    network_error: Option<String>,
    drawn: Option<UiState>,
    /// Где на экране кнопки и на какой из них начато касание.
    buttons: Vec<(Button, Area)>,
    pressed: Option<Button>,
    /// Адрес в сети Wi-Fi: его вводят на компьютере, если поиск не сработал.
    address: Option<Ipv4Addr>,
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_tag("WiFiCam").with_max_level(log::LevelFilter::Info),
    );
    let lang = Lang::from_locale(&app.config().language().unwrap_or_default());
    service::attach(Some(app.create_waker()), lang);
    let mut state = App {
        lang,
        screen: Screen::new(),
        permission: Permission::Unknown,
        visible: false,
        network_error: None,
        drawn: None,
        buttons: Vec::new(),
        pressed: None,
        address: None,
        app: app.clone(),
    };
    let mut running = true;
    while running {
        // тайм-аут нужен только экрану ожидания: адрес меняется вместе с сетью
        let waiting = state.visible && service::state().pc.is_none();
        app.poll_events(waiting.then_some(Duration::from_secs(2)), |event| {
            if let PollEvent::Main(event) = event {
                running = state.on_event(event);
            }
        });
        state.redraw_if_changed();
    }
    // сервер и камера продолжают работать, пока жива служба
    service::attach(None, lang);
}

impl App {
    /// `false` — Activity уничтожается.
    fn on_event(&mut self, event: MainEvent) -> bool {
        match event {
            MainEvent::Start => {
                self.visible = true;
                service::set_visible(true);
            }
            MainEvent::Resume { .. } => {
                service::set_focused(&self.app, false);
                self.check_permission();
            }
            MainEvent::GainedFocus => {
                service::set_focused(&self.app, true);
                self.check_permission();
            }
            MainEvent::LostFocus => service::set_focused(&self.app, false),
            MainEvent::Stop => {
                self.visible = false;
                service::set_visible(false);
                service::set_focused(&self.app, false);
                service::window_hidden();
            }
            MainEvent::Destroy => return false,
            MainEvent::InputAvailable => self.drain_input(),
            MainEvent::InitWindow { .. }
            | MainEvent::WindowResized { .. }
            | MainEvent::RedrawNeeded { .. }
            | MainEvent::ConfigChanged { .. } => self.draw(),
            _ => {}
        }
        true
    }

    /// Очередь ввода нужно вычитывать, иначе система сочтёт приложение зависшим.
    fn drain_input(&mut self) {
        let buttons = self.buttons.clone();
        let hit = |x: f32, y: f32| {
            let inside =
                |[left, top, right, bottom]: Area| (left..right).contains(&x) && (top..bottom).contains(&y);
            buttons.iter().find(|(_, area)| inside(*area)).map(|(b, _)| *b)
        };
        let pressed = &mut self.pressed;
        if let Ok(mut events) = self.app.input_events_iter() {
            while events.next(|e| match e {
                InputEvent::MotionEvent(m) => {
                    let p = m.pointer_at_index(0);
                    let target = hit(p.x(), p.y());
                    match m.action() {
                        MotionAction::Down => *pressed = target,
                        MotionAction::Up => match pressed.take().filter(|b| target == Some(*b)) {
                            Some(Button::Disconnect) => service::disconnect_pc(),
                            Some(Button::Allow) => service::answer(true),
                            Some(Button::Deny) => service::answer(false),
                            Some(Button::Forget) => service::forget_computers(),
                            None => {}
                        },
                        MotionAction::Cancel | MotionAction::PointerDown => *pressed = None,
                        _ => {}
                    }
                    InputStatus::Handled
                }
                _ => InputStatus::Unhandled, // «Назад» обрабатывает система
            }) {}
        }
    }

    fn check_permission(&mut self) {
        let camera = java::has_permission(&self.app, java::CAMERA);
        // микрофон необязателен, но после обновления с прежней версии его ещё не спрашивали
        let ask =
            self.permission == Permission::Unknown && !java::has_permission(&self.app, java::MICROPHONE);
        if camera && !ask {
            self.permission = Permission::Granted;
            self.start_server();
        } else {
            match self.permission {
                Permission::Unknown => {
                    self.permission = Permission::Requested;
                    java::request_permissions(&self.app);
                }
                // фокус вернулся после диалога, а разрешения нет
                _ => self.permission = Permission::Denied,
            }
        }
        self.draw();
    }

    fn start_server(&mut self) {
        if !self.visible {
            return;
        }
        if service::running() {
            java::start_service(&self.app); // микрофон могли разрешить только что
            service::set_visible(true);
            return;
        }
        let name = java::device_name(&self.app);
        let config = Config {
            id: java::device_id(&self.app).unwrap_or_else(|| format!("android-{name}")),
            name,
            sdk: AndroidApp::sdk_version(),
            lang: self.lang,
            encoders: java::encoders(&self.app),
            keys: Keys::load(self.app.internal_data_path().map(|d| d.join("pairing.json"))),
            visible: service::visible,
            display_degrees: Box::new(service::display_degrees),
            on_state: Box::new(service::set_state),
        };
        match Server::start(config) {
            Ok(s) => {
                service::keep(&self.app, s);
                self.network_error = None;
            }
            Err(e) => {
                log::error!("server: {e}");
                self.network_error = Some(format!("{}: {e}", self.lang.pick("Ошибка сети", "Network error")));
            }
        }
    }

    fn redraw_if_changed(&mut self) {
        let ui = service::state();
        let moved = self.visible && ui.pc.is_none() && self.address != wifi_address();
        if moved || self.drawn.as_ref() != Some(&ui) {
            self.draw();
        }
    }

    fn draw(&mut self) {
        let Some(window) = self.app.native_window() else { return };
        let ui = service::state();
        self.address = wifi_address();
        let scale = self.app.config().density().unwrap_or(160) as f32 / 160.0;
        self.buttons = self.screen.draw(&window, scale, &self.lines(&ui)).unwrap_or_else(|e| {
            log::warn!("draw: {e}");
            Vec::new()
        });
        self.drawn = Some(ui);
    }

    fn lines(&self, ui: &UiState) -> Vec<Line> {
        let l = self.lang;
        let (status, color, details) = self.describe(ui);
        let line = |text: &str, size, color, gap, bold| Line {
            text: text.into(),
            size,
            color,
            gap,
            bold,
            button: None,
        };
        let button = |b, text: &str, color| Line { button: Some(b), ..line(text, 16.0, color, 16.0, true) };
        if let (Permission::Granted, Some(prompt)) = (self.permission, &ui.prompt) {
            let deny = button(Button::Deny, l.pick("Отказать", "Deny"), QUIET_BUTTON);
            return match prompt {
                Prompt::Code { pc, code } => vec![
                    line(l.pick("Код для компьютера", "Code for the computer"), 24.0, WHITE, 0.0, true),
                    line(&format!("{} {}", &code[..3], &code[3..]), 56.0, GREEN, 12.0, true),
                    line(pc, 16.0, TEXT, 12.0, false),
                    line(
                        l.pick(
                            "Введите код в WiFiCam на компьютере. Если подключаетесь не вы — нажмите «Отказать».",
                            "Enter the code in WiFiCam on the computer. If this is not you, press Deny.",
                        ),
                        13.0,
                        HINT,
                        12.0,
                        false,
                    ),
                    deny,
                ],
                Prompt::Allow { pc } => vec![
                    line(l.pick("Разрешить подключение?", "Allow the connection?"), 24.0, WHITE, 0.0, true),
                    line(pc, 16.0, TEXT, 12.0, false),
                    line(
                        l.pick(
                            "На этом компьютере старая версия WiFiCam без кода. Он увидит камеру телефона.",
                            "This computer runs an old WiFiCam without codes. It will see the phone's camera.",
                        ),
                        13.0,
                        HINT,
                        12.0,
                        false,
                    ),
                    button(Button::Allow, l.pick("Разрешить", "Allow"), ALLOW),
                    deny,
                ],
                Prompt::Password { pc, password } => vec![
                    line(l.pick("Пароль для компьютера", "Password for the computer"), 24.0, WHITE, 0.0, true),
                    line(password, 40.0, GREEN, 12.0, true),
                    line(pc, 16.0, TEXT, 12.0, false),
                    line(
                        l.pick(
                            "На этом компьютере WiFiCam 1.6–1.7. Введите пароль в его настройках: «Общие» › «Безопасность соединения». Если подключаетесь не вы — нажмите «Отказать».",
                            "This computer runs WiFiCam 1.6–1.7. Enter the password in its settings: General › Connection security. If this is not you, press Deny.",
                        ),
                        13.0,
                        HINT,
                        12.0,
                        false,
                    ),
                    deny,
                ],
            };
        }
        let connected = ui.pc.is_some();
        let mut lines = vec![
            line("WiFiCam", 34.0, WHITE, 0.0, true),
            line(
                l.pick("Камера телефона для компьютера по Wi-Fi", "Your phone as a Wi-Fi webcam"),
                15.0,
                MUTED,
                4.0,
                false,
            ),
            line(&status, 24.0, color, 28.0, true),
            line(&details, 16.0, TEXT, 10.0, false),
            // подключённому телефону подсказка о подключении не нужна
            if connected {
                let text = l.pick("Отключить компьютер", "Disconnect the computer");
                button(Button::Disconnect, text, BUTTON)
            } else {
                line(
                    l.pick(
                        "Телефон и компьютер должны быть в одной Wi-Fi сети.\nНа компьютере запустите WiFiCam и нажмите «Подключиться».",
                        "The phone and the computer must be on the same Wi-Fi network.\nStart WiFiCam on the computer and press Connect.",
                    ),
                    13.0,
                    HINT,
                    24.0,
                    false,
                )
            },
            line(
                l.pick(
                    "Экран можно погасить, а приложение закрыть: камера продолжит работать.\nВыключить её можно в уведомлении WiFiCam.",
                    "You can turn off the screen or close the app: the camera keeps working.\nTurn it off in the WiFiCam notification.",
                ),
                13.0,
                HINT,
                if connected { 20.0 } else { 8.0 },
                false,
            ),
        ];
        if !connected && ui.paired {
            let text = l.pick("Забыть компьютеры", "Forget computers");
            lines.push(button(Button::Forget, text, QUIET_BUTTON));
        }
        lines
    }

    fn describe(&self, ui: &UiState) -> (String, Color, String) {
        let l = self.lang;
        match self.permission {
            Permission::Unknown | Permission::Requested => {
                return (
                    l.pick("Запрос доступа к камере…", "Requesting camera access…").into(),
                    YELLOW,
                    String::new(),
                );
            }
            Permission::Denied => {
                return (
                    l.pick("Нет доступа к камере", "No camera access").into(),
                    RED,
                    l.pick(
                        "Разрешите использование камеры в настройках приложения.",
                        "Allow camera use in the app settings.",
                    )
                    .into(),
                );
            }
            Permission::Granted => {}
        }
        if let Some(e) = &self.network_error {
            return (e.clone(), RED, String::new());
        }
        let Some(pc) = &ui.pc else {
            return (
                l.pick("Ожидание подключения ПК…", "Waiting for the computer…").into(),
                YELLOW,
                l.pick(
                    "Запустите WiFiCam на компьютере и выберите телефон в списке.",
                    "Start WiFiCam on the computer and pick this phone in the list.",
                )
                .to_owned()
                    + &match self.address {
                        Some(ip) => format!("\n{}: {ip}", l.pick("Адрес телефона", "Phone address")),
                        None => format!("\n{}", l.pick("Wi-Fi не подключён.", "Wi-Fi is not connected.")),
                    },
            );
        };
        let camera = match ui.camera {
            CameraSide::Back => l.pick("основная", "back"),
            CameraSide::Front => l.pick("фронтальная", "front"),
        };
        let (cam_label, pc_label) = l.pick(("Камера", "ПК"), ("Camera", "Computer"));
        if ui.paused {
            return (
                l.pick("Пауза (экономия батареи)", "Paused (battery saver)").into(),
                YELLOW,
                format!("{}\n{pc_label}: {pc}", l.pick("Камера выключена", "The camera is off")),
            );
        }
        match (ui.streaming, &ui.error) {
            (Some((w, h)), _) => (
                l.pick("Трансляция", "Streaming").into(),
                GREEN,
                format!("{cam_label}: {camera} · {w}×{h}\n{pc_label}: {pc}"),
            ),
            (None, Some(e)) => {
                (l.pick("Подключено к ПК", "Connected").into(), RED, format!("{e}\n{pc_label}: {pc}"))
            }
            (None, None) => (
                l.pick("Подключено к ПК", "Connected").into(),
                YELLOW,
                format!("{cam_label}: {camera} · {}\n{pc_label}: {pc}", l.pick("запуск…", "starting…")),
            ),
        }
    }
}

/// Адрес телефона в Wi-Fi или в раздаваемой им самим сети; мобильный интернет не подходит.
fn wifi_address() -> Option<Ipv4Addr> {
    let all = if_addrs::get_if_addrs().ok()?;
    ["wlan", "swlan", "ap", "eth"].iter().find_map(|prefix| {
        all.iter().filter(|i| i.name.starts_with(prefix)).find_map(|i| match i.addr {
            if_addrs::IfAddr::V4(ref a) if !a.ip.is_link_local() => Some(a.ip),
            _ => None,
        })
    })
}
