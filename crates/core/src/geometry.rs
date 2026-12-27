//! Поворот, зеркало и пересчёт клика по превью в координаты сырого кадра.

/// Приводит угол к 0/90/180/270; всё, что не кратно 90°, считается нулём.
pub fn normalize_rotation(degrees: i32) -> i32 {
    match degrees.rem_euclid(360) {
        r @ (90 | 180 | 270) => r,
        _ => 0,
    }
}

/// Точка (0..1) отображённого кадра (поворот по часовой, затем зеркало) → точка (0..1) сырого кадра.
pub fn displayed_to_raw(nx: f64, ny: f64, mirror: bool, rotation: i32) -> (f64, f64) {
    let nx = nx.clamp(0.0, 1.0);
    let y = ny.clamp(0.0, 1.0);
    let x = if mirror { 1.0 - nx } else { nx };
    match normalize_rotation(rotation) {
        90 => (y, 1.0 - x),
        180 => (1.0 - x, 1.0 - y),
        270 => (1.0 - y, x),
        _ => (x, y),
    }
}

/// Прямоугольник (x, y, w, h) картинки, вписанной в область без искажения пропорций.
pub fn fit_rect(area_w: f64, area_h: f64, content_w: f64, content_h: f64) -> (f64, f64, f64, f64) {
    if area_w <= 0.0 || area_h <= 0.0 || content_w <= 0.0 || content_h <= 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let scale = (area_w / content_w).min(area_h / content_h);
    let (w, h) = (content_w * scale, content_h * scale);
    ((area_w - w) / 2.0, (area_h - h) / 2.0, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_is_normalized() {
        assert_eq!(normalize_rotation(-90), 270);
        assert_eq!(normalize_rotation(450), 90);
        assert_eq!(normalize_rotation(45), 0);
    }

    #[test]
    fn click_maps_back_to_raw_frame() {
        let (x, y) = (0.25, 0.1);
        assert_eq!(displayed_to_raw(x, y, false, 0), (0.25, 0.1));
        assert_eq!(displayed_to_raw(x, y, true, 0), (0.75, 0.1));
        assert_eq!(displayed_to_raw(x, y, false, 90), (0.1, 0.75));
        assert_eq!(displayed_to_raw(x, y, false, 180), (0.75, 0.9));
        assert_eq!(displayed_to_raw(x, y, false, 270), (0.9, 0.25));
        assert_eq!(displayed_to_raw(x, y, true, 90), (0.1, 0.25));
    }

    #[test]
    fn fit_keeps_aspect() {
        assert_eq!(fit_rect(100.0, 100.0, 16.0, 8.0), (0.0, 25.0, 100.0, 50.0));
        assert_eq!(fit_rect(100.0, 100.0, 0.0, 8.0), (0.0, 0.0, 0.0, 0.0));
    }
}
