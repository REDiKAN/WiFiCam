//! Громкость голоса с микрофона компьютера — для сигналограммы. Сам звук никуда не передаётся.
//!
//! Микрофон открыт, только пока кто-то рисует: запись начинается с первого вызова [`levels`]
//! и заканчивается сама, когда вызовы прекращаются.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use wificam_core::signalgram::{Analyzer, Levels};

/// Столько времени после последнего вызова микрофон ещё открыт.
const IDLE: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_secs(3);

struct Capture {
    levels: Levels,
    wanted: Instant,
    started: Instant,
    /// Когда в последний раз приходил звук.
    heard: Option<Instant>,
}

/// Ключ — имя микрофона из настроек.
static CAPTURES: LazyLock<Mutex<HashMap<String, Capture>>> = LazyLock::new(Default::default);

/// Текущие уровни микрофона `name`; пустое имя — микрофон по умолчанию.
pub fn levels(name: &str) -> Levels {
    // обычные тесты не должны включать микрофон
    if cfg!(test) && std::env::var_os("WIFICAM_MIC").is_none() {
        return Levels::default();
    }
    let now = Instant::now();
    let mut captures = CAPTURES.lock().unwrap();
    if let Some(c) = captures.get_mut(name) {
        c.wanted = now;
        return c.levels;
    }
    let capture = Capture { levels: Levels::default(), wanted: now, started: now, heard: None };
    captures.insert(name.into(), capture);
    let name = name.to_owned();
    std::thread::spawn(move || run(&name));
    Levels::default()
}

/// Микрофон открывают уже давно, а звука от него нет.
pub fn silent(name: &str) -> bool {
    let limit = Duration::from_secs(2);
    let captures = CAPTURES.lock().unwrap();
    captures.get(name).is_some_and(|c| c.heard.unwrap_or(c.started).elapsed() > limit)
}

