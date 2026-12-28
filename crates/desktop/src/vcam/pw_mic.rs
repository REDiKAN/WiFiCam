//! Виртуальный микрофон Linux: узел PipeWire типа Audio/Source. Его видят и программы,
//! работающие через PulseAudio (Discord, браузеры).

use super::Output;
use crate::audio::AudioBuffer;
use pipewire as pw;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::param::ParamType;
use pw::spa::pod::{self, serialize::PodSerializer, Pod, Value};
use pw::spa::sys as spa_sys;
use pw::spa::utils::{Direction, SpaTypes};
use pw::stream::{StreamFlags, StreamRc};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use wificam_core::proto::AUDIO_RATE;

const RETRY_INTERVAL: Duration = Duration::from_secs(5);

pub fn run(out: &Arc<Output>) {
    pw::init();
    let mut logged = false;
    while !out.stopped() {
        if !out.microphone() {
            out.sleep(Duration::from_millis(200));
        } else if let Err(e) = serve(out) {
            if !logged {
                crate::log!("pipewire microphone: {e}");
                logged = true;
            }
            out.sleep(RETRY_INTERVAL);
        }
    }
}

pub fn format_param(rate: u32) -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16LE);
    info.set_rate(rate);
    info.set_channels(1);
    let mut position = [0; spa_sys::SPA_AUDIO_MAX_CHANNELS as usize];
    position[0] = spa_sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let object = pod::Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .expect("serialize to memory")
        .0
        .into_inner()
}

fn fill(buffer: &AudioBuffer, samples: &mut Vec<i16>, bytes: &mut [u8]) {
    samples.resize(bytes.len() / 2, 0);
    buffer.pull(samples);
    for (b, s) in bytes.chunks_exact_mut(2).zip(samples) {
        b.copy_from_slice(&s.to_le_bytes());
    }
}

/// Работает до остановки, выключения звука (`Ok`) или потери связи с PipeWire (`Err`).
fn serve(out: &Arc<Output>) -> Result<(), pw::Error> {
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

    let stream = StreamRc::new(
        core.clone(),
        "wificam-mic",
        pw::properties::properties! {
            *pw::keys::MEDIA_CLASS => "Audio/Source",
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::NODE_NAME => "wificam-mic",
            *pw::keys::NODE_DESCRIPTION => super::MIC_NAME,
            *pw::keys::NODE_VIRTUAL => "true",
            // не становиться микрофоном по умолчанию вместо настоящего
            "priority.session" => "1",
        },
    )?;
    let buffer = out.audio.clone();
    let _listener = stream
        .add_local_listener_with_user_data(Vec::<i16>::new())
        .process(move |stream, samples| {
            // Обёртка не сообщает, сколько данных нужно графу, а полный буфер — это лишняя задержка.
            // SAFETY: буфер принадлежит нам между dequeue и queue; указатели проверяются,
            // длина среза — размер отображённой области.
            unsafe {
                let raw = stream.dequeue_raw_buffer();
                let Some(b) = raw.as_ref() else { return };
                if let Some(data) = b.buffer.as_ref().and_then(|b| b.datas.as_mut()) {
                    if let (false, Some(chunk)) = (data.data.is_null(), data.chunk.as_mut()) {
                        let max = data.maxsize as usize;
                        let wanted = if b.requested == 0 { max } else { b.requested as usize * 2 };
                        let len = wanted.min(max) & !1;
                        fill(&buffer, samples, std::slice::from_raw_parts_mut(data.data.cast(), len));
                        (chunk.offset, chunk.stride, chunk.size) = (0, 2, len as u32);
                    }
                }
                stream.queue_raw_buffer(raw);
            }
        })
        .register()?;

    let format = format_param(AUDIO_RATE);
    let mut params = [Pod::from_bytes(&format).expect("valid pod")];
    stream.connect(Direction::Output, None, StreamFlags::MAP_BUFFERS, &mut params)?;

    let (o, ml) = (out.clone(), mainloop.clone());
    let timer = mainloop.loop_().add_timer(move |_| {
        if o.stopped() || !o.microphone() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vcam::Cameras;
    use std::cell::RefCell;

    /// Подключается к микрофону, как это делают программы, и получает из него звук.
    #[test]
    #[ignore = "нужен запущенный PipeWire"]
    fn live_microphone_consumer() {
        let audio = Arc::new(AudioBuffer::default());
        let cameras = Cameras::start(Default::default(), audio.clone(), (640, 360));
        cameras.output.set_microphone(true);
        std::thread::sleep(Duration::from_millis(700));
        let feed = std::thread::spawn(move || {
            for _ in 0..100 {
                audio.push(&[8000; 960]);
                std::thread::sleep(Duration::from_millis(20));
            }
        });

        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).unwrap();
        let context = pw::context::ContextRc::new(&mainloop, None).unwrap();
        let core = context.connect_rc(None).unwrap();
        let props = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            "target.object" => "wificam-mic",
            "node.dont-reconnect" => "true",
        };
        let stream = StreamRc::new(core, "wificam-mic-test", props).unwrap();
        let got: Rc<RefCell<Vec<i16>>> = Rc::default();
        let (g, ml) = (got.clone(), mainloop.clone());
        let _listener = stream
            .add_local_listener::<()>()
            .process(move |s, _| {
                let Some(mut b) = s.dequeue_buffer() else { return };
                let d = &mut b.datas_mut()[0];
                let len = d.chunk().size() as usize;
                let bytes = d.data().map(|x| x[..len].to_vec()).unwrap_or_default();
                g.borrow_mut().extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                if g.borrow().len() > 48_000 {
                    ml.quit();
                }
            })
            .register()
            .unwrap();
        let format = format_param(AUDIO_RATE);
        stream
            .connect(
                Direction::Input,
                None,
                StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
                &mut [Pod::from_bytes(&format).unwrap()],
            )
            .unwrap();
        let ml = mainloop.clone();
        let timer = mainloop.loop_().add_timer(move |_| ml.quit());
        timer.update_timer(Some(Duration::from_secs(5)), None);
        mainloop.run();
        feed.join().unwrap();

        let got = got.borrow();
        assert!(got.len() > 48_000, "{} samples", got.len());
        let loud = got.iter().filter(|s| (7900..8100).contains(*s)).count();
        assert!(loud * 10 > got.len() * 8, "{loud} of {}", got.len());
    }
}
