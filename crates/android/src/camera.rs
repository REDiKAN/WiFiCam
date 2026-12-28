//! Поток камеры: выбор объектива, запуск съёмки в кодировщик, зум, фонарик, фокус, экспозиция.

use crate::encoder::{Encoder, EncoderInfo, Packet, Video};
use crate::ffi::{self, CameraError, Capture, DeviceLost, Manager, Metadata, Sensor, Tag};
use ndk_sys::*;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wificam_core::camera::*;
use wificam_core::lang::Lang;
use wificam_core::proto::{
    CameraSide, Choice, Codec, Effect, Flicker, ManualExposure, ManualFocus, Processing, Tuning,
    WhiteBalance, SIZES,
};

/// Через сколько после тапа вернуться к непрерывному автофокусу.
const FOCUS_HOLD: Duration = Duration::from_millis(1500);
const PIXEL_FORMAT_PRIVATE: i32 = 0x22;
const MIN_ZOOM_RATIO_SDK: i32 = 30;

type AeMode = acamera_metadata_enum_acamera_control_ae_mode;
type AfMode = acamera_metadata_enum_acamera_control_af_mode;
type AfTrigger = acamera_metadata_enum_acamera_control_af_trigger;
type VideoStabilization = acamera_metadata_enum_acamera_control_video_stabilization_mode;
type Ois = acamera_metadata_enum_acamera_lens_optical_stabilization_mode;
type FlashMode = acamera_metadata_enum_acamera_flash_mode;

#[derive(Clone, Debug)]
pub struct Params {
    pub side: CameraSide,
    pub size: (i32, i32),
    pub fps: i32,
    pub bitrate: i32,
    pub display_degrees: i32,
    pub sdk: i32,
    pub lang: Lang,
    /// Кодек, который просит ПК.
    pub codec: Codec,
    pub encoders: Vec<EncoderInfo>,
}

impl Params {
    /// Кодировщики, которые стоит попробовать: желаемый, затем H.264.
    fn candidates(&self) -> Vec<EncoderInfo> {
        let mut list = vec![self.codec, Codec::H264];
        list.dedup();
        list.iter().filter_map(|c| self.encoders.iter().find(|e| e.codec == *c)).cloned().collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Starting,
    Streaming,
    Error(String),
}

/// Полное состояние камеры — всё, что телефон сообщает в STATUS.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub phase: Phase,
    pub side: CameraSide,
    pub codec: Codec,
    pub codecs: Vec<Codec>,
    pub bitrate: i32,
    /// Размеры из `SIZES` и наибольшая частота для каждого.
    pub sizes: Vec<(u32, u32, u32)>,
    pub size: (i32, i32),
    pub rotation: i32,
    pub zoom: f64,
    pub zoom_range: (f64, f64),
    pub torch_available: bool,
    pub torch: bool,
    pub focus_supported: bool,
    pub exposure: f64,
    pub exposure_range: (f64, f64),
    pub exposure_step: f64,
    pub white_balance: WhiteBalance,
    pub white_balances: Vec<WhiteBalance>,
    /// `None` — камера так не умеет (здесь и в двух следующих).
    pub exposure_lock: Option<bool>,
    pub focus_lock: Option<bool>,
    pub stabilization: Option<bool>,
    pub tuning: Tuning,
}

impl State {
    fn new(params: &Params) -> Self {
        Self {
            phase: Phase::Starting,
            side: params.side,
            codec: params.candidates().first().map_or(Codec::H264, |e| e.codec),
            codecs: params.encoders.iter().map(|e| e.codec).collect(),
            bitrate: params.bitrate,
            sizes: Vec::new(),
            size: (0, 0),
            rotation: 0,
            zoom: 1.0,
            zoom_range: (1.0, 8.0),
            torch_available: false,
            torch: false,
            focus_supported: false,
            exposure: 0.0,
            exposure_range: (0.0, 0.0),
            exposure_step: 0.0,
            white_balance: WhiteBalance::Auto,
            white_balances: Vec::new(),
            exposure_lock: None,
            focus_lock: None,
            stabilization: None,
            tuning: Tuning::default(),
        }
    }
}

pub trait Events: Send + Sync + 'static {
    fn packet(&self, packet: Packet);
    fn state(&self, state: &State);
}

pub enum Command {
    Zoom(f64),
    Torch(bool),
    Focus(f64, f64),
    ResetFocus,
    Exposure(f64),
    WhiteBalance(WhiteBalance),
    ExposureLock(bool),
    FocusLock(bool),
    Stabilization(bool),
    ManualExposure { enabled: bool, iso: Option<u32>, shutter: Option<u32> },
    ManualFocus { enabled: bool, distance: Option<f64> },
    Flicker(Flicker),
    NoiseReduction(Processing),
    Sharpness(Processing),
    Effect(Effect),
    Bitrate(i32),
}

enum Message {
    Command(Command),
    Lost(DeviceLost),
    Stop,
}

