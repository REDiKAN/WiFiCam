//! Запись видео с телефона в файл. Пишется исходный поток, без зеркала и оверлеев; закрытая шторка
//! в запись ничего не пропускает.

use crate::mkv::{Mkv, Video};
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wificam_core::proto::Codec;

/// Время съёмки больше не сходится со временем прихода — часы телефона начали отсчёт заново.
const MAX_DRIFT_MS: i64 = 2_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    /// Файл появится с первым ключевым кадром.
    Recording {
        since: Instant,
        file: Option<PathBuf>,
    },
    Saved {
        file: PathBuf,
        at: Instant,
    },
    /// Запись остановили раньше, чем пришло видео.
    Empty {
        at: Instant,
    },
    Failed {
        error: String,
        at: Instant,
    },
}

enum Message {
    Video {
        data: Vec<u8>,
        key: bool,
        pts_us: i64,
        at: Instant,
        stream: Option<(Arc<Video>, i32)>,
    },
    Audio {
        data: Vec<u8>,
        pts_us: i64,
        at: Instant,
    },
    /// Соединение прервалось: следующий поток пойдёт в новый файл.
    Break,
}

#[derive(Default)]
struct Inner {
    codec: Codec,
    header: Vec<u8>,
    size: Option<(u32, u32)>,
    tx: Option<Sender<Message>>,
    thread: Option<JoinHandle<()>>,
    /// Кадры до ключевого показать нельзя, поэтому они пропускаются.
    need_key: bool,
}

#[derive(Default)]
pub struct Recorder {
    inner: Mutex<Inner>,
    state: Arc<Mutex<State>>,
}

impl Recorder {
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn recording(&self) -> bool {
        matches!(*self.state.lock().unwrap(), State::Recording { .. })
    }

    pub fn start(&self, dir: PathBuf) {
        self.finish();
        let (tx, rx) = mpsc::channel();
        *self.state.lock().unwrap() = State::Recording { since: Instant::now(), file: None };
        let state = self.state.clone();
        let thread = std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || write_files(&rx, &dir, &state))
            .expect("spawn recorder thread");
        let mut inner = self.inner.lock().unwrap();
        (inner.tx, inner.thread, inner.need_key) = (Some(tx), Some(thread), true);
    }

    /// Останавливает запись, не дожидаясь диска.
    pub fn stop(&self) {
        self.inner.lock().unwrap().tx = None;
    }

    /// Останавливает запись и ждёт, пока файл будет дописан.
    pub fn finish(&self) {
        let thread = {
            let mut inner = self.inner.lock().unwrap();
            inner.tx = None;
            inner.thread.take()
        };
        if let Some(t) = thread {
            let _ = t.join();
        }
    }

    // Дальше — то, что происходит с потоком.

    pub fn set_codec(&self, codec: Codec) {
        let mut inner = self.inner.lock().unwrap();
        if inner.codec != codec {
            inner.codec = codec;
            inner.header.clear();
            inner.need_key = true;
        }
    }

    pub fn set_header(&self, header: &[u8]) {
        let mut inner = self.inner.lock().unwrap();
        inner.header = header.to_vec();
        inner.need_key = true;
    }

    /// `None` — камера перезапускается, размер ещё неизвестен.
    pub fn set_size(&self, size: Option<(u32, u32)>) {
        self.inner.lock().unwrap().size = size;
    }

    pub fn reset(&self) {
        let mut inner = self.inner.lock().unwrap();
        (inner.codec, inner.size, inner.need_key) = (Codec::default(), None, true);
        inner.header.clear();
        if let Some(tx) = &inner.tx {
            let _ = tx.send(Message::Break);
        }
    }

    /// Кадр, который записывать нельзя: дальше нужен новый ключевой.
    pub fn skip_video(&self) {
        self.inner.lock().unwrap().need_key = true;
    }

    pub fn video(&self, data: &[u8], key: bool, pts_us: i64, rotation: i32) {
        let mut inner = self.inner.lock().unwrap();
        let Some(tx) = inner.tx.clone() else { return };
        if !key && inner.need_key {
            return;
        }
        let stream = match (key, inner.size) {
            (false, _) => None,
            (true, None) => {
                inner.need_key = true;
                return;
            }
            (true, Some(size)) => {
                let video = Video { codec: inner.codec, header: inner.header.clone(), size };
                Some((Arc::new(video), rotation))
            }
        };
        inner.need_key = false;
        let _ = tx.send(Message::Video { data: data.to_vec(), key, pts_us, at: Instant::now(), stream });
    }

    pub fn audio(&self, data: &[u8], pts_us: i64) {
        if let Some(tx) = &self.inner.lock().unwrap().tx {
            let _ = tx.send(Message::Audio { data: data.to_vec(), pts_us, at: Instant::now() });
        }
    }
}

