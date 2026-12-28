//! То, что живёт дольше Activity: сервер, его состояние и служба с уведомлением (CameraService.java).
//!
//! Блокировки берутся на время одного действия и никогда — одна внутри другой.

use crate::java::{self, Record};
use crate::server::{Server, UiState};
use crate::sound::{AccessNotifier, Projection};
use android_activity::{AndroidApp, AndroidAppWaker};
use jni::objects::{JObject, JString};
use jni::refs::Global;
use jni::EnvUnowned;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use wificam_core::lang::Lang;
use wificam_core::pairing::Prompt;
use wificam_core::proto::Power;

static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static SERVICE: Mutex<Option<Arc<Global<JObject<'static>>>>> = Mutex::new(None);
static STATE: Mutex<Option<UiState>> = Mutex::new(None);
static WAKER: Mutex<Option<AndroidAppWaker>> = Mutex::new(None);
static LANG: Mutex<Lang> = Mutex::new(Lang::En);
static WINDOW: Mutex<Window> = Mutex::new(Window { app: None, degrees: None });
/// Звук текущего соединения.
static SOUND: Mutex<Option<AccessNotifier>> = Mutex::new(None);
static PROJECTION: Mutex<Access> =
    Mutex::new(Access { state: Projection::Off, wanted: false, visible: false, connections: 0 });

/// Сколько ждать компьютер, прежде чем отказаться от доступа к звуку телефона. При смене
/// разрешения или кодека компьютер переподключается, и спрашивать заново не нужно.
const PROJECTION_GRACE: Duration = Duration::from_secs(60);

struct Access {
    state: Projection,
    wanted: bool,
    /// Окно видно: только тогда Android позволяет задать вопрос.
    visible: bool,
    /// Номер последнего подключения или отключения компьютера.
    connections: u32,
}

struct Window {
    /// Есть, пока окно в фокусе.
    app: Option<AndroidApp>,
    /// Последний известный поворот экрана.
    degrees: Option<i32>,
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Activity создана (`Some`) или уничтожена.
pub fn attach(waker: Option<AndroidAppWaker>, lang: Lang) {
    *lock(&WAKER) = waker;
    *lock(&LANG) = lang;
}

/// Без фокуса поворот экрана задаёт чужое окно или экран блокировки, поэтому он запоминается.
pub fn set_focused(app: &AndroidApp, focused: bool) {
    let mut w = lock(&WINDOW);
    if focused || w.degrees.is_none() {
        w.degrees = Some(java::display_degrees(app));
    }
    w.app = focused.then(|| app.clone());
}

pub fn display_degrees() -> i32 {
    let mut w = lock(&WINDOW);
    if let Some(app) = &w.app {
        w.degrees = Some(java::display_degrees(app));
    }
    w.degrees.unwrap_or(0)
}

pub fn running() -> bool {
    lock(&SERVER).is_some()
}

/// Сервер запущен из видимого окна: включает службу, чтобы он пережил это окно.
pub fn keep(app: &AndroidApp, server: Server) {
    *lock(&SERVER) = Some(server);
    java::start_service(app);
}

fn service() -> Option<Arc<Global<JObject<'static>>>> {
    lock(&SERVICE).clone()
}

pub fn power() -> Power {
    service().map(|s| java::power(&s)).unwrap_or_default()
}

pub fn microphone_allowed() -> bool {
    service().is_some_and(|s| java::microphone_allowed(&s))
}

pub fn record(system: bool) -> Option<Record> {
    let service = service()?;
    Record::start(&service, system)
}

/// Начался (`Some`) или закончился звук соединения.
pub fn set_sound(sound: Option<AccessNotifier>) {
    let connected = sound.is_some();
    *lock(&SOUND) = sound;
    let number = {
        let mut p = lock(&PROJECTION);
        p.connections = p.connections.wrapping_add(1);
        p.connections
    };
    if !connected {
        std::thread::spawn(move || {
            std::thread::sleep(PROJECTION_GRACE);
            if lock(&PROJECTION).connections == number {
                want_projection(false);
            }
        });
    }
}

fn notify_sound() {
    let sound = lock(&SOUND).clone();
    if let Some(s) = sound {
        s.notify();
    }
}

pub fn projection() -> Projection {
    lock(&PROJECTION).state
}

/// Компьютер просит звук телефона или больше в нём не нуждается.
pub fn want_projection(wanted: bool) {
    let held = {
        let mut p = lock(&PROJECTION);
        p.wanted = wanted;
        if wanted {
            false
        } else {
            std::mem::replace(&mut p.state, Projection::Off) == Projection::Granted
        }
    };
    if held {
        if let Some(s) = service() {
            java::stop_projection(&s);
        }
    }
    ask_projection();
}

/// Видно ли окно, а значит, и код на нём.
pub fn visible() -> bool {
    lock(&PROJECTION).visible
}

/// Окно показано или скрыто.
pub fn set_visible(visible: bool) {
    lock(&PROJECTION).visible = visible;
    if visible {
        ask_projection();
        notify_sound(); // микрофон могли разрешить в настройках
    }
}

