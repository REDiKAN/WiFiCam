//! То, что живёт дольше окна: сессия, виртуальные устройства, значок в трее, снимки.

use crate::client::EventSink;
use crate::discovery::Phone;
use crate::hotkey::{self, Hotkey};
use crate::session::{Link, Session};
use crate::settings::Settings;
use crate::tray::{self, Badge, Tray};
use crate::update::Updates;
use crate::vcam::Cameras;
use eframe::egui::{Context, ViewportCommand};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};
use wificam_core::convert::nv12_to_rgba_scaled;

/// Команда из трея, по сочетанию клавиш или от второго запуска программы.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Open,
    OpenSettings,
    Shutter,
    Mirror,
    Record,
    Snapshot,
    /// Показать второй телефон вместо первого.
    Switch,
    /// Другая камера телефона: основная или фронтальная.
    Camera,
    Connect(String),
    Quit,
}

/// Окно, которого может и не быть.
#[derive(Default)]
pub struct Window {
    state: Mutex<WindowState>,
    changed: Condvar,
}

#[derive(Default)]
struct WindowState {
    ctx: Option<Context>,
    open: bool,
    settings: bool,
    quit: bool,
}

impl Window {
    /// Окно создано (`Some`) или закрыто.
    pub fn attach(&self, ctx: Option<Context>) {
        self.state.lock().unwrap().ctx = ctx;
    }

    pub fn wake(&self) {
        // не под блокировкой: egui может вызвать нас обратно
        let ctx = self.state.lock().unwrap().ctx.clone();
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }

    fn open(&self, settings: bool) {
        let ctx = {
            let mut s = self.state.lock().unwrap();
            s.open = s.ctx.is_none();
            s.settings |= settings;
            s.ctx.clone()
        };
        self.changed.notify_all();
        if let Some(ctx) = ctx {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            ctx.request_repaint();
        }
    }

    fn quit(&self) {
        let ctx = {
            let mut s = self.state.lock().unwrap();
            s.quit = true;
            s.ctx.clone()
        };
        self.changed.notify_all();
        if let Some(ctx) = ctx {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            ctx.request_repaint();
        }
    }

    fn visible(&self) -> bool {
        self.state.lock().unwrap().ctx.is_some()
    }

    pub fn quitting(&self) -> bool {
        self.state.lock().unwrap().quit
    }

    /// Нужно ли показать настройки; ответ `true` даётся один раз.
    pub fn take_settings_request(&self) -> bool {
        std::mem::take(&mut self.state.lock().unwrap().settings)
    }

