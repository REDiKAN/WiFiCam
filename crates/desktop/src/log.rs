//! Журнал: stderr и файл wificam.log рядом с настройками.

use std::fs::{self, File};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static LOG: OnceLock<(Instant, Mutex<Option<File>>)> = OnceLock::new();

pub fn init() {
    let file = crate::settings::state_dir().and_then(|dir| {
        fs::create_dir_all(&dir).ok()?;
        File::create(dir.join("wificam.log")).ok()
    });
    let _ = LOG.set((Instant::now(), Mutex::new(file)));
}

pub fn write(msg: std::fmt::Arguments) {
    let Some((start, file)) = LOG.get() else { return };
    let line = format!("[{:9.3}] {msg}\n", start.elapsed().as_secs_f64());
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(f) = file.lock().unwrap().as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}
