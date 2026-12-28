//! Размытие фона: нейросети MediaPipe находят человека, остальное размывается. Всё считается на этом компьютере.
//!
//! Быстрая сеть смотрит каждый кадр, но бывает уверена, что полка за ухом — часть человека. Точная слишком
//! медленная для каждого кадра, поэтому несколько раз в секунду показывает, где быстрая ошиблась.

use crate::settings::BlurMode;
use rten::{Model, ModelOptions, RunOptions, ThreadPool};
use rten_tensor::prelude::*;
use rten_tensor::Tensor;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wificam_core::background::{Background, MASK};

const PIXELS: usize = MASK * MASK;
/// При 60 к/с человек ищется в каждом втором кадре.
const SEARCH_INTERVAL: Duration = Duration::from_millis(20);
/// Чаще точная сеть не запускается, чтобы не занимать процессор.
const CHECK_INTERVAL: Duration = Duration::from_millis(200);
/// Классы точной сети: фон, волосы, тело, лицо, одежда, прочее.
const CLASSES: usize = 6;

struct Network {
    model: Model,
    pool: Arc<ThreadPool>,
}

impl Network {
    fn load(data: &'static [u8], threads: usize) -> Option<Self> {
        let model = ModelOptions::with_all_ops()
            .load_static_slice(data)
            .map_err(|e| crate::log!("blur: {e}"))
            .ok()?;
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        let pool = Arc::new(ThreadPool::with_num_threads((cores / 2).clamp(1, threads)));
        Some(Self { model, pool })
    }

    /// Google MediaPipe Selfie Segmentation, Apache 2.0. Одна на оба телефона; `None` — не загрузилась.
    fn fast() -> Option<&'static Self> {
        static NETWORK: OnceLock<Option<Network>> = OnceLock::new();
        let data = include_bytes!("../models/selfie_segmentation.onnx");
        NETWORK.get_or_init(|| Self::load(data, 4)).as_ref()
    }

    /// Google MediaPipe Selfie Multiclass, Apache 2.0.
    fn accurate() -> Option<Self> {
        Self::load(include_bytes!("../models/selfie_multiclass.onnx"), 2)
    }

    fn run(&self, shape: &[usize], input: Vec<f32>, outputs: usize) -> Result<Vec<f32>, String> {
        let input = Tensor::from_data(shape, input);
        let options = RunOptions::default().with_thread_pool(Some(self.pool.clone()));
        let out = self.model.run_one(input.view().into(), Some(options)).map_err(|e| e.to_string())?;
        let out: Tensor<f32> = out.try_into().map_err(|e| format!("{e:?}"))?;
        if out.len() == PIXELS * outputs {
            Ok(out.to_vec())
        } else {
            Err(format!("mask {:?}", out.shape()))
        }
    }

    fn find_person(&self, input: &[f32]) -> Result<Vec<f32>, String> {
        self.run(&[1, 3, MASK, MASK], input.to_vec(), 1)
    }

    /// То же точной сетью: у неё другой порядок данных, а вместо маски — оценки классов.
    fn find_person_accurately(&self, input: &[f32]) -> Result<Vec<f32>, String> {
        let pixels = (0..PIXELS).flat_map(|i| [input[i], input[PIXELS + i], input[2 * PIXELS + i]]);
        let scores = self.run(&[1, MASK, MASK, 3], pixels.collect(), CLASSES)?;
        let person = |s: &[f32]| {
            let max = s.iter().copied().fold(f32::MIN, f32::max);
            1.0 - (s[0] - max).exp() / s.iter().map(|v| (v - max).exp()).sum::<f32>()
        };
        Ok(scores.chunks_exact(CLASSES).map(person).collect())
    }
}

/// Кадр на проверку точной сетью.
struct Check {
    input: Vec<f32>,
    /// Что в нём нашла быстрая.
    mask: Vec<f32>,
    answer: Arc<Mutex<Answer>>,
}

#[derive(Default)]
struct Answer {
    waiting: bool,
    /// Поправка к маске быстрой сети.
    correction: Option<Vec<f32>>,
}

/// Поток точной сети, один на оба телефона.
fn checker() -> &'static Sender<Check> {
    static CHECKER: OnceLock<Sender<Check>> = OnceLock::new();
    CHECKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Check>();
        let run = move || {
            // без точной сети остаётся быстрая
            let Some(network) = Network::accurate() else { return };
            for c in rx {
                // ответ уже никому не нужен: картинка сменилась
                if Arc::strong_count(&c.answer) == 1 {
                    continue;
                }
                let result = network.find_person_accurately(&c.input);
                let mut answer = c.answer.lock().unwrap();
                answer.waiting = false;
                match result {
                    Ok(exact) => {
                        answer.correction = Some(exact.iter().zip(&c.mask).map(|(e, m)| e - m).collect());
                    }
                    Err(e) => crate::log!("blur: {e}"),
                }
            }
        };
        std::thread::Builder::new().name("blur".into()).spawn(run).expect("spawn blur thread");
        tx
    })
}

