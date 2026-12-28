//! Тонкие настройки съёмки, которые есть не у всякой камеры. Телефон присылает их в STATUS.

use serde::{Deserialize, Serialize};

/// Перечисление с именами для JSON и значениями Camera2; неизвестное имя — значение по умолчанию.
macro_rules! modes {
    ($(#[$doc:meta])* $name:ident, default $default:ident { $($v:ident = $json:literal, $android:literal;)+ }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(from = "String", into = "&'static str")]
        pub enum $name { $($v),+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$v),+];

            pub fn android_mode(self) -> u8 {
                match self { $(Self::$v => $android),+ }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }

        impl From<String> for $name {
            fn from(s: String) -> Self {
                match s.as_str() { $($json => Self::$v,)+ _ => Self::default() }
            }
        }

        impl From<$name> for &'static str {
            fn from(v: $name) -> Self {
                match v { $($name::$v => $json),+ }
            }
        }
    };
}

modes!(
    /// Подавление мерцания ламп (ACAMERA_CONTROL_AE_ANTIBANDING_MODE_*).
    Flicker, default Auto {
        Auto = "auto", 3;
        Hz50 = "50hz", 1;
        Hz60 = "60hz", 2;
        Off = "off", 0;
    }
);
modes!(
    /// Сила обработки: шумоподавление и резкость (у EDGE и NOISE_REDUCTION значения одинаковые).
    Processing, default Fast {
        Off = "off", 0;
        Fast = "fast", 1;
        High = "high", 2;
    }
);
modes!(
    /// Цветовой эффект (ACAMERA_CONTROL_EFFECT_MODE_*).
    Effect, default Off {
        Off = "off", 0;
        Mono = "mono", 1;
        Sepia = "sepia", 4;
        Negative = "negative", 2;
        Aqua = "aqua", 8;
    }
);

/// Выбранный режим и те, что умеет камера.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice<T> {
    pub value: T,
    pub available: Vec<T>,
}

impl<T: Copy + PartialEq + Default> Choice<T> {
    /// `None`, если выбирать не из чего. `wanted` — прежний выбор пользователя.
    pub fn new(available: Vec<T>, wanted: Option<T>) -> Option<Self> {
        let has = |v: &T| available.contains(v);
        let value = wanted.filter(has).or(Some(T::default()).filter(has)).or(available.first().copied())?;
        (available.len() > 1).then_some(Self { value, available })
    }

    /// `false`, если такого режима нет.
    pub fn set(&mut self, value: T) -> bool {
        let ok = self.available.contains(&value);
        if ok {
            self.value = value;
        }
        ok
    }
}

/// Ручная экспозиция. Выдержка — в микросекундах, не длиннее кадра.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualExposure {
    pub enabled: bool,
    pub iso: u32,
    pub iso_min: u32,
    pub iso_max: u32,
    pub shutter: u32,
    pub shutter_min: u32,
    pub shutter_max: u32,
}

impl ManualExposure {
    pub fn is_valid(&self) -> bool {
        0 < self.iso_min
            && self.iso_min <= self.iso_max
            && 0 < self.shutter_min
            && self.shutter_min <= self.shutter_max
    }

    pub fn set(&mut self, iso: u32, shutter: u32) {
        self.iso = iso.clamp(self.iso_min, self.iso_max);
        self.shutter = shutter.clamp(self.shutter_min, self.shutter_max);
    }
}

/// Ручной фокус. Расстояние — в диоптриях (1/м): 0 — бесконечность, `max` — вплотную.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ManualFocus {
    pub enabled: bool,
    pub distance: f64,
    pub max: f64,
}

impl ManualFocus {
    pub fn is_valid(&self) -> bool {
        self.max.is_finite() && self.max > 0.0 && self.distance.is_finite()
    }

    pub fn set(&mut self, distance: f64) {
        if distance.is_finite() {
            self.distance = distance.clamp(0.0, self.max);
        }
    }
}

/// Нет поля — камера так не умеет.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Tuning {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_exposure: Option<ManualExposure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_focus: Option<ManualFocus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flicker: Option<Choice<Flicker>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise_reduction: Option<Choice<Processing>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharpness: Option<Choice<Processing>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<Choice<Effect>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{to_json, Control, Status};

    #[test]
    fn choices() {
        assert_eq!(Choice::new(vec![Processing::Fast], None), None);
        assert_eq!(Choice::<Effect>::new(vec![], Some(Effect::Mono)), None);
        let mut c = Choice::new(vec![Effect::Off, Effect::Sepia], Some(Effect::Mono)).unwrap();
        assert_eq!(c.value, Effect::Off); // прежнего выбора у этой камеры нет
        assert!(!c.set(Effect::Aqua) && c.set(Effect::Sepia) && c.value == Effect::Sepia);
        for &f in Flicker::ALL {
            assert_eq!(Flicker::from(<&str>::from(f).to_owned()), f);
        }
    }

    #[test]
    fn limits() {
        let mut m = ManualExposure {
            enabled: true,
            iso: 100,
            iso_min: 50,
            iso_max: 3200,
            shutter: 1000,
            shutter_min: 100,
            shutter_max: 33_333,
        };
        m.set(9999, 1);
        assert_eq!((m.iso, m.shutter, m.is_valid()), (3200, 100, true));
        assert!(!ManualExposure { iso_min: 5000, ..m }.is_valid());
        let mut f = ManualFocus { enabled: true, distance: 1.0, max: 10.0 };
        f.set(f64::NAN);
        f.set(20.0);
        assert_eq!(f.distance, 10.0);
    }

    #[test]
    fn messages() {
        let c = Control::SetManualExposure { enabled: true, iso: Some(400), shutter: None };
        assert_eq!(to_json(&c), br#"{"cmd":"set_manual_exposure","enabled":true,"iso":400}"#);
        let st = Status {
            tuning: Tuning {
                manual_focus: Some(ManualFocus { enabled: false, distance: 0.0, max: 10.0 }),
                flicker: Choice::new(Flicker::ALL.to_vec(), Some(Flicker::Hz50)),
                ..Tuning::default()
            },
            ..Status::default()
        };
        let json = to_json(&st);
        assert!(String::from_utf8_lossy(&json).contains(r#""flicker":{"value":"50hz""#));
        assert_eq!(serde_json::from_slice::<Status>(&json).unwrap(), st);
        // телефон без этих настроек
        assert_eq!(serde_json::from_str::<Status>("{}").unwrap().tuning, Tuning::default());
    }
}