fn run(name: &str) {
    let mut logged = false;
    while wanted(name) {
        if let Err(e) = system::record(name) {
            if let Some(c) = CAPTURES.lock().unwrap().get_mut(name) {
                c.levels = Levels::default();
            }
            if !logged {
                crate::log!("computer microphone: {e}");
                logged = true;
            }
            let retry = Instant::now() + RETRY_INTERVAL;
            while Instant::now() < retry && wanted(name) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// `false` — пора закрывать микрофон; запись о нём при этом удаляется.
fn wanted(name: &str) -> bool {
    let mut captures = CAPTURES.lock().unwrap();
    let wanted = captures.get(name).is_some_and(|c| c.wanted.elapsed() < IDLE);
    if !wanted {
        captures.remove(name);
    }
    wanted
}

/// Ещё нужен? В отличие от [`wanted`], ничего не меняет.
#[cfg_attr(not(any(windows, feature = "pipewire")), allow(dead_code))]
fn in_use(name: &str) -> bool {
    CAPTURES.lock().unwrap().get(name).is_some_and(|c| c.wanted.elapsed() < IDLE)
}

#[cfg_attr(not(any(windows, feature = "pipewire")), allow(dead_code))]
fn heard(name: &str, analyzer: &mut Analyzer, samples: impl IntoIterator<Item = i16>) {
    let levels = analyzer.push(samples);
    if let Some(c) = CAPTURES.lock().unwrap().get_mut(name) {
        c.heard = Some(Instant::now());
        c.levels = levels.unwrap_or(c.levels);
    }
}

/// Имена микрофонов. Может занять доли секунды.
pub fn devices() -> Vec<String> {
    system::devices().into_iter().filter(|d| !d.is_empty()).collect()
}

#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod system {
    use super::*;
    use crate::vcam::format_param;
    use pipewire as pw;
    use pw::spa::pod::Pod;
    use pw::spa::utils::Direction;
    use pw::stream::{StreamFlags, StreamRc};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use wificam_core::signalgram::RATE;

    /// (Название, имя узла) всех микрофонов.
    fn nodes() -> Result<Vec<(String, String)>, pw::Error> {
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        let found: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
        let f = found.clone();
        let _registry_listener = registry
            .add_listener_local()
            .global(move |object| {
                let Some(p) = object.props else { return };
                let class = p.get("media.class").unwrap_or_default();
                if class != "Audio/Source" && class != "Audio/Source/Virtual" {
                    return;
                }
                if let Some(name) = p.get("node.name") {
                    let title = p.get("node.description").unwrap_or(name);
                    f.borrow_mut().push((title.into(), name.into()));
                }
            })
            .register();
        let pending = core.sync(0)?;
        let (done, failed) = (mainloop.clone(), mainloop.clone());
        let _core_listener = core
            .add_listener_local()
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    done.quit();
                }
            })
            .error(move |_, _, _, _| failed.quit())
            .register();
        let ml = mainloop.clone();
        let timeout = mainloop.loop_().add_timer(move |_| ml.quit());
        timeout.update_timer(Some(Duration::from_secs(2)), None);
        mainloop.run();
        let nodes = found.take();
        Ok(nodes)
    }

    pub fn devices() -> Vec<String> {
        nodes().unwrap_or_default().into_iter().map(|(title, _)| title).collect()
    }

    /// Работает, пока уровни нужны (`Ok`) или пока есть связь с PipeWire (`Err`).
    pub fn record(name: &str) -> Result<(), pw::Error> {
        // нет такого микрофона — PipeWire подключит тот, что по умолчанию
        let target = match name {
            "" => None,
            _ => nodes()?.into_iter().find(|(title, _)| title == name).map(|(_, node)| node),
        };
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let lost = Rc::new(Cell::new(false));
        let (l, ml) = (lost.clone(), mainloop.clone());
        let _core_listener = core
            .add_listener_local()
            .error(move |id, _seq, _res, _msg| {
                if id == pw::core::PW_ID_CORE {
                    l.set(true);
                    ml.quit();
                }
            })
            .register();

        let mut props = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::NODE_NAME => "wificam-voice-graph",
            *pw::keys::NODE_DESCRIPTION => "WiFiCam",
            *pw::keys::NODE_LATENCY => "320/16000",
        };
        if let Some(t) = target {
            props.insert("target.object", t);
        }
        let stream = StreamRc::new(core, "wificam-voice-graph", props)?;
        let owner = name.to_owned();
        let _listener = stream
            .add_local_listener_with_user_data(Analyzer::default())
            .process(move |stream, analyzer| {
                let Some(mut b) = stream.dequeue_buffer() else { return };
                let Some(d) = b.datas_mut().first_mut() else { return };
                let (offset, size) = (d.chunk().offset() as usize, d.chunk().size() as usize);
                let Some(bytes) = d.data().and_then(|b| b.get(offset..offset + size)) else { return };
                let samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]));
                heard(&owner, analyzer, samples);
            })
            .register()?;
        let format = format_param(RATE);
        stream.connect(
            Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut [Pod::from_bytes(&format).expect("valid pod")],
        )?;

        let (owner, ml) = (name.to_owned(), mainloop.clone());
        let timer = mainloop.loop_().add_timer(move |_| {
            if !in_use(&owner) {
                ml.quit();
            }
        });
        let interval = Duration::from_millis(100);
        timer.update_timer(Some(interval), Some(interval));
        mainloop.run();
        if lost.get() {
            return Err(pw::Error::CreationFailed);
        }
        Ok(())
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::ptr::{addr_of, read_volatile};
    use wificam_core::signalgram::RATE;
    use windows::core::PSTR;
    use windows::Win32::Media::Audio::*;

    const BUFFERS: usize = 4;
    const SAMPLES: usize = RATE as usize / 50;
    const HEADER: u32 = size_of::<WAVEHDR>() as u32;

    pub fn devices() -> Vec<String> {
        // SAFETY: структура — на стеке, её размер передаётся.
        unsafe {
            (0..waveInGetNumDevs())
                .filter_map(|i| {
                    let mut caps = WAVEINCAPSW::default();
                    let ok = waveInGetDevCapsW(i as usize, &mut caps, size_of::<WAVEINCAPSW>() as u32) == 0;
                    let name = caps.szPname;
                    let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
                    // номер в списке — номер устройства, поэтому неудачные не выбрасываются
                    Some(if ok { String::from_utf16_lossy(&name[..len]) } else { String::new() })
                })
                .collect()
        }
    }

    /// Заголовок и его данные; Windows держит на них указатели, пока запись не закрыта.
    #[repr(C, align(8))]
    struct Buffer {
        header: WAVEHDR,
        samples: [i16; SAMPLES],
    }

    struct Input {
        handle: HWAVEIN,
        buffers: Vec<Buffer>,
    }

    impl Drop for Input {
        fn drop(&mut self) {
            // SAFETY: после `waveInReset` Windows возвращает все буферы.
            unsafe {
                waveInReset(self.handle);
                for b in &mut self.buffers {
                    waveInUnprepareHeader(self.handle, &mut b.header, HEADER);
                }
                waveInClose(self.handle);
            }
        }
    }

    fn check(what: &str, code: u32) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("{what}: {code}"))
        }
    }

    /// Работает, пока уровни нужны (`Ok`) или пока микрофон отвечает (`Err`).
    pub fn record(name: &str) -> Result<(), String> {
        let id = devices().iter().position(|d| !name.is_empty() && d == name);
        let id = id.map_or(WAVE_MAPPER, |i| i as u32);
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = HWAVEIN::default();
        // SAFETY: буферы не перемещаются, пока жив `Input`, а он закрывает запись раньше них.
        unsafe {
            check("waveInOpen", waveInOpen(Some(&mut handle), id, &format, None, None, CALLBACK_NULL))?;
            let new = || Buffer { header: WAVEHDR::default(), samples: [0; SAMPLES] };
            let mut input = Input { handle, buffers: (0..BUFFERS).map(|_| new()).collect() };
            for b in &mut input.buffers {
                b.header.lpData = PSTR(b.samples.as_mut_ptr().cast());
                b.header.dwBufferLength = (SAMPLES * 2) as u32;
                check("waveInPrepareHeader", waveInPrepareHeader(handle, &mut b.header, HEADER))?;
                check("waveInAddBuffer", waveInAddBuffer(handle, &mut b.header, HEADER))?;
            }
            check("waveInStart", waveInStart(handle))?;
            let mut analyzer = Analyzer::default();
            let mut last = Instant::now();
            // буферы возвращаются по очереди
            for i in (0..BUFFERS).cycle() {
                let b = input.buffers.as_mut_ptr().add(i);
                while read_volatile(addr_of!((*b).header.dwFlags)) & WHDR_DONE == 0 {
                    if !in_use(name) {
                        return Ok(());
                    }
                    if last.elapsed() > Duration::from_secs(1) {
                        return Err("no sound".into());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                last = Instant::now();
                let count = ((*b).header.dwBytesRecorded as usize / 2).min(SAMPLES);
                heard(name, &mut analyzer, (&(*b).samples)[..count].iter().copied());
                check("waveInAddBuffer", waveInAddBuffer(handle, &mut (*b).header, HEADER))?;
            }
        }
        Ok(())
    }
}

#[cfg(not(any(windows, all(target_os = "linux", feature = "pipewire"))))]
mod system {
    pub fn devices() -> Vec<String> {
        Vec::new()
    }

    pub fn record(_: &str) -> Result<(), &'static str> {
        Err("built without PipeWire")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `WIFICAM_MIC` — название микрофона; он должен звучать.
    #[test]
    #[ignore = "включает микрофон"]
    fn live_capture() {
        let name = std::env::var("WIFICAM_MIC").expect("WIFICAM_MIC");
        println!("{:?}", devices());
        assert!(devices().contains(&name));
        let mut loudest = Levels::default();
        for _ in 0..100 {
            let l = levels(&name);
            if l.level > loudest.level {
                loudest = l;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("{loudest:?}");
        assert!(loudest.level > 0.1 && !silent(&name));
        std::thread::sleep(IDLE + Duration::from_millis(500));
        assert!(CAPTURES.lock().unwrap().is_empty(), "микрофон закрыт");
    }
}