/// Файл без завершения остался бы без перемотки.
impl Drop for Recorder {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Переводит время телефона во время файла. У видео и звука разное начало отсчёта, поэтому
/// привязка — к приходу первых данных.
#[derive(Default)]
struct Clock {
    offset: Option<i64>,
    last: i64,
}

impl Clock {
    fn ms(&mut self, pts_us: i64, arrived_ms: i64) -> i64 {
        let pts = pts_us / 1000;
        let offset = match self.offset {
            Some(o) if (pts + o - arrived_ms).abs() <= MAX_DRIFT_MS => o,
            _ => *self.offset.insert(arrived_ms - pts),
        };
        self.last = self.last.max(pts + offset);
        self.last
    }
}

struct Output {
    mkv: Mkv<BufWriter<File>>,
    path: PathBuf,
    stream: Arc<Video>,
    start: Instant,
    video: Clock,
    audio: Clock,
}

fn write_files(rx: &Receiver<Message>, dir: &Path, state: &Mutex<State>) {
    let mut output: Option<Output> = None;
    let mut saved = None;
    let result = (|| -> io::Result<()> {
        for message in rx {
            write_message(message, dir, &mut output, &mut saved, state)?;
        }
        close(&mut output, &mut saved)
    })();
    let at = Instant::now();
    *state.lock().unwrap() = match (result, saved) {
        (Err(e), _) => {
            crate::log!("recording: {e}");
            State::Failed { error: e.to_string(), at }
        }
        (Ok(()), Some(file)) => {
            crate::log!("recorded {}", file.display());
            State::Saved { file, at }
        }
        (Ok(()), None) => State::Empty { at },
    };
}

fn close(output: &mut Option<Output>, saved: &mut Option<PathBuf>) -> io::Result<()> {
    if let Some(o) = output.take() {
        o.mkv.finish()?;
        *saved = Some(o.path);
    }
    Ok(())
}

fn write_message(
    message: Message,
    dir: &Path,
    output: &mut Option<Output>,
    saved: &mut Option<PathBuf>,
    state: &Mutex<State>,
) -> io::Result<()> {
    match message {
        Message::Break => close(output, saved)?,
        Message::Video { data, key, pts_us, at, stream } => {
            if let Some((stream, rotation)) = stream {
                // другая камера, размер или кодек в тот же файл не поместятся
                if output.as_ref().is_some_and(|o| o.stream != stream) {
                    close(output, saved)?;
                }
                if output.is_none() {
                    let (path, file) = create_file(dir)?;
                    let mkv = Mkv::create(BufWriter::new(file), &stream, rotation).inspect_err(|_| {
                        let _ = std::fs::remove_file(&path);
                    })?;
                    if let State::Recording { file, .. } = &mut *state.lock().unwrap() {
                        *file = Some(path.clone());
                    }
                    let (video, audio) = (Clock::default(), Clock::default());
                    *output = Some(Output { mkv, path, stream, start: at, video, audio });
                }
            }
            if let Some(o) = output {
                let ms = o.video.ms(pts_us, (at - o.start).as_millis() as i64);
                o.mkv.video(ms, key, &data)?;
            }
        }
        Message::Audio { data, pts_us, at } => {
            if let Some(o) = output {
                let ms = o.audio.ms(pts_us, at.saturating_duration_since(o.start).as_millis() as i64);
                o.mkv.audio(ms, &data);
            }
        }
    }
    Ok(())
}

/// Новый файл с именем по времени; существующие не перезаписываются.
fn create_file(dir: &Path) -> io::Result<(PathBuf, File)> {
    std::fs::create_dir_all(dir)?;
    let name = chrono::Local::now().format("WiFiCam %Y-%m-%d %H-%M-%S");
    for n in 1.. {
        let suffix = if n == 1 { String::new() } else { format!(" ({n})") };
        let path = dir.join(format!("{name}{suffix}.mkv"));
        match File::options().write(true).create_new(true).open(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            file => return Ok((path, file?)),
        }
    }
    unreachable!()
}

/// Папка для записей: «Видео» пользователя.
pub fn videos_dir() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|h| h.is_absolute())?;
    let videos = if cfg!(windows) { None } else { xdg_videos(&home) };
    Some(videos.unwrap_or_else(|| home.join("Videos")).join("WiFiCam"))
}

