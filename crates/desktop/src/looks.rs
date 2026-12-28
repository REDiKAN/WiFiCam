//! Настройки съёмки, которые программа помнит сама, и наборы таких настроек — пресеты.

use serde::{Deserialize, Serialize};
use wificam_core::lang::Lang;
use wificam_core::proto::{Effect, Flicker, Processing, WhiteBalance};

/// Как снимать. Чего камера не умеет, то при применении пропускается.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Look {
    /// `None` — оставить как есть.
    pub zoom: Option<f64>,
    pub exposure: f64,
    pub white_balance: WhiteBalance,
    pub stabilization: bool,
    pub manual_exposure: Option<Manual>,
    /// Диоптрии; `None` — автофокус.
    pub manual_focus: Option<f64>,
    pub flicker: Flicker,
    pub noise_reduction: Processing,
    pub sharpness: Processing,
    pub effect: Effect,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Manual {
    pub iso: u32,
    /// Мкс.
    pub shutter: u32,
}

impl Look {
    /// Совпадает ли с пресетом; зум, который пресет не задаёт, не важен.
    pub fn matches(&self, preset: &Look) -> bool {
        let zoom = match (preset.zoom, self.zoom) {
            (Some(p), now) => (now.unwrap_or(1.0) - p).abs() < 0.01,
            (None, _) => true,
        };
        zoom && Look { zoom: None, ..self.clone() } == Look { zoom: None, ..preset.clone() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Preset {
    pub name: String,
    pub look: Look,
}

pub const NAME_LEN: usize = 30;

/// Сохраняет под именем; пресет с тем же именем заменяется. `false` — имя пустое.
pub fn save(presets: &mut Vec<Preset>, name: &str, look: Look) -> bool {
    let name: String = name.trim().chars().take(NAME_LEN).collect();
    if name.is_empty() {
        return false;
    }
    match presets.iter_mut().find(|p| p.name == name) {
        Some(p) => p.look = look,
        None => presets.push(Preset { name, look }),
    }
    true
}

/// Готовые пресеты: название, пояснение, настройки.
pub fn built_in(l: Lang) -> [(&'static str, &'static str, Look); 4] {
    [
        (
            l.pick("Авто", "Auto"),
            l.pick("Всё подбирает камера", "The camera decides everything"),
            Look::default(),
        ),
        (
            l.pick("День", "Day"),
            l.pick("Дневной свет из окна", "Daylight from a window"),
            Look { white_balance: WhiteBalance::Daylight, ..Look::default() },
        ),
        (
            l.pick("Вечер", "Evening"),
            l.pick("Тёплая лампа: ярче и меньше шума", "A warm lamp: brighter, with less noise"),
            Look {
                exposure: 0.5,
                white_balance: WhiteBalance::Incandescent,
                noise_reduction: Processing::High,
                ..Look::default()
            },
        ),
        (
            l.pick("Текст", "Text"),
            l.pick("Бумага: светлее и резче", "Paper: brighter and sharper"),
            Look { exposure: 0.7, sharpness: Processing::High, ..Look::default() },
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_presets() {
        let mut list = Vec::new();
        assert!(!save(&mut list, "  ", Look::default()));
        let desk = Look { zoom: Some(2.0), manual_focus: Some(3.5), ..Look::default() };
        assert!(save(&mut list, " Desk ", Look::default()) && save(&mut list, "Desk", desk.clone()));
        assert_eq!(list, [Preset { name: "Desk".into(), look: desk.clone() }]);
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Preset>>(&json).unwrap(), list);
        // файл от другой версии с незнакомыми полями
        let old: Preset = serde_json::from_str(r#"{"Name":"x","Look":{"Exposure":1,"New":5}}"#).unwrap();
        assert_eq!(old.look, Look { exposure: 1.0, ..Look::default() });
        assert!(desk.matches(&desk) && !Look::default().matches(&desk));
        // готовые пресеты зум не меняют
        let zoomed = Look { zoom: Some(3.0), ..Look::default() };
        assert!(zoomed.matches(&built_in(Lang::En)[0].2));
    }
}