fn ask_projection() {
    {
        let mut p = lock(&PROJECTION);
        if !p.wanted || p.state != Projection::Off {
            return;
        }
        if AndroidApp::sdk_version() < 29 {
            p.state = Projection::Unsupported;
            return;
        }
        if !p.visible {
            return;
        }
        p.state = Projection::Asked;
    }
    if !service().is_some_and(|s| java::ask_projection(&s)) {
        lock(&PROJECTION).state = Projection::Off;
    }
}

/// Окно скрыто: без службы камера всё равно недоступна.
pub fn window_hidden() {
    if lock(&SERVICE).is_none() {
        stop();
    }
}

pub fn stop() {
    let server = lock(&SERVER).take();
    drop(server); // ждёт потоки, а они обращаются к состоянию
}

pub fn disconnect_pc() {
    if let Some(s) = &*lock(&SERVER) {
        s.disconnect_pc();
    }
}

/// Ответ пользователя на вопрос о новом компьютере.
pub fn answer(allow: bool) {
    if let Some(s) = &*lock(&SERVER) {
        s.answer(allow);
    }
}

pub fn forget_computers() {
    if let Some(s) = &*lock(&SERVER) {
        s.forget_computers();
    }
}

pub fn state() -> UiState {
    lock(&STATE).clone().unwrap_or_default()
}

pub fn set_state(s: UiState) {
    if lock(&STATE).replace(s.clone()).as_ref() == Some(&s) {
        return;
    }
    if let Some(w) = &*lock(&WAKER) {
        w.wake();
    }
    let text = notification_text(&s);
    if let Some(service) = service() {
        java::set_status(&service, &text, s.pc.is_some());
    }
}

fn notification_text(s: &UiState) -> String {
    let l = *lock(&LANG);
    if let Some(Prompt::Code { pc, .. } | Prompt::Allow { pc } | Prompt::Password { pc, .. }) = &s.prompt {
        let text = l.pick("хочет подключиться. Откройте WiFiCam", "wants to connect. Open WiFiCam");
        return format!("{pc} {text}");
    }
    match (&s.pc, &s.error) {
        (None, _) => l.pick("Ожидание подключения компьютера", "Waiting for the computer").into(),
        (Some(_), Some(e)) => e.clone(),
        (Some(_), None) if s.paused => l.pick("Пауза: камера выключена", "Paused: the camera is off").into(),
        (Some(pc), None) if s.streaming.is_some() => {
            format!("{} {pc}", l.pick("Камера включена, видео идёт на", "Camera is on, streaming to"))
        }
        (Some(pc), None) => format!("{} {pc}", l.pick("Подключено к", "Connected to")),
    }
}

/// `null` — сервера уже нет, службе нужно завершиться.
#[no_mangle]
extern "system" fn Java_com_wificam_CameraService_created<'l>(
    mut env: EnvUnowned<'l>,
    this: JObject<'l>,
) -> JString<'l> {
    env.with_env(|env| -> jni::errors::Result<_> {
        if !running() {
            return Ok(JString::null());
        }
        *lock(&SERVICE) = Some(Arc::new(env.new_global_ref(&this)?));
        let (stop, disconnect, channel) = lock(&LANG).pick(
            ("Выключить", "Отключить компьютер", "Работа камеры"),
            ("Turn off", "Disconnect", "Camera is running"),
        );
        let s = state();
        let connected = s.pc.is_some();
        env.new_string(format!("{stop}\n{disconnect}\n{channel}\n{connected}\n{}", notification_text(&s)))
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}

#[no_mangle]
extern "system" fn Java_com_wificam_CameraService_disconnect<'l>(
    mut env: EnvUnowned<'l>,
    _this: JObject<'l>,
) {
    env.with_env(|_| -> jni::errors::Result<_> {
        disconnect_pc();
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}

#[no_mangle]
extern "system" fn Java_com_wificam_CameraService_destroyed<'l>(mut env: EnvUnowned<'l>, _this: JObject<'l>) {
    env.with_env(|_| -> jni::errors::Result<_> {
        let service = lock(&SERVICE).take();
        drop(service);
        stop();
        lock(&PROJECTION).state = Projection::Off;
        log::info!("service stopped");
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}

#[no_mangle]
extern "system" fn Java_com_wificam_CameraService_projection<'l>(
    mut env: EnvUnowned<'l>,
    _this: JObject<'l>,
    allowed: bool,
) {
    env.with_env(|_| -> jni::errors::Result<_> {
        log::info!("phone sound allowed: {allowed}");
        let unwanted = {
            let mut p = lock(&PROJECTION);
            p.state = match (allowed, p.wanted) {
                (true, true) => Projection::Granted,
                (false, true) => Projection::Denied,
                (_, false) => Projection::Off,
            };
            allowed && !p.wanted
        };
        if unwanted {
            // пока пользователь отвечал, звук телефона стал не нужен
            if let Some(s) = service() {
                java::stop_projection(&s);
            }
        }
        notify_sound();
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}
