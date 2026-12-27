//! «Экономия батареи»: реакция на низкий заряд и перегрев телефона.

use crate::settings::{SaverAction, Settings};
use wificam_core::proto::{Power, Thermal};

/// Насколько заряд должен вырасти, а температура упасть, чтобы вернуться к обычной работе.
const BATTERY_MARGIN: i32 = 5;
const TEMP_MARGIN: f64 = 3.0;

#[derive(Debug, Default, PartialEq)]
pub struct Saver {
    pub low: bool,
    pub hot: bool,
}

impl Saver {
    /// Учитывает новые данные телефона; возвращает действие или `None`, если всё в порядке.
    pub fn update(&mut self, s: &Settings, p: &Power) -> Option<SaverAction> {
        if !s.power_saver_enabled {
            *self = Self::default();
            return None;
        }
        let charging = s.ignore_charging && p.charging == Some(true);
        if let Some(battery) = p.battery.filter(|b| (0..=100).contains(b)) {
            let limit = s.low_battery_percent + if self.low { BATTERY_MARGIN - 1 } else { 0 };
            self.low = !charging && battery <= limit;
        }
        let severe = p.thermal.is_some_and(|t| t >= Thermal::Severe);
        if p.battery_temp.is_some() || p.thermal.is_some() {
            let limit = s.overheat_temp as f64;
            let temp = p.battery_temp.unwrap_or(0.0);
            self.hot = severe || if self.hot { temp > limit - TEMP_MARGIN } else { temp >= limit };
        }
        self.action(s)
    }

    fn action(&self, s: &Settings) -> Option<SaverAction> {
        let low = self.low.then_some(s.low_battery_action);
        low.max(self.hot.then_some(s.overheat_action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SaverAction::*;

    fn power(battery: i32, temp: f64) -> Power {
        Power {
            battery: Some(battery),
            charging: Some(false),
            battery_temp: Some(temp),
            thermal: Some(Thermal::None),
        }
    }

    #[test]
    fn battery_with_margin() {
        let s = Settings { low_battery_action: Pause, ..Default::default() };
        let mut v = Saver::default();
        assert_eq!(v.update(&s, &power(21, 30.0)), None);
        assert_eq!(v.update(&s, &power(20, 30.0)), Some(Pause));
        assert_eq!(v.update(&s, &power(24, 30.0)), Some(Pause));
        assert_eq!(v.update(&s, &power(25, 30.0)), None);
        assert_eq!(v.update(&s, &power(24, 30.0)), None);
        let charging = Power { charging: Some(true), ..power(5, 30.0) };
        assert_eq!(v.update(&s, &charging), None);
        let s = Settings { ignore_charging: false, ..s };
        assert_eq!(v.update(&s, &charging), Some(Pause));
        assert_eq!(v.update(&Settings { power_saver_enabled: false, ..s }, &charging), None);
    }

    #[test]
    fn heat_and_priority() {
        let s = Settings { low_battery_action: Notify, ..Default::default() };
        let mut v = Saver::default();
        assert_eq!(v.update(&s, &power(10, 43.0)), Some(Reduce));
        assert_eq!(v.update(&s, &power(10, 40.5)), Some(Reduce));
        assert_eq!(v.update(&s, &power(10, 40.0)), Some(Notify));
        let severe = Power { thermal: Some(Thermal::Severe), ..power(90, 30.0) };
        assert_eq!(v.update(&s, &severe), Some(Reduce));
        assert_eq!(v.update(&s, &power(90, 30.0)), None);
        // старый телефон ничего не сообщает
        assert_eq!(v.update(&s, &Power::default()), None);
    }
}