    /// Ждёт, пока окно попросят открыть; `false` — программу попросили завершиться.
    pub fn wait_for_open(&self) -> bool {
        let s = self.state.lock().unwrap();
        let mut s = self.changed.wait_while(s, |s| !s.open && !s.quit).unwrap();
        s.open = false;
        !s.quit
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Snapshot {
    Copied,
    NoFrame,
    Failed,
}

pub struct Engine {
    pub session: Arc<Mutex<Session>>,
    pub cameras: Cameras,
    pub window: Arc<Window>,
    pub hotkey: Hotkey,
    pub updates: Updates,
    tray: Mutex<Option<Tray>>,
    /// Запись шла при прошлой проверке.
    was_recording: AtomicBool,
    /// Содержимое буфера обмена в Linux живёт, пока жив этот объект.
    clipboard: Arc<Mutex<Option<arboard::Clipboard>>>,
    snapshot: Arc<Mutex<Option<(Snapshot, Instant)>>>,
}

impl Engine {
    pub fn start(manual: Option<Phone>) -> Arc<Self> {
        let settings = Settings::load();
        if settings.autostart {
            // программу могли перенести в другую папку
            if let Err(e) = crate::setup::autostart::set(true) {
                crate::log!("autostart: {e}");
            }
        }
        let lang = settings.language.lang();
        let size = settings.resolution.size();
        let window = Arc::new(Window::default());
        let (tx, rx) = mpsc::channel();
        let wake = {
            let window = window.clone();
            Arc::new(move || window.wake())
        };
        let updates = Updates::default();
        if settings.auto_update {
            updates.check(wake.clone());
        }
        let session = Session::new(settings, lang, manual, EventSink { tx, wake }, rx);
        let frames = session.pipeline.frames();
        let engine = Arc::new(Self {
            cameras: Cameras::start(frames.clone(), session.pipeline.audio.buffer(), size),
            session: Arc::new(Mutex::new(session)),
            window: window.clone(),
            hotkey: Hotkey::default(),
            updates,
            tray: Mutex::default(),
            was_recording: AtomicBool::new(false),
            clipboard: Arc::default(),
            snapshot: Arc::default(),
        });
        engine.start_tray();

        // Сессия идёт в отдельном потоке: скрытое окно не перерисовывается, а переподключаться
        // к телефону и обновлять значок всё равно нужно.
        spawn("session", Arc::downgrade(&engine), |engine| {
            engine.tick();
            std::thread::sleep(Duration::from_millis(50));
        });
        let mut seen = 0;
        spawn("repaint", Arc::downgrade(&frames), move |frames| {
            if frames.wait_newer(&mut seen, Duration::from_millis(250)) {
                window.wake();
            }
        });
        engine
    }

    /// Функция для обработчиков, которые не должны удерживать программу от завершения.
    pub fn actions(self: &Arc<Self>) -> Arc<dyn Fn(Action) + Send + Sync> {
        let engine = Arc::downgrade(self);
        Arc::new(move |action| {
            if let Some(e) = engine.upgrade() {
                e.act(action);
            }
        })
    }

    fn start_tray(self: &Arc<Self>) {
        let s = self.session.lock().unwrap();
        let state = tray_state(&s);
        drop(s);
        *self.tray.lock().unwrap() = Tray::start(self.actions(), state);
    }

    fn tick(self: &Arc<Self>) {
        let (state, shortcut, recorded) = {
            let mut s = self.session.lock().unwrap();
            s.tick();
            self.cameras.output.set_size(s.settings.resolution.size());
            self.cameras.output.set_fps(s.settings.fps);
            self.cameras.output.set_microphone(s.settings.audio_enabled);
            if self.hotkey.take_declined() {
                s.update_settings(|s| s.global_shortcut = false);
            }
            // чем закончилась запись, в открытом окне видно под превью
            let recording = s.pipeline.recorder.recording();
            let ended = self.was_recording.swap(recording, Ordering::Relaxed) && !recording;
            let recorded =
                if ended && !self.window.visible() { crate::app::recording_note(&s) } else { None };
            (tray_state(&s), s.settings.global_shortcut, recorded)
        };
        if shortcut && self.hotkey.state() == hotkey::State::Off {
            self.hotkey.enable(self.actions());
        }
        if let Some(t) = &mut *self.tray.lock().unwrap() {
            t.update(state);
            if let Some(text) = recorded {
                t.notify(&text);
            }
        }
    }

    pub fn act(&self, action: Action) {
        crate::log!("action: {action:?}");
        match action {
            Action::Open => self.window.open(false),
            Action::OpenSettings => self.window.open(true),
            Action::Quit => self.window.quit(),
            Action::Shutter => {
                let p = self.session.lock().unwrap().pipeline.clone();
                p.set_shutter(!p.shutter());
            }
            Action::Mirror => {
                let p = self.session.lock().unwrap().pipeline.clone();
                p.set_mirror(!p.mirror());
            }
            Action::Record => self.session.lock().unwrap().toggle_recording(),
            Action::Switch => self.session.lock().unwrap().switch_phone(),
            Action::Camera => self.session.lock().unwrap().flip_camera(),
            Action::Snapshot => self.copy_snapshot(),
            Action::Connect(address) => {
                self.session.lock().unwrap().connect_to_address(&address);
                self.window.open(false);
            }
        }
        self.window.wake();
    }

    /// Копирует текущий кадр в буфер обмена — таким, каким его видят в превью.
    fn copy_snapshot(&self) {
        let frames = self.session.lock().unwrap().pipeline.frames();
        let frame = frames.with_latest(|f| f.map(|(d, w, h)| (d.to_vec(), w, h)));
        let (clipboard, note, window) = (self.clipboard.clone(), self.snapshot.clone(), self.window.clone());
        std::thread::spawn(move || {
            let result = match frame {
                None => Snapshot::NoFrame,
                Some((nv12, w, h)) => match copy_image(&mut clipboard.lock().unwrap(), &nv12, w, h) {
                    Ok(()) => Snapshot::Copied,
                    Err(e) => {
                        crate::log!("clipboard: {e}");
                        Snapshot::Failed
                    }
                },
            };
            *note.lock().unwrap() = Some((result, Instant::now()));
            window.wake();
        });
    }

    /// Итог недавнего снимка.
    pub fn snapshot_note(&self) -> Option<Snapshot> {
        let shown = Duration::from_millis(1600);
        self.snapshot.lock().unwrap().filter(|(_, at)| at.elapsed() < shown).map(|(s, _)| s)
    }

    /// Окно закрыто. `true` — программа остаётся работать в трее.
    pub fn stays_in_tray(&self) -> bool {
        let mut s = self.session.lock().unwrap();
        if self.window.quitting() || !s.settings.minimize_to_tray || !tray::available() {
            return false;
        }
        let tray = self.tray.lock().unwrap();
        let Some(tray) = &*tray else { return false };
        if !s.settings.tray_hint_shown {
            s.update_settings(|s| s.tray_hint_shown = true);
            tray.notify(s.lang.pick(
                "WiFiCam работает в фоне. Выйти можно через значок в трее.",
                "WiFiCam keeps running in the background. Use the tray icon to quit.",
            ));
        }
        true
    }
}

fn copy_image(
    clipboard: &mut Option<arboard::Clipboard>,
    nv12: &[u8],
    w: usize,
    h: usize,
) -> Result<(), arboard::Error> {
    let mut rgba = Vec::new();
    nv12_to_rgba_scaled(nv12, w, h, &mut rgba, w, h);
    let clipboard = match clipboard {
        Some(c) => c,
        None => clipboard.insert(arboard::Clipboard::new()?),
    };
    clipboard.set_image(arboard::ImageData { width: w, height: h, bytes: rgba.into() })
}

fn tray_state(s: &Session) -> tray::State {
    let l = s.lang;
    let recording = s.pipeline.recorder.recording();
    let (shutter, paused) = (s.pipeline.shutter(), s.paused());
    let badge = match (recording, shutter, paused) {
        (true, ..) => Badge::Recording,
        (_, true, _) => Badge::Shutter,
        (.., true) => Badge::Paused,
        _ => Badge::None,
    };
    let special = [
        (recording, l.pick("идёт запись", "recording")),
        (shutter, l.pick("шторка закрыта", "shutter closed")),
        (paused, l.pick("пауза", "paused")),
    ];
    let status = match (s.link, s.streaming) {
        _ if badge != Badge::None => {
            special.iter().filter(|(on, _)| *on).map(|(_, text)| *text).collect::<Vec<_>>().join(", ")
        }
        (Link::Connected, true) => l.pick("Идёт трансляция", "Streaming").into(),
        (Link::Connected, false) => l.pick("Подключено", "Connected").into(),
        _ if s.want_connected => l.pick("Ожидание телефона", "Waiting for the phone").into(),
        _ => l.pick("Не подключено", "Not connected").into(),
    };
    tray::State {
        lang: l,
        shutter,
        mirror: s.pipeline.mirror(),
        recording,
        can_record: s.streaming,
        second: s.other().and_then(|o| o.target.as_ref()).map(|(_, name)| name.clone()),
        can_switch: s.can_switch(),
        badge,
        status,
    }
}

/// Поток, живущий, пока жив объект.
fn spawn<T: Send + Sync + 'static>(
    name: &str,
    target: Weak<T>,
    mut step: impl FnMut(&Arc<T>) + Send + 'static,
) {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            while let Some(t) = target.upgrade() {
                step(&t);
            }
        })
        .expect("spawn thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_shows_the_most_important_state() {
        let (tx, rx) = mpsc::channel();
        let sink = EventSink { tx, wake: Arc::new(|| {}) };
        let mut s = Session::new(Settings::default(), wificam_core::lang::Lang::En, None, sink, rx);
        s.persist = false;
        let state = |s: &Session| {
            let t = tray_state(s);
            (t.badge, t.status)
        };
        assert_eq!(state(&s), (Badge::None, "Not connected".into()));
        s.pipeline.set_shutter(true);
        assert_eq!(state(&s), (Badge::Shutter, "shutter closed".into()));
        // видео нет, поэтому файл не создаётся
        s.pipeline.recorder.start(std::env::temp_dir());
        assert_eq!(state(&s), (Badge::Recording, "recording, shutter closed".into()));
        s.pipeline.recorder.finish();
        assert_eq!(state(&s).0, Badge::Shutter);
    }

    #[test]
    fn window_requests() {
        let w = Arc::new(Window::default());
        w.open(true);
        assert!(w.wait_for_open());
        assert!(w.take_settings_request() && !w.take_settings_request());
        // открытое окно не откроется второй раз после закрытия
        w.attach(Some(Context::default()));
        w.open(false);
        w.attach(None);
        let other = w.clone();
        let waiting = std::thread::spawn(move || other.wait_for_open());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        w.quit();
        assert!(!waiting.join().unwrap() && w.quitting());
    }
}