#[derive(Default)]
pub struct Blur {
    mode: BlurMode,
    background: Background,
    input: Vec<f32>,
    searched: Option<Instant>,
    checked: Option<Instant>,
    answer: Arc<Mutex<Answer>>,
    /// Поворот и зеркало прошлого кадра.
    view: (i32, bool),
}

impl Blur {
    pub fn set(&mut self, mode: BlurMode) {
        self.mode = mode;
        self.reset();
    }

    /// Дальше придёт другая картинка.
    pub fn reset(&mut self) {
        self.background.reset();
        self.searched = None;
        self.checked = None;
        self.answer = Arc::default();
    }

    pub fn apply(&mut self, nv12: &mut [u8], w: usize, h: usize, view: (i32, bool)) {
        let strength = match self.mode {
            BlurMode::Off => return,
            BlurMode::Light => 12,
            BlurMode::Strong => 35,
        };
        if std::mem::replace(&mut self.view, view) != view {
            self.reset();
        }
        self.background.shrink(nv12, w, h, &mut self.input);
        if self.searched.is_none_or(|t| t.elapsed() >= SEARCH_INTERVAL) {
            self.searched = Some(Instant::now());
            // если человека не найти, размыто всё: комнату показывать нельзя
            match Network::fast().map(|n| n.find_person(&self.input)) {
                Some(Ok(mask)) => {
                    let mask = self.correct(mask);
                    self.background.set_mask(&mask);
                }
                Some(Err(e)) => {
                    crate::log!("blur: {e}");
                    self.background.reset();
                }
                None => self.background.reset(),
            }
        }
        self.background.blur(nv12, strength);
    }

    /// Исправляет маску по последней проверке и, если пора, отправляет кадр на следующую. Человек с тех пор
    /// мог сдвинуться, поэтому берётся не сама точная маска, а её отличие от быстрой в том же кадре.
    fn correct(&mut self, mut mask: Vec<f32>) -> Vec<f32> {
        let mut answer = self.answer.lock().unwrap();
        if !answer.waiting && self.checked.is_none_or(|t| t.elapsed() >= CHECK_INTERVAL) {
            self.checked = Some(Instant::now());
            let check = Check { input: self.input.clone(), mask: mask.clone(), answer: self.answer.clone() };
            answer.waiting = checker().send(check).is_ok();
        }
        if let Some(correction) = &answer.correction {
            mask.iter_mut().zip(correction).for_each(|(m, c)| *m = (*m + c).clamp(0.0, 1.0));
        }
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_runs() {
        let grey = vec![0.5; 3 * PIXELS];
        let fast = Network::fast().unwrap().find_person(&grey).unwrap();
        let exact = Network::accurate().unwrap().find_person_accurately(&grey).unwrap();
        for mask in [fast, exact] {
            assert!(mask.iter().all(|v| (0.0..=1.0).contains(v)));
            assert!(mask.iter().sum::<f32>() < PIXELS as f32 * 0.1, "на сером кадре никого нет");
        }
    }

    /// Ошибка быстрой сети исправляется и в следующих кадрах, но ответ про старую картинку не нужен.
    #[test]
    fn mistakes_are_corrected() {
        let mut b = Blur { checked: Some(Instant::now()), ..Blur::default() };
        b.answer.lock().unwrap().correction = Some(vec![-1.0, 0.0, 0.0, 0.5]);
        assert_eq!(b.correct(vec![1.0, 1.0, 0.0, 0.8]), [0.0, 1.0, 0.0, 1.0]);
        b.reset();
        b.checked = Some(Instant::now());
        assert_eq!(b.correct(vec![1.0; 4]), [1.0; 4]);
    }

    #[test]
    #[ignore = "замер скорости"]
    fn live_speed() {
        for (w, h) in [(1280, 720), (1920, 1080), (3840, 2160)] {
            let mut frame = vec![100; w * h * 3 / 2];
            let mut blur = Blur::default();
            blur.set(BlurMode::Strong);
            blur.apply(&mut frame, w, h, (0, false));
            let start = Instant::now();
            for _ in 0..30 {
                blur.searched = None;
                blur.apply(&mut frame, w, h, (0, false));
            }
            println!("{w}x{h}: {:.1} ms", start.elapsed().as_secs_f64() * 1000.0 / 30.0);
        }
    }
}