/// Работающая камера. При уничтожении останавливается и дожидается закрытия устройства.
pub struct Camera {
    tx: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl Camera {
    pub fn start(params: Params, events: Arc<dyn Events>) -> Self {
        let (tx, rx) = mpsc::channel();
        let lost = forward_lost(tx.clone());
        let thread = thread::Builder::new()
            .name("camera".into())
            .spawn(move || Worker::new(params, events, lost).run(rx))
            .expect("spawn camera thread");
        Self { tx, thread: Some(thread) }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Message::Command(cmd));
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// События устройства приходят из потока NDK отдельным каналом и вливаются в общий.
fn forward_lost(tx: Sender<Message>) -> Sender<DeviceLost> {
    let (ltx, lrx) = mpsc::channel::<DeviceLost>();
    thread::Builder::new()
        .name("camera-events".into())
        .spawn(move || {
            for e in lrx {
                if tx.send(Message::Lost(e)).is_err() {
                    break;
                }
            }
        })
        .expect("spawn camera events thread");
    ltx
}

/// Способ зума на выбранной камере.
#[derive(Clone, Copy, PartialEq)]
enum ZoomMode {
    /// Телефон сам переключает объективы (Android 11+); значение — реальный минимум.
    Ratio { min: f64, max: f64 },
    /// Центральный кроп активного массива.
    Crop,
}

struct Active {
    // порядок полей важен: камера закрывается раньше кодировщика
    capture: Capture,
    encoder: Encoder,
    session: usize,
    lens: Lens,
    zoom_mode: ZoomMode,
    crop: Option<Rect>,
    af_mode: Option<AfMode>,
    af_trigger: Option<AfMode>,
    /// Максимум областей замера: (AE, AF).
    max_regions: (i32, i32),
    exposure_steps: (i32, i32),
    exposure_step: f64,
    focus_until: Option<Instant>,
    /// Баланс белого можно зафиксировать вместе с экспозицией.
    awb_lock: bool,
    video_stabilization: bool,
    ois: bool,
    /// Длительность кадра: в ручном режиме её задаём мы, а не автоэкспозиция.
    frame_ns: i64,
    /// Исходные значения запроса: часть камер учитывает их и при автоэкспозиции.
    auto_sensor: Option<Sensor>,
}

struct Worker {
    params: Params,
    events: Arc<dyn Events>,
    lost: Sender<DeviceLost>,
    manager: Option<Manager>,
    lenses: Vec<Lens>,
    failed: HashSet<String>,
    state: State,
    active: Option<Active>,
    /// Выбор пользователя: сохраняется при смене объектива.
    white_balance: WhiteBalance,
    stabilization: bool,
    tuning: Tuning,
    /// Камеру забрало другое приложение: когда попробовать снова.
    retry_at: Option<Instant>,
}

const RETRY: Duration = Duration::from_secs(5);

fn next_session() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn round_to(v: f64, scale: f64) -> f64 {
    (v * scale).round() / scale
}

impl Worker {
    fn new(params: Params, events: Arc<dyn Events>, lost: Sender<DeviceLost>) -> Self {
        let state = State::new(&params);
        Self {
            params,
            events,
            lost,
            manager: Manager::new(),
            lenses: Vec::new(),
            failed: HashSet::new(),
            state,
            active: None,
            white_balance: WhiteBalance::Auto,
            stabilization: false,
            tuning: Tuning::default(),
            retry_at: None,
        }
    }

    fn run(mut self, rx: Receiver<Message>) {
        self.restart(None);
        loop {
            let deadline = self.active.as_ref().and_then(|a| a.focus_until).or(self.retry_at);
            let msg = match deadline {
                Some(t) => match rx.recv_timeout(t.saturating_duration_since(Instant::now())) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => {
                        if self.retry_at.take().is_some() {
                            self.restart(None);
                            if self.active.is_none() {
                                self.retry_at = Some(Instant::now() + RETRY);
                            }
                        } else {
                            self.finish_focus();
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => m,
                    Err(_) => break,
                },
            };
            match msg {
                Message::Command(c) => self.command(c),
                Message::Lost(e) => self.device_lost(e),
                Message::Stop => break,
            }
        }
    }

    fn command(&mut self, cmd: Command) {
        let result = match cmd {
            Command::Zoom(z) => self.set_zoom(z),
            Command::Torch(on) => self.set_torch(on),
            Command::Focus(x, y) => self.focus_at(x, y),
            Command::ResetFocus => self.reset_focus(),
            Command::Exposure(ev) => self.set_exposure(ev),
            Command::WhiteBalance(mode) => self.set_white_balance(mode),
            Command::ExposureLock(locked) => self.lock_exposure(locked),
            Command::FocusLock(locked) => self.lock_focus(locked),
            Command::Stabilization(on) => self.set_stabilization(on),
            Command::ManualExposure { enabled, iso, shutter } => {
                self.set_manual_exposure(enabled, iso, shutter)
            }
            Command::ManualFocus { enabled, distance } => self.set_manual_focus(enabled, distance),
            Command::Flicker(mode) => self.set_mode(
                Tag::ACAMERA_CONTROL_AE_ANTIBANDING_MODE,
                |t| &mut t.flicker,
                mode,
                mode.android_mode(),
            ),
            Command::NoiseReduction(mode) => self.set_mode(
                Tag::ACAMERA_NOISE_REDUCTION_MODE,
                |t| &mut t.noise_reduction,
                mode,
                mode.android_mode(),
            ),
            Command::Sharpness(mode) => {
                self.set_mode(Tag::ACAMERA_EDGE_MODE, |t| &mut t.sharpness, mode, mode.android_mode())
            }
            Command::Effect(mode) => {
                self.set_mode(Tag::ACAMERA_CONTROL_EFFECT_MODE, |t| &mut t.effect, mode, mode.android_mode())
            }
            Command::Bitrate(bitrate) => {
                self.params.bitrate = bitrate;
                self.state.bitrate = bitrate;
                if let Some(a) = &self.active {
                    a.encoder.set_bitrate(bitrate);
                }
                Ok(())
            }
        };
        if let Err(e) = result {
            // поток видео важнее отдельной настройки
            log::warn!("camera command: {e}");
        }
        if self.active.is_some() {
            self.report();
        }
    }

    fn report(&self) {
        self.events.state(&self.state);
    }

    fn fail(&mut self, message: String) {
        log::error!("{message}");
        self.active = None;
        let zoom = (self.state.zoom, self.state.zoom_range);
        self.state = State { phase: Phase::Error(message), ..State::new(&self.params) };
        (self.state.zoom, self.state.zoom_range) = zoom;
        self.report();
    }

    fn device_lost(&mut self, e: DeviceLost) {
        if self.active.as_ref().is_none_or(|a| a.session != e.session) {
            return;
        }
        let lang = self.params.lang;
        self.fail(match e.error {
            None => lang.pick("Камера отключена", "The camera was disconnected").into(),
            Some(code) => format!("{} ({code})", lang.pick("Ошибка камеры", "Camera error")),
        });
        self.retry_at = Some(Instant::now() + RETRY);
    }

    // ------------------------------------------------------------ запуск

    /// Запускает съёмку, при отказе дополнительного объектива переходя на другой.
    fn restart(&mut self, lens_id: Option<String>) {
        self.active = None;
        let lang = self.params.lang;
        let zoom = (self.state.zoom, self.state.zoom_range);
        self.state = State::new(&self.params);
        (self.state.zoom, self.state.zoom_range) = zoom;
        self.report();

        let mut wanted = lens_id;
        loop {
            self.lenses = self.resolve_lenses();
            let lens = wanted
                .take()
                .and_then(|id| self.lenses.iter().find(|l| l.id == id))
                .or_else(|| lens_for_zoom(&self.lenses, self.state.zoom))
                .cloned();
            let Some(lens) = lens else {
                return self.fail(lang.pick("Камера не найдена", "No camera found").into());
            };
            match self.open(&lens) {
                Ok(active) => {
                    self.active = Some(active);
                    self.state.phase = Phase::Streaming;
                    log::info!("streaming: {:?}", self.state);
                    return self.report();
                }
                Err(e) if !lens.is_primary => {
                    log::warn!("lens {} is unusable: {e}", lens.id);
                    self.failed.insert(lens.id);
                }
                Err(e) => {
                    let what = lang.pick("Ошибка запуска камеры", "Cannot start the camera");
                    return self.fail(format!("{what}: {e}"));
                }
            }
        }
    }

    /// Объективы нужной стороны: камеры из списка и физические камеры логических.
    /// Основной — первая камера этой стороны (или любая, если такой нет).
    fn resolve_lenses(&self) -> Vec<Lens> {
        let Some(manager) = &self.manager else { return Vec::new() };
        let want = facing_value(self.params.side);
        let cameras: Vec<(CString, Metadata)> = manager
            .camera_ids()
            .into_iter()
            .filter_map(|id| Some((id.clone(), manager.characteristics(&id).ok()?)))
            .collect();
        let side: Vec<&(CString, Metadata)> = match cameras.iter().any(|(_, m)| facing(m) == Some(want)) {
            true => cameras.iter().filter(|(_, m)| facing(m) == Some(want)).collect(),
            false => cameras.iter().take(1).collect(),
        };
        let Some((primary_id, primary)) = side.first() else { return Vec::new() };
        // без фокусного расстояния считаем основной объектив единственным
        let base = focal(primary).unwrap_or(1.0);

        let mut out: Vec<Lens> = Vec::new();
        let mut add = |id: &CStr, m: &Metadata| {
            let id = id.to_string_lossy().into_owned();
            let is_primary = id.as_bytes() == primary_id.as_bytes();
            if self.failed.contains(&id) || out.iter().any(|l| l.id == id) {
                return;
            }
            let factor = if is_primary { 1.0 } else { focal(m).map_or(0.0, |f| f / base) };
            if !(factor.is_finite() && factor > 0.0) {
                return;
            }
            let active_array = active_array(m);
            let max =
                m.f32s(Tag::ACAMERA_SCALER_AVAILABLE_MAX_DIGITAL_ZOOM).first().map_or(1.0, |&z| z as f64);
            let max_digital = if active_array.is_some() { max.max(1.0) } else { 1.0 };
            out.push(Lens { id, factor, max_digital, active_array, is_primary });
        };
        for (id, m) in &side {
            add(id, m);
        }
        // Если телефон сам переключает объективы, отдельные камеры не нужны.
        if matches!(self.ratio_range(primary), Some((min, _)) if min < 0.99) {
            out.retain(|l| l.is_primary);
            return out;
        }
        // Скрытые объективы логической камеры: с ZOOM_RATIO ими управляет сама система,
        // а открыть их напрямую обычно нельзя.
        for (_, m) in side.iter().filter(|(_, m)| self.ratio_range(m).is_none()) {
            let ids = m.u8s(Tag::ACAMERA_LOGICAL_MULTI_CAMERA_PHYSICAL_IDS);
            for id in ids.split(|&b| b == 0).filter(|id| !id.is_empty()) {
                let Ok(id) = CString::new(id) else { continue };
                if let Ok(m) = manager.characteristics(&id) {
                    add(&id, &m);
                }
            }
        }
        out
    }

    fn ratio_range(&self, m: &Metadata) -> Option<(f64, f64)> {
        if self.params.sdk < MIN_ZOOM_RATIO_SDK {
            return None;
        }
        match *m.f32s(Tag::ACAMERA_CONTROL_ZOOM_RATIO_RANGE) {
            [min, max] if min > 0.0 && max > min => Some((min as f64, max as f64)),
            _ => None,
        }
    }

    fn open(&mut self, lens: &Lens) -> Result<Active, String> {
        let p = self.params.clone();
        let manager = self.manager.as_ref().ok_or("no camera service")?;
        let id = CString::new(lens.id.as_str()).map_err(|e| e.to_string())?;
        let m = manager.characteristics(&id).map_err(|e| e.to_string())?;

        let configs = m.i32s(Tag::ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS);
        let sizes: Vec<(i32, i32)> = configs
            .chunks_exact(4)
            .filter(|c| c[0] == PIXEL_FORMAT_PRIVATE && c[3] == 0)
            .map(|c| (c[1], c[2]))
            .collect();
        let fps: Vec<(i32, i32)> = m
            .i32s(Tag::ACAMERA_CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            .chunks_exact(2)
            .map(|r| (r[0], r[1]))
            .collect();
        let durations = m.i64s(Tag::ACAMERA_SCALER_AVAILABLE_MIN_FRAME_DURATIONS);
        let fps_for = |size: (i32, i32)| {
            let entry = durations.chunks_exact(4).find(|d| {
                d[0] == PIXEL_FORMAT_PRIVATE as i64 && (d[1], d[2]) == (size.0 as i64, size.1 as i64)
            });
            max_fps(entry.map(|d| d[3]), &fps)
        };
        self.state.sizes = SIZES
            .into_iter()
            .map(|(w, h)| (w as i32, h as i32))
            .filter(|s| sizes.contains(s))
            .map(|s| (s.0 as u32, s.1 as u32, fps_for(s) as u32))
            .collect();
        let size = choose_size(&sizes, p.size)
            .ok_or(p.lang.pick("нет подходящего размера кадра", "no suitable frame size"))?;

        // Зум: один основной объектив с ZOOM_RATIO либо набор объективов с кропом.
        let zoom_mode = match self.ratio_range(&m) {
            Some((min, max)) if self.lenses.len() == 1 => {
                self.state.zoom_range = ratio_zoom_range(min, max);
                ZoomMode::Ratio { min, max }
            }
            _ => {
                self.state.zoom_range = zoom_range(&self.lenses);
                ZoomMode::Crop
            }
        };
        let (zmin, zmax) = self.state.zoom_range;
        self.state.zoom = self.state.zoom.clamp(zmin, zmax);

        let front = facing(&m).map_or(p.side == CameraSide::Front, |f| f == facing_value(CameraSide::Front));
        let orientation = m.i32s(Tag::ACAMERA_SENSOR_ORIENTATION).first().copied().unwrap_or(0);
        self.state.side = if front { CameraSide::Front } else { CameraSide::Back };
        self.state.size = size;
        self.state.rotation = stream_rotation(orientation, p.display_degrees, front);
        self.state.torch_available = !front && m.u8s(Tag::ACAMERA_FLASH_INFO_AVAILABLE).first() == Some(&1);
        self.state.torch = false;

        let af_modes = m.u8s(Tag::ACAMERA_CONTROL_AF_AVAILABLE_MODES);
        let first_af = |list: &[AfMode]| list.iter().copied().find(|a| af_modes.contains(&(a.0 as u8)));
        let af_mode = first_af(&[
            AfMode::ACAMERA_CONTROL_AF_MODE_CONTINUOUS_VIDEO,
            AfMode::ACAMERA_CONTROL_AF_MODE_CONTINUOUS_PICTURE,
            AfMode::ACAMERA_CONTROL_AF_MODE_AUTO,
            AfMode::ACAMERA_CONTROL_AF_MODE_MACRO,
            AfMode::ACAMERA_CONTROL_AF_MODE_EDOF,
        ]);
        let af_trigger =
            first_af(&[AfMode::ACAMERA_CONTROL_AF_MODE_AUTO, AfMode::ACAMERA_CONTROL_AF_MODE_MACRO]);
        self.state.focus_supported = af_mode.is_some();
        let max_regions = match *m.i32s(Tag::ACAMERA_CONTROL_MAX_REGIONS) {
            [ae, _awb, af] => (ae, af),
            _ => (0, 0),
        };

        let step = m.rational(Tag::ACAMERA_CONTROL_AE_COMPENSATION_STEP).filter(|s| *s > 0.0);
        let (exposure_steps, exposure_step) = match (m.i32s(Tag::ACAMERA_CONTROL_AE_COMPENSATION_RANGE), step)
        {
            (&[lo, hi], Some(step)) if lo < hi => ((lo, hi), step),
            _ => ((0, 0), 0.0),
        };
        let ev = |steps: i32| round_to(steps as f64 * exposure_step, 1000.0);
        self.state.exposure = 0.0;
        self.state.exposure_range = (ev(exposure_steps.0), ev(exposure_steps.1));
        self.state.exposure_step = round_to(exposure_step, 1000.0);

        let ois = m
            .u8s(Tag::ACAMERA_LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
            .contains(&(Ois::ACAMERA_LENS_OPTICAL_STABILIZATION_MODE_ON.0 as u8));
        let video_stabilization = m
            .u8s(Tag::ACAMERA_CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES)
            .contains(&(VideoStabilization::ACAMERA_CONTROL_VIDEO_STABILIZATION_MODE_ON.0 as u8));
        self.state.stabilization = (ois || video_stabilization).then_some(self.stabilization);
        let awb_modes = m.u8s(Tag::ACAMERA_CONTROL_AWB_AVAILABLE_MODES);
        self.state.white_balances =
            WhiteBalance::ALL.into_iter().filter(|w| awb_modes.contains(&w.android_mode())).collect();
        self.state.white_balance =
            Some(self.white_balance).filter(|w| self.state.white_balances.contains(w)).unwrap_or_default();
        let has = |tag| m.u8s(tag).first() == Some(&1);
        self.state.exposure_lock = has(Tag::ACAMERA_CONTROL_AE_LOCK_AVAILABLE).then_some(false);
        let awb_lock = has(Tag::ACAMERA_CONTROL_AWB_LOCK_AVAILABLE);
        self.state.focus_lock = af_trigger.map(|_| false);
        self.state.tuning = tuning(&m, &self.tuning);
        ffi::forget_measured();

        let session = next_session();
        let device = manager.open(&id, session, self.lost.clone()).map_err(|e| e.to_string())?;
        // не каждый кодировщик справляется с большим кадром — тогда 1080p
        let mut attempts = vec![size];
        attempts.extend(choose_size(&sizes, (1920, 1080)).filter(|s| *s != size));
        let mut last = String::new();
        let mut started = None;
        for size in attempts {
            let rate = p.fps.min(fps_for(size));
            let range = choose_fps_range(&fps, rate);
            let video =
                Video { size, fps: rate, bitrate: p.bitrate, drop_extra: range.is_some_and(|r| r.1 > rate) };
            let events = self.events.clone();
            self.state.size = size;
            // ПК должен узнать кодек раньше, чем получит первые данные
            let on_codec = |codec| {
                if self.state.codec != codec {
                    self.state.codec = codec;
                    self.events.state(&self.state);
                }
            };
            match Encoder::start(&p.candidates(), &video, on_codec, move |pkt| events.packet(pkt)) {
                Ok((encoder, window)) => {
                    log::info!("{video:?} {range:?}");
                    started = Some((encoder, window, range, rate));
                    break;
                }
                Err(e) => last = e,
            }
        }
        let (encoder, window, fps_range, rate) = started.ok_or(last)?;
        let frame_ns = 1_000_000_000 / rate.max(1) as i64;
        if let Some(e) = &mut self.state.tuning.manual_exposure {
            // более длинная выдержка снизила бы частоту кадров
            e.shutter_max = e.shutter_max.min((frame_ns / 1000) as u32).max(e.shutter_min);
            e.set(e.iso, e.shutter);
        }

        let configure = || -> Result<Active, CameraError> {
            let mut c = Capture::new(device, window)?;
            c.set_u8(
                Tag::ACAMERA_CONTROL_MODE,
                acamera_metadata_enum_acamera_control_mode::ACAMERA_CONTROL_MODE_AUTO.0,
            )?;
            c.set_u8(Tag::ACAMERA_CONTROL_AE_MODE, AeMode::ACAMERA_CONTROL_AE_MODE_ON.0)?;
            c.set_u8(Tag::ACAMERA_CONTROL_AWB_MODE, self.state.white_balance.android_mode() as u32)?;
            if let Some(af) = af_mode {
                c.set_u8(Tag::ACAMERA_CONTROL_AF_MODE, af.0)?;
            }
            if let Some((lo, hi)) = fps_range {
                c.set_i32s(Tag::ACAMERA_CONTROL_AE_TARGET_FPS_RANGE, &[lo, hi])?;
            }
            let auto_sensor = c.sensor();
            let mut active = Active {
                capture: c,
                encoder,
                session,
                lens: lens.clone(),
                zoom_mode,
                crop: None,
                af_mode,
                af_trigger,
                max_regions,
                exposure_steps,
                exposure_step,
                focus_until: None,
                awb_lock,
                video_stabilization,
                ois,
                frame_ns,
                auto_sensor,
            };
            active.write_tuning(&self.state.tuning)?;
            active.write_stabilization(self.state.stabilization == Some(true))?;
            active.write_zoom(self.state.zoom)?;
            active.capture.start()?;
            Ok(active)
        };
        configure().map_err(|e| e.to_string())
    }

    // ------------------------------------------------------------ управление

    fn set_zoom(&mut self, z: f64) -> Result<(), CameraError> {
        let (min, max) = self.state.zoom_range;
        if !z.is_finite() {
            return Ok(());
        }
        let z = z.clamp(min, max);
        let Some(active) = &mut self.active else { return Ok(()) };
        let target = lens_for_zoom(&self.lenses, z).map(|l| l.id.clone());
        if target.as_ref().is_some_and(|id| *id != active.lens.id) {
            self.state.zoom = z;
            self.restart(target);
            return Ok(());
        }
        active.write_zoom(z)?;
        active.capture.apply()?;
        self.state.zoom = z;
        Ok(())
    }

    fn set_torch(&mut self, on: bool) -> Result<(), CameraError> {
        let Some(active) = self.active.as_mut().filter(|_| self.state.torch_available) else { return Ok(()) };
        let mode = if on { FlashMode::ACAMERA_FLASH_MODE_TORCH } else { FlashMode::ACAMERA_FLASH_MODE_OFF };
        active.capture.set_u8(Tag::ACAMERA_FLASH_MODE, mode.0)?;
        active.capture.apply()?;
        self.state.torch = on;
        Ok(())
    }

    /// Фокус и замер экспозиции в точке (0..1) сырого кадра.
    fn focus_at(&mut self, x: f64, y: f64) -> Result<(), CameraError> {
        let Some(active) = &mut self.active else { return Ok(()) };
        let Some(array) = active.lens.active_array.filter(|_| x.is_finite() && y.is_finite()) else {
            return Ok(());
        };
        // тап просит автофокус в точке, поэтому ручной фокус выключается
        leave_manual_focus(active, &mut self.state.tuning, &mut self.tuning)?;
        let visible = visible_region(active.crop.unwrap_or(array), self.state.size);
        active.set_regions(metering_rect(array, visible, x, y))?;
        if active.max_regions.1 > 0 {
            if let Some(mode) = active.af_trigger {
                // Одиночный автофокус; к непрерывному вернёмся через FOCUS_HOLD.
                active.capture.set_u8(Tag::ACAMERA_CONTROL_AF_MODE, mode.0)?;
                active.capture.apply()?;
                active.trigger(AfTrigger::ACAMERA_CONTROL_AF_TRIGGER_START)?;
                // зафиксированный фокус переходит на новую точку и там остаётся
                let locked = self.state.focus_lock == Some(true);
                active.focus_until = (!locked).then(|| Instant::now() + FOCUS_HOLD);
                return Ok(());
            }
        }
        active.capture.apply()
    }

    fn finish_focus(&mut self) {
        if let Some(active) = &mut self.active {
            if let Err(e) = active.continuous_focus().and_then(|()| active.capture.apply()) {
                log::warn!("focus: {e}");
            }
        }
    }

    fn reset_focus(&mut self) -> Result<(), CameraError> {
        let Some(active) = &mut self.active else { return Ok(()) };
        leave_manual_focus(active, &mut self.state.tuning, &mut self.tuning)?;
        if let Some(array) = active.lens.active_array {
            active.set_regions(array)?;
        }
        let locked = self.state.focus_lock.as_mut().is_some_and(std::mem::take);
        if locked || active.focus_until.is_some() {
            active.trigger(AfTrigger::ACAMERA_CONTROL_AF_TRIGGER_CANCEL)?;
        }
        active.continuous_focus()?;
        active.capture.apply()
    }

    fn set_white_balance(&mut self, mode: WhiteBalance) -> Result<(), CameraError> {
        let Some(active) = self.active.as_mut().filter(|_| self.state.white_balances.contains(&mode)) else {
            return Ok(());
        };
        active.capture.set_u8(Tag::ACAMERA_CONTROL_AWB_MODE, mode.android_mode() as u32)?;
        active.capture.apply()?;
        (self.white_balance, self.state.white_balance) = (mode, mode);
        Ok(())
    }

    /// Вместе с экспозицией фиксирует и баланс белого: иначе цвет продолжал бы меняться.
    fn lock_exposure(&mut self, locked: bool) -> Result<(), CameraError> {
        let Some(active) = self.active.as_mut().filter(|_| self.state.exposure_lock.is_some()) else {
            return Ok(());
        };
        active.capture.set_u8(Tag::ACAMERA_CONTROL_AE_LOCK, locked as u32)?;
        if active.awb_lock {
            active.capture.set_u8(Tag::ACAMERA_CONTROL_AWB_LOCK, locked as u32)?;
        }
        active.capture.apply()?;
        self.state.exposure_lock = Some(locked);
        Ok(())
    }

    fn lock_focus(&mut self, locked: bool) -> Result<(), CameraError> {
        let Some(active) = &mut self.active else { return Ok(()) };
        let Some(mode) = active.af_trigger.filter(|_| self.state.focus_lock.is_some()) else { return Ok(()) };
        leave_manual_focus(active, &mut self.state.tuning, &mut self.tuning)?;
        if locked {
            // одиночный автофокус наводится один раз и больше не двигается
            active.capture.set_u8(Tag::ACAMERA_CONTROL_AF_MODE, mode.0)?;
            active.capture.apply()?;
            active.trigger(AfTrigger::ACAMERA_CONTROL_AF_TRIGGER_START)?;
            active.focus_until = None;
        } else {
            active.trigger(AfTrigger::ACAMERA_CONTROL_AF_TRIGGER_CANCEL)?;
            active.continuous_focus()?;
            active.capture.apply()?;
        }
        self.state.focus_lock = Some(locked);
        Ok(())
    }

    fn set_stabilization(&mut self, on: bool) -> Result<(), CameraError> {
        let Some(active) = self.active.as_mut().filter(|_| self.state.stabilization.is_some()) else {
            return Ok(());
        };
        active.write_stabilization(on)?;
        active.capture.apply()?;
        self.stabilization = on;
        self.state.stabilization = Some(on);
        Ok(())
    }

    fn set_manual_exposure(
        &mut self,
        enabled: bool,
        iso: Option<u32>,
        shutter: Option<u32>,
    ) -> Result<(), CameraError> {
        let (Some(active), Some(mut e)) = (&mut self.active, self.state.tuning.manual_exposure) else {
            return Ok(());
        };
        if enabled && !e.enabled {
            // начинаем с того, что подобрала автоматика: яркость не прыгает
            let m = ffi::measured();
            let (auto_iso, auto_shutter) = (m.iso.unwrap_or(400), m.shutter_ns.unwrap_or(20_000_000));
            e.set(auto_iso as u32, (auto_shutter / 1000).clamp(1, 1_000_000) as u32);
        }
        e.enabled = enabled;
        e.set(iso.unwrap_or(e.iso), shutter.unwrap_or(e.shutter));
        active.write_exposure(&e)?;
        active.capture.apply()?;
        (self.state.tuning.manual_exposure, self.tuning.manual_exposure) = (Some(e), Some(e));
        Ok(())
    }

    fn set_manual_focus(&mut self, enabled: bool, distance: Option<f64>) -> Result<(), CameraError> {
        let (Some(active), Some(mut f)) = (&mut self.active, self.state.tuning.manual_focus) else {
            return Ok(());
        };
        if !enabled {
            leave_manual_focus(active, &mut self.state.tuning, &mut self.tuning)?;
            return active.capture.apply();
        }
        if !f.enabled {
            f.set(ffi::measured().focus as f64);
            let locked = self.state.focus_lock.as_mut().is_some_and(std::mem::take);
            if locked || active.focus_until.take().is_some() {
                active.trigger(AfTrigger::ACAMERA_CONTROL_AF_TRIGGER_CANCEL)?;
            }
        }
        f.enabled = true;
        f.set(distance.unwrap_or(f.distance));
        f.distance = round_to(f.distance, 1000.0);
        active.write_focus(&f)?;
        active.capture.apply()?;
        (self.state.tuning.manual_focus, self.tuning.manual_focus) = (Some(f), Some(f));
        Ok(())
    }

    fn set_mode<T: Copy + PartialEq + Default>(
        &mut self,
        tag: Tag,
        field: fn(&mut Tuning) -> &mut Option<Choice<T>>,
        value: T,
        android: u8,
    ) -> Result<(), CameraError> {
        let (Some(active), Some(choice)) = (&mut self.active, field(&mut self.state.tuning)) else {
            return Ok(());
        };
        if !choice.available.contains(&value) {
            return Ok(());
        }
        active.capture.set_u8(tag, android as u32)?;
        active.capture.apply()?;
        choice.set(value);
        *field(&mut self.tuning) = Some(choice.clone());
        Ok(())
    }

    fn set_exposure(&mut self, ev: f64) -> Result<(), CameraError> {
        let Some(active) = self.active.as_mut().filter(|a| a.exposure_step > 0.0 && ev.is_finite()) else {
            return Ok(());
        };
        let (lo, hi) = active.exposure_steps;
        let steps = (ev / active.exposure_step).round().clamp(lo as f64, hi as f64) as i32;
        active.capture.set_i32s(Tag::ACAMERA_CONTROL_AE_EXPOSURE_COMPENSATION, &[steps])?;
        active.capture.apply()?;
        self.state.exposure = round_to(steps as f64 * active.exposure_step, 1000.0);
        Ok(())
    }
}

impl Active {
    fn write_tuning(&mut self, t: &Tuning) -> Result<(), CameraError> {
        let modes = [
            (Tag::ACAMERA_CONTROL_AE_ANTIBANDING_MODE, t.flicker.as_ref().map(|c| c.value.android_mode())),
            (Tag::ACAMERA_NOISE_REDUCTION_MODE, t.noise_reduction.as_ref().map(|c| c.value.android_mode())),
            (Tag::ACAMERA_EDGE_MODE, t.sharpness.as_ref().map(|c| c.value.android_mode())),
            (Tag::ACAMERA_CONTROL_EFFECT_MODE, t.effect.as_ref().map(|c| c.value.android_mode())),
        ];
        for (tag, mode) in modes {
            if let Some(mode) = mode {
                self.capture.set_u8(tag, mode as u32)?;
            }
        }
        if let Some(e) = t.manual_exposure.filter(|e| e.enabled) {
            self.write_exposure(&e)?;
        }
        if let Some(f) = t.manual_focus.filter(|f| f.enabled) {
            self.write_focus(&f)?;
        }
        Ok(())
    }

    fn write_exposure(&mut self, e: &ManualExposure) -> Result<(), CameraError> {
        if !e.enabled {
            if let Some(s) = self.auto_sensor {
                self.capture.set_sensor(s)?;
            }
            return self.capture.set_u8(Tag::ACAMERA_CONTROL_AE_MODE, AeMode::ACAMERA_CONTROL_AE_MODE_ON.0);
        }
        self.capture.set_u8(Tag::ACAMERA_CONTROL_AE_MODE, AeMode::ACAMERA_CONTROL_AE_MODE_OFF.0)?;
        let shutter_ns = e.shutter as i64 * 1000;
        self.capture.set_sensor(Sensor { iso: e.iso as i32, shutter_ns, frame_ns: self.frame_ns })
    }

    fn write_focus(&mut self, f: &ManualFocus) -> Result<(), CameraError> {
        self.capture.set_u8(Tag::ACAMERA_CONTROL_AF_MODE, AfMode::ACAMERA_CONTROL_AF_MODE_OFF.0)?;
        self.capture.set_f32(Tag::ACAMERA_LENS_FOCUS_DISTANCE, f.distance as f32)
    }

    fn write_stabilization(&mut self, on: bool) -> Result<(), CameraError> {
        // вместе они мешают друг другу, поэтому оптическая — только если нет цифровой
        let video = match on && self.video_stabilization {
            true => VideoStabilization::ACAMERA_CONTROL_VIDEO_STABILIZATION_MODE_ON,
            false => VideoStabilization::ACAMERA_CONTROL_VIDEO_STABILIZATION_MODE_OFF,
        };
        self.capture.set_u8(Tag::ACAMERA_CONTROL_VIDEO_STABILIZATION_MODE, video.0)?;
        if self.ois {
            let ois = match on && !self.video_stabilization {
                true => Ois::ACAMERA_LENS_OPTICAL_STABILIZATION_MODE_ON,
                false => Ois::ACAMERA_LENS_OPTICAL_STABILIZATION_MODE_OFF,
            };
            self.capture.set_u8(Tag::ACAMERA_LENS_OPTICAL_STABILIZATION_MODE, ois.0)?;
        }
        Ok(())
    }

    fn write_zoom(&mut self, z: f64) -> Result<(), CameraError> {
        match self.zoom_mode {
            // Пресет 0.5× на телефоне с минимумом 0.6× означает «самый широкий угол».
            ZoomMode::Ratio { min, max } => {
                self.capture.set_f32(Tag::ACAMERA_CONTROL_ZOOM_RATIO, z.clamp(min, max) as f32)
            }
            ZoomMode::Crop => {
                self.crop = self.lens.crop_region(self.lens.digital_zoom(z));
                match self.crop {
                    Some(r) => self
                        .capture
                        .set_i32s(Tag::ACAMERA_SCALER_CROP_REGION, &[r.left, r.top, r.width(), r.height()]),
                    None => Ok(()),
                }
            }
        }
    }

    fn set_regions(&mut self, r: Rect) -> Result<(), CameraError> {
        let region = [r.left, r.top, r.right, r.bottom, 1000];
        if self.max_regions.0 > 0 {
            self.capture.set_i32s(Tag::ACAMERA_CONTROL_AE_REGIONS, &region)?;
        }
        if self.max_regions.1 > 0 {
            self.capture.set_i32s(Tag::ACAMERA_CONTROL_AF_REGIONS, &region)?;
        }
        Ok(())
    }

    /// Отправляет триггер одним кадром и возвращает запрос в состояние IDLE.
    fn trigger(&mut self, t: AfTrigger) -> Result<(), CameraError> {
        self.capture.set_u8(Tag::ACAMERA_CONTROL_AF_TRIGGER, t.0)?;
        let result = self.capture.capture_once();
        self.capture.set_u8(Tag::ACAMERA_CONTROL_AF_TRIGGER, AfTrigger::ACAMERA_CONTROL_AF_TRIGGER_IDLE.0)?;
        result
    }

    fn continuous_focus(&mut self) -> Result<(), CameraError> {
        self.focus_until = None;
        match self.af_mode {
            Some(mode) => self.capture.set_u8(Tag::ACAMERA_CONTROL_AF_MODE, mode.0),
            None => Ok(()),
        }
    }
}

/// Возвращает автофокус; `apply` остаётся за вызывающим.
fn leave_manual_focus(
    active: &mut Active,
    state: &mut Tuning,
    saved: &mut Tuning,
) -> Result<(), CameraError> {
    let Some(f) = state.manual_focus.as_mut().filter(|f| f.enabled) else { return Ok(()) };
    active.continuous_focus()?;
    f.enabled = false;
    saved.manual_focus = Some(*f);
    Ok(())
}

/// Что умеет камера; `saved` — прежний выбор пользователя.
fn tuning(m: &Metadata, saved: &Tuning) -> Tuning {
    use acamera_metadata_enum_acamera_request_available_capabilities as Capability;
    fn choice<T: Copy + PartialEq + Default>(
        modes: &[u8],
        all: &[T],
        android: fn(T) -> u8,
        saved: &Option<Choice<T>>,
    ) -> Option<Choice<T>> {
        let available = all.iter().copied().filter(|v| modes.contains(&android(*v))).collect();
        Choice::new(available, saved.as_ref().map(|c| c.value))
    }
    let manual = m
        .u8s(Tag::ACAMERA_REQUEST_AVAILABLE_CAPABILITIES)
        .contains(&(Capability::ACAMERA_REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR.0 as u8));
    let iso = m.i32s(Tag::ACAMERA_SENSOR_INFO_SENSITIVITY_RANGE);
    let shutter = m.i64s(Tag::ACAMERA_SENSOR_INFO_EXPOSURE_TIME_RANGE);
    let manual_exposure = match (iso, shutter) {
        (&[iso_min, iso_max], &[min_ns, max_ns]) if manual => {
            let us = |ns: i64| ns.clamp(0, 1_000_000_000) as u64;
            let mut e = ManualExposure {
                enabled: false,
                iso: 400,
                iso_min: iso_min.max(1) as u32,
                iso_max: iso_max.max(1) as u32,
                shutter: 20_000,
                shutter_min: us(min_ns).div_ceil(1000).max(1) as u32,
                shutter_max: (us(max_ns) / 1000) as u32,
            };
            e.is_valid().then(|| {
                let old = saved.manual_exposure.unwrap_or(e);
                e.enabled = old.enabled;
                e.set(old.iso, old.shutter);
                e
            })
        }
        _ => None,
    };
    let closest = m.f32s(Tag::ACAMERA_LENS_INFO_MINIMUM_FOCUS_DISTANCE).first().map_or(0.0, |&v| v as f64);
    let can_focus = m
        .u8s(Tag::ACAMERA_CONTROL_AF_AVAILABLE_MODES)
        .contains(&(AfMode::ACAMERA_CONTROL_AF_MODE_OFF.0 as u8));
    let mut manual_focus = ManualFocus { enabled: false, distance: 0.0, max: closest };
    if let Some(old) = saved.manual_focus.filter(|_| manual_focus.is_valid()) {
        manual_focus.enabled = old.enabled;
        manual_focus.set(old.distance);
    }
    Tuning {
        manual_exposure,
        manual_focus: Some(manual_focus).filter(|f| manual && can_focus && f.is_valid()),
        flicker: choice(
            m.u8s(Tag::ACAMERA_CONTROL_AE_AVAILABLE_ANTIBANDING_MODES),
            Flicker::ALL,
            Flicker::android_mode,
            &saved.flicker,
        ),
        noise_reduction: choice(
            m.u8s(Tag::ACAMERA_NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES),
            Processing::ALL,
            Processing::android_mode,
            &saved.noise_reduction,
        ),
        sharpness: choice(
            m.u8s(Tag::ACAMERA_EDGE_AVAILABLE_EDGE_MODES),
            Processing::ALL,
            Processing::android_mode,
            &saved.sharpness,
        ),
        effect: choice(
            m.u8s(Tag::ACAMERA_CONTROL_AVAILABLE_EFFECTS),
            Effect::ALL,
            Effect::android_mode,
            &saved.effect,
        ),
    }
}

fn facing_value(side: CameraSide) -> u8 {
    use acamera_metadata_enum_acamera_lens_facing as F;
    match side {
        CameraSide::Front => F::ACAMERA_LENS_FACING_FRONT.0 as u8,
        CameraSide::Back => F::ACAMERA_LENS_FACING_BACK.0 as u8,
    }
}

fn facing(m: &Metadata) -> Option<u8> {
    m.u8s(Tag::ACAMERA_LENS_FACING).first().copied()
}

fn focal(m: &Metadata) -> Option<f64> {
    let f = *m.f32s(Tag::ACAMERA_LENS_INFO_AVAILABLE_FOCAL_LENGTHS).first()? as f64;
    (f.is_finite() && f > 0.0).then_some(f)
}

/// В NDK прямоугольники метаданных заданы как (left, top, width, height).
fn active_array(m: &Metadata) -> Option<Rect> {
    match *m.i32s(Tag::ACAMERA_SENSOR_INFO_ACTIVE_ARRAY_SIZE) {
        [left, top, w, h] if w >= 2 && h >= 2 => Some(Rect { left, top, right: left + w, bottom: top + h }),
        _ => None,
    }
}
