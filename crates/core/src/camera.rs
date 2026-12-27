//! Выбор объектива, зума, размера кадра и областей замера — без обращения к Camera2.

const MAX_ZOOM: f64 = 8.0;
/// Объектив с фактором не больше этого считается ультрашириком (пресет 0.5×).
const ULTRA_WIDE_FACTOR: f64 = 0.7;
const ULTRA_WIDE_ZOOM: f64 = 0.5;
/// Запас при выборе объектива под зум.
const TELE_SELECT_MARGIN: f64 = 1.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// Прямоугольник размера w×h по центру этого.
    fn centered(&self, w: i32, h: i32) -> Rect {
        let left = self.left + (self.width() - w) / 2;
        let top = self.top + (self.height() - h) / 2;
        Rect { left, top, right: left + w, bottom: top + h }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lens {
    pub id: String,
    /// Фокусное расстояние относительно основного объектива.
    pub factor: f64,
    pub max_digital: f64,
    pub active_array: Option<Rect>,
    pub is_primary: bool,
}

impl Lens {
    fn is_ultra_wide(&self) -> bool {
        self.factor <= ULTRA_WIDE_FACTOR
    }

    /// Цифровой зум под итоговый `zoom`. Ультраширик на 0.5× показывается целиком.
    pub fn digital_zoom(&self, zoom: f64) -> f64 {
        if self.is_ultra_wide() && zoom <= ULTRA_WIDE_ZOOM + 1e-6 {
            return 1.0;
        }
        (zoom / self.factor).clamp(1.0, self.max_digital.max(1.0))
    }

    /// Центральный кроп активного массива (стороны чётные).
    pub fn crop_region(&self, digital: f64) -> Option<Rect> {
        let arr = self.active_array.filter(|a| a.width() >= 2 && a.height() >= 2)?;
        if digital <= 1.0001 {
            return Some(arr);
        }
        let side = |full: i32| ((full as f64 / digital).round() as i32).clamp(2, full) & !1;
        Some(arr.centered(side(arr.width()), side(arr.height())))
    }
}

/// Доступный диапазон итогового зума для набора объективов.
pub fn zoom_range(lenses: &[Lens]) -> (f64, f64) {
    let min = lenses
        .iter()
        .map(|l| if l.is_ultra_wide() { ULTRA_WIDE_ZOOM } else { l.factor })
        .fold(f64::INFINITY, f64::min);
    if !min.is_finite() {
        return (1.0, 1.0);
    }
    let max = lenses.iter().map(|l| l.factor * l.max_digital.min(MAX_ZOOM)).fold(0.0, f64::max);
    (min, max.min(MAX_ZOOM).max(min))
}

/// Диапазон зума, если телефон сам переключает объективы (CONTROL_ZOOM_RATIO).
pub fn ratio_zoom_range(min: f64, max: f64) -> (f64, f64) {
    (min, max.min(MAX_ZOOM).max(min))
}

/// Объектив под зум: самый длиннофокусный из подходящих, по возможности такой, которому
/// хватает цифрового диапазона; если подходящих нет — самый широкий.
pub fn lens_for_zoom(lenses: &[Lens], zoom: f64) -> Option<&Lens> {
    let by_factor = |a: &&Lens, b: &&Lens| {
        // при равном факторе предпочитаем основной
        a.factor.total_cmp(&b.factor).then(a.is_primary.cmp(&b.is_primary))
    };
    let eligible = || lenses.iter().filter(|l| l.factor <= zoom * TELE_SELECT_MARGIN);
    let fits = |l: &&Lens| {
        (l.is_ultra_wide() && zoom <= ULTRA_WIDE_ZOOM + 1e-6) || zoom / l.factor <= l.max_digital + 1e-6
    };
    eligible()
        .filter(fits)
        .max_by(by_factor)
        .or_else(|| eligible().max_by(by_factor))
        .or_else(|| lenses.iter().min_by(|a, b| a.factor.total_cmp(&b.factor)))
}

/// Размер кадра: запрошенный, иначе ближайший по площади (предпочтительно 16:9).
pub fn choose_size(sizes: &[(i32, i32)], want: (i32, i32)) -> Option<(i32, i32)> {
    if sizes.contains(&want) {
        return Some(want);
    }
    let ratio = want.0 as f64 / want.1 as f64;
    let area = |s: &(i32, i32)| (s.0 as i64 * s.1 as i64 - want.0 as i64 * want.1 as i64).abs();
    // ПК версии 1.x принимает кадры не больше 1920×1080, поэтому больше — только по просьбе
    let (max_w, max_h) = (want.0.max(1920), want.1.max(1080));
    let usable = || {
        sizes
            .iter()
            .copied()
            .filter(|s| s.0 > 0 && s.1 > 0 && s.0 <= max_w && s.1 <= max_h && s.0 % 2 == 0 && s.1 % 2 == 0)
    };
    usable()
        .filter(|s| (s.0 as f64 / s.1 as f64 - ratio).abs() < 0.02)
        .min_by_key(area)
        .or_else(|| usable().min_by_key(area))
}

/// Наибольшая частота для размера: по самому короткому кадру (нс) и диапазонам автоэкспозиции.
pub fn max_fps(min_frame_ns: Option<i64>, ranges: &[(i32, i32)]) -> i32 {
    let exposure = ranges.iter().map(|r| r.1).max().unwrap_or(30);
    let size = min_frame_ns.filter(|&ns| ns > 0).map_or(30, |ns| (1e9 / ns as f64).round() as i32);
    exposure.min(size).clamp(15, 60)
}

/// Диапазон fps автоэкспозиции: фиксированный, затем с нужным верхом, затем ближайший.
pub fn choose_fps_range(ranges: &[(i32, i32)], fps: i32) -> Option<(i32, i32)> {
    let target = fps.clamp(15, 60);
    let r = ranges.iter().copied();
    r.clone().filter(|r| r.1 == target).max_by_key(|r| r.0).or_else(|| r.min_by_key(|r| (r.1 - target).abs()))
}

/// Нужно ли перевернуть кадр на ПК на 180°.
pub fn stream_rotation(sensor_orientation: i32, display_degrees: i32, front: bool) -> i32 {
    let raw = if front { sensor_orientation + display_degrees } else { sensor_orientation - display_degrees };
    if raw.rem_euclid(360) == 180 {
        180
    } else {
        0
    }
}

/// Часть активного массива, видимая в кадре: центральный кроп `crop` с пропорциями кадра.
pub fn visible_region(crop: Rect, frame: (i32, i32)) -> Rect {
    if crop.is_empty() || frame.0 <= 0 || frame.1 <= 0 {
        return crop;
    }
    let ratio = frame.0 as f64 / frame.1 as f64;
    let (w, h) = (crop.width(), crop.height());
    if w as f64 / h as f64 > ratio {
        crop.centered(((h as f64 * ratio).round() as i32).clamp(1, w), h)
    } else {
        crop.centered(w, ((w as f64 / ratio).round() as i32).clamp(1, h))
    }
}

/// Область замера (10% видимой области) вокруг точки (0..1), не выходящая за `active`.
pub fn metering_rect(active: Rect, visible: Rect, x: f64, y: f64) -> Rect {
    let axis = |pos: f64, v0: i32, vlen: i32, a0: i32, alen: i32| {
        let size = ((vlen as f64 * 0.10).round() as i32).clamp(1, alen);
        let center = v0 as f64 + pos.clamp(0.0, 1.0) * vlen as f64;
        let start = ((center - size as f64 / 2.0).round() as i32).clamp(a0, a0 + alen - size);
        (start, start + size)
    };
    let (left, right) = axis(x, visible.left, visible.width(), active.left, active.width());
    let (top, bottom) = axis(y, visible.top, visible.height(), active.top, active.height());
    Rect { left, top, right, bottom }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARR: Rect = Rect { left: 0, top: 0, right: 4000, bottom: 3000 };

    fn lens(id: &str, factor: f64, max_digital: f64) -> Lens {
        Lens { id: id.into(), factor, max_digital, active_array: Some(ARR), is_primary: factor == 1.0 }
    }

    fn triple() -> Vec<Lens> {
        vec![lens("uw", 0.45, 4.0), lens("main", 1.0, 8.0), lens("tele", 3.0, 8.0)]
    }

    #[test]
    fn lens_selection() {
        let l = triple();
        let pick = |z| lens_for_zoom(&l, z).unwrap().id.as_str();
        assert_eq!(pick(0.5), "uw");
        assert_eq!(pick(0.9), "uw");
        assert_eq!(pick(1.0), "main");
        assert_eq!(pick(2.0), "main");
        assert_eq!(pick(2.9), "tele"); // запас 5%
        assert_eq!(pick(8.0), "tele");
        assert_eq!(pick(0.1), "uw");
        assert!(lens_for_zoom(&[], 1.0).is_none());
    }

    #[test]
    fn zoom_ranges() {
        assert_eq!(zoom_range(&triple()), (0.5, 8.0));
        assert_eq!(zoom_range(&[lens("main", 1.0, 4.0)]), (1.0, 4.0));
        assert_eq!(zoom_range(&[]), (1.0, 1.0));
        assert_eq!(ratio_zoom_range(0.6, 30.0), (0.6, 8.0));
    }

    #[test]
    fn digital_crop() {
        let l = triple();
        assert_eq!(l[0].digital_zoom(0.5), 1.0);
        assert_eq!(l[1].digital_zoom(2.0), 2.0);
        assert_eq!(l[1].crop_region(1.0), Some(ARR));
        assert_eq!(l[1].crop_region(2.0), Some(Rect { left: 1000, top: 750, right: 3000, bottom: 2250 }));
        assert_eq!(l[1].crop_region(3.0).unwrap().width() % 2, 0);
    }

    #[test]
    fn frame_sizes() {
        assert_eq!(choose_size(&[(1280, 720), (1920, 1080)], (1920, 1080)), Some((1920, 1080)));
        assert_eq!(choose_size(&[(1280, 720), (640, 480)], (1920, 1080)), Some((1280, 720)));
        assert_eq!(choose_size(&[(4000, 2250), (960, 540), (1440, 1080)], (1920, 1080)), Some((960, 540)));
        assert_eq!(choose_size(&[(640, 480)], (1920, 1080)), Some((640, 480)));
        assert_eq!(choose_size(&[], (1920, 1080)), None);
        let all = [(3840, 2160), (1920, 1080), (1280, 720)];
        assert_eq!(choose_size(&all, (3840, 2160)), Some((3840, 2160)));
        assert_eq!(choose_size(&all, (960, 540)), Some((1280, 720)));
        assert_eq!(choose_size(&all, (2560, 1440)), Some((1920, 1080)));
        assert_eq!(choose_size(&all[..1], (1920, 1080)), None);
    }

    #[test]
    fn fps_ranges() {
        assert_eq!(choose_fps_range(&[(15, 30), (30, 30), (7, 30)], 30), Some((30, 30)));
        assert_eq!(choose_fps_range(&[(30, 30), (60, 60), (30, 60)], 60), Some((60, 60)));
        assert_eq!(max_fps(Some(16_666_666), &[(15, 30), (60, 60)]), 60);
        assert_eq!(max_fps(Some(33_333_333), &[(60, 60)]), 30);
        assert_eq!(max_fps(None, &[]), 30);
        assert_eq!(choose_fps_range(&[(15, 24), (60, 60)], 30), Some((15, 24)));
        assert_eq!(choose_fps_range(&[], 30), None);
    }

    #[test]
    fn rotation() {
        assert_eq!(stream_rotation(90, 90, false), 0);
        assert_eq!(stream_rotation(90, 270, false), 180);
        assert_eq!(stream_rotation(270, 90, true), 0);
        assert_eq!(stream_rotation(270, 270, true), 180);
    }

    #[test]
    fn metering() {
        // кадр 16:9 из сенсора 4:3 обрезается сверху и снизу
        let vis = visible_region(ARR, (1920, 1080));
        assert_eq!(vis, Rect { left: 0, top: 375, right: 4000, bottom: 2625 });
        let c = metering_rect(ARR, vis, 0.5, 0.5);
        assert_eq!(c, Rect { left: 1800, top: 1388, right: 2200, bottom: 1613 });
        let corner = metering_rect(ARR, ARR, 1.0, 1.0);
        assert_eq!(corner, Rect { left: 3600, top: 2700, right: 4000, bottom: 3000 });
    }
}
