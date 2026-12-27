//! Узел PipeWire типа Video/Source: виден программам с поддержкой камер PipeWire без root.

use super::{I420Renderer, Output};
use pipewire as pw;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::VideoFormat;
use pw::spa::param::ParamType;
use pw::spa::pod::{self, serialize::PodSerializer, Pod, Value};
use pw::spa::sys as spa_sys;
use pw::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};
use pw::stream::{StreamFlags, StreamRc, StreamState};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use wificam_core::convert::yuv420_len;

const RETRY_INTERVAL: Duration = Duration::from_secs(5);

pub fn run(out: &Arc<Output>) {
    pw::init();
    let mut logged = false;
    while !out.stopped() {
        let (size, fps) = (out.size(), out.fps());
        // Без PipeWire приложение работает через v4l2loopback, поэтому это не ошибка для пользователя.
        if let Err(e) = serve(out, size, fps) {
            if !logged {
                crate::log!("pipewire: {e}");
                logged = true;
            }
            out.sleep(RETRY_INTERVAL);
        }
    }
}

fn serialize(object: pod::Object) -> Vec<u8> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .expect("serialize to memory")
        .0
        .into_inner()
}

fn format_param(w: usize, h: usize, fps: u32) -> Vec<u8> {
    serialize(pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pod::property!(FormatProperties::VideoFormat, Id, VideoFormat::I420),
        pod::property!(
            FormatProperties::VideoSize,
            Rectangle,
            Rectangle { width: w as u32, height: h as u32 }
        ),
        pod::property!(FormatProperties::VideoFramerate, Fraction, Fraction { num: fps, denom: 1 }),
    ))
}

fn buffers_param(w: usize, h: usize) -> Vec<u8> {
    let int = |key, v: usize| pod::Property::new(key, Value::Int(v as i32));
    serialize(pod::Object {
        type_: spa_sys::SPA_TYPE_OBJECT_ParamBuffers,
        id: spa_sys::SPA_PARAM_Buffers,
        properties: vec![
            int(spa_sys::SPA_PARAM_BUFFERS_buffers, 4),
            int(spa_sys::SPA_PARAM_BUFFERS_blocks, 1),
            int(spa_sys::SPA_PARAM_BUFFERS_size, yuv420_len(w, h)),
            int(spa_sys::SPA_PARAM_BUFFERS_stride, w),
        ],
    })
}

/// Работает до остановки, смены размера (`Ok`) или потери связи с PipeWire (`Err`).
fn serve(out: &Arc<Output>, (w, h): (usize, usize), fps: u32) -> Result<(), pw::Error> {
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
        "wificam",
        pw::properties::properties! {
            *pw::keys::MEDIA_CLASS => "Video/Source",
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Camera",
            *pw::keys::NODE_NAME => "wificam",
            *pw::keys::NODE_DESCRIPTION => "WiFiCam (PipeWire)",
        },
    )?;

    // Обработчики PipeWire требуют 'static, поэтому кадры передаются через Arc.
    let frames = out.frames.clone();
    let _listener = stream
        .add_local_listener_with_user_data(I420Renderer::default())
        .param_changed(move |stream, _, id, param| {
            if param.is_some() && id == ParamType::Format.as_raw() {
                let bytes = buffers_param(w, h);
                if let Some(pod) = Pod::from_bytes(&bytes) {
                    let _ = stream.update_params(&mut [pod]);
                }
            }
        })
        .process(move |stream, renderer| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let len = yuv420_len(w, h);
            let size = match data.data() {
                Some(dst) if dst.len() >= len => {
                    renderer.render(&frames, w, h, &mut dst[..len]);
                    len
                }
                _ => 0,
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = w as i32;
            *chunk.size_mut() = size as u32;
        })
        .register()?;

    let format = format_param(w, h, fps);
    let mut params = [Pod::from_bytes(&format).expect("valid pod")];
    // Источник сам задаёт темп: граф запускается по нашему таймеру.
    stream.connect(Direction::Output, None, StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS, &mut params)?;

    let (o, ml, st) = (out.clone(), mainloop.clone(), stream.clone());
    let timer = mainloop.loop_().add_timer(move |_| {
        if o.stopped() || (o.size(), o.fps()) != ((w, h), fps) {
            ml.quit();
        } else if st.state() == StreamState::Streaming {
            let _ = st.trigger_process();
        }
    });
    let interval = Duration::from_nanos(1_000_000_000 / fps as u64);
    timer.update_timer(Some(interval), Some(interval));
    mainloop.run();

    if lost.get() {
        return Err(pw::Error::CreationFailed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::pipeline::FrameStore;
    use crate::vcam::Cameras;
    use pipewire as pw;
    use pw::stream::{StreamFlags, StreamRc};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// Подключается к нашей камере, как это делают программы, и получает из неё кадры.
    #[test]
    #[ignore = "нужен запущенный PipeWire"]
    fn live_pipewire_consumer() {
        const W: usize = 1280;
        const H: usize = 720;
        let frames = Arc::new(FrameStore::default());
        let mut nv12 = vec![200u8; W * H];
        nv12.extend([90u8, 160].repeat(W * H / 4));
        frames.publish(&mut nv12, W, H);
        let _cameras = Cameras::start(frames, Default::default(), (W as u32, H as u32));
        std::thread::sleep(Duration::from_millis(500));

        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).unwrap();
        let context = pw::context::ContextRc::new(&mainloop, None).unwrap();
        let core = context.connect_rc(None).unwrap();
        let props = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Camera",
            "target.object" => "wificam",
        };
        let stream = StreamRc::new(core, "wificam-test", props).unwrap();
        let got: Rc<RefCell<Vec<(Instant, Vec<u8>)>>> = Rc::default();
        let (g, ml) = (got.clone(), mainloop.clone());
        let _listener = stream
            .add_local_listener::<()>()
            .process(move |s, _| {
                let Some(mut b) = s.dequeue_buffer() else { return };
                let d = &mut b.datas_mut()[0];
                let len = d.chunk().size() as usize;
                let bytes = d.data().map(|x| x[..len].to_vec()).unwrap_or_default();
                g.borrow_mut().push((Instant::now(), bytes));
                if g.borrow().len() == 45 {
                    ml.quit();
                }
            })
            .register()
            .unwrap();
        let format = super::format_param(W, H, 30);
        stream
            .connect(
                pw::spa::utils::Direction::Input,
                None,
                StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
                &mut [pw::spa::pod::Pod::from_bytes(&format).unwrap()],
            )
            .unwrap();
        let ml = mainloop.clone();
        let timer = mainloop.loop_().add_timer(move |_| ml.quit());
        timer.update_timer(Some(Duration::from_secs(8)), None);
        mainloop.run();

        let got = got.borrow();
        assert_eq!(got.len(), 45, "frames received");
        let (_, f) = &got[30];
        assert_eq!(f.len(), W * H * 3 / 2);
        assert_eq!((f[0], f[W * H], f[W * H * 5 / 4]), (200, 90, 160));
        let fps = 34.0 / (got[44].0 - got[10].0).as_secs_f64();
        assert!((27.0..33.0).contains(&fps), "{fps} fps");
    }
}
