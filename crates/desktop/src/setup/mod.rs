//! Всё, что нужно настроить в системе, — кнопками в приложении, без скриптов и терминала.

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

pub mod autostart;
pub mod menu;
pub mod phone;

#[cfg(windows)]
pub use platform::{elevated, ELEVATED_FLAG};

use std::sync::{Arc, Mutex};
use wificam_core::lang::Lang;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Task {
    Camera,
    RemoveCamera,
    /// Библиотеки FFmpeg для декодирования видео.
    Decoder,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(windows, allow(dead_code))]
pub enum Outcome {
    Done,
    Cancelled,
    /// Системного окна ввода пароля нет — спросить в приложении.
    NeedPassword {
        wrong: bool,
    },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Running(Task),
    Finished(Task, Outcome),
}

/// Выполняет одну задачу за раз в фоновом потоке.
#[derive(Clone)]
pub struct Setup {
    state: Arc<Mutex<State>>,
    pub lang: Lang,
}

impl Setup {
    pub fn new(lang: Lang) -> Self {
        Self { state: Arc::new(Mutex::new(State::Idle)), lang }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn reset(&self) {
        *self.state.lock().unwrap() = State::Idle;
    }

    pub fn start(&self, task: Task, password: Option<String>) {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, State::Running(_)) {
            return;
        }
        *state = State::Running(task);
        let (shared, lang) = (self.state.clone(), self.lang);
        std::thread::Builder::new()
            .name("setup".into())
            .spawn(move || {
                let outcome = platform::run(task, password, lang);
                *shared.lock().unwrap() = State::Finished(task, outcome);
            })
            .expect("spawn setup thread");
    }
}