/// Папка из ~/.config/user-dirs.dirs: в русской системе она называется иначе.
fn xdg_videos(home: &Path) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    parse_user_dirs(&std::fs::read_to_string(config.join("user-dirs.dirs")).ok()?, home)
}

fn parse_user_dirs(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text.lines().find_map(|l| l.trim().strip_prefix("XDG_VIDEOS_DIR="))?.trim_matches('"');
    let path = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => value.into(),
    };
    path.is_absolute().then_some(path)
}

/// «1:05» или «1:02:05».
pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: [u8; 13] = [0, 0, 1, 0x67, 66, 0, 31, 5, 0, 0, 1, 0x68, 7];
    const FRAME: [u8; 5] = [0, 0, 1, 0x65, 1];

    #[test]
    fn records_and_splits_files() {
        let dir = std::env::temp_dir().join(format!("wificam-rec-{}", std::process::id()));
        let r = Recorder::default();
        r.set_header(&HEADER);
        r.start(dir.clone());
        r.video(&FRAME, true, 0, 0); // размер неизвестен
        r.set_size(Some((1280, 720)));
        r.video(&FRAME, false, 0, 0); // не ключевой
        r.video(&FRAME, true, 5_000_000, 0);
        r.audio(&[1, 2, 3], 0);
        r.set_size(Some((1920, 1080))); // другая камера — другой файл
        r.video(&FRAME, true, 1_000, 0);
        r.reset();
        r.set_header(&HEADER);
        r.set_size(Some((1920, 1080)));
        r.skip_video(); // шторка
        r.video(&FRAME, false, 0, 0);
        r.finish();
        let State::Saved { file, .. } = r.state() else { panic!("{:?}", r.state()) };
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert!(file.starts_with(&dir) && !r.recording());
        r.video(&FRAME, true, 0, 0); // уже остановлена
        r.start(dir.clone());
        r.finish();
        assert!(matches!(r.state(), State::Empty { .. }));
        std::fs::remove_dir_all(&dir).unwrap();

        // папку создать нельзя — ошибка видна пользователю
        std::fs::write(&dir, "file").unwrap();
        r.start(dir.join("sub"));
        r.video(&FRAME, true, 0, 0);
        r.finish();
        assert!(matches!(r.state(), State::Failed { .. }));
        std::fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn clocks_follow_arrival() {
        let mut c = Clock::default();
        assert_eq!(c.ms(7_000_000, 100), 100);
        assert_eq!(c.ms(7_033_000, 180), 133, "неровная доставка не влияет");
        assert_eq!(c.ms(0, 500), 500, "часы начали заново");
        assert_eq!(c.ms(-50_000, 510), 500, "назад время не идёт");
    }

    #[test]
    fn folders_and_time() {
        let home = Path::new(if cfg!(windows) { "C:\\u" } else { "/home/u" });
        let parse = |t: &str| parse_user_dirs(t, home);
        assert_eq!(parse("# c\nXDG_VIDEOS_DIR=\"$HOME/Видео\"\n"), Some(home.join("Видео")));
        assert_eq!(parse("XDG_MUSIC_DIR=\"$HOME/M\""), None);
        assert_eq!(elapsed(Duration::from_secs(65)), "1:05");
        assert_eq!(elapsed(Duration::from_secs(3725)), "1:02:05");
    }
}
