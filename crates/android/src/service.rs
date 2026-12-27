//! То, что живёт дольше Activity: сервер, его состояние и служба с уведомлением (CameraService.java).
//!
//! Блокировки берутся на время одного действия и никогда — одна внутри другой.

use crate::java;
use crate::server::{Server, UiState};
use android_activity::{AndroidApp, AndroidAppWaker};
use jni::objects::{JObject, JString};
use jni::refs::Global;
use jni::EnvUnowned;
use std::sync::{Mutex, MutexGuard};
use wificam_core::lang::Lang;

static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static SERVICE: Mutex<Option<Global<JObject<'static>>>> = Mutex::new(None);
static STATE: Mutex<Option<UiState>> = Mutex::new(None);
static WAKER: Mutex<Option<AndroidAppWaker>> = Mutex::new(None);
static LANG: Mutex<Lang> = Mutex::new(Lang::En);
static WINDOW: Mutex<Window> = Mutex::new(Window { app: None, degrees: None });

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
    if let Some(service) = &*lock(&SERVICE) {
        java::set_status(service, &text, s.pc.is_some());
    }
}

fn notification_text(s: &UiState) -> String {
    let l = *lock(&LANG);
    match (&s.pc, &s.error) {
        (None, _) => l.pick("Ожидание подключения компьютера", "Waiting for the computer").into(),
        (Some(_), Some(e)) => e.clone(),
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
        *lock(&SERVICE) = Some(env.new_global_ref(&this)?);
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
        log::info!("service stopped");
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}
