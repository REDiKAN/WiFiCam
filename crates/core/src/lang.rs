/// Язык интерфейса: русский для русской системы, иначе английский.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

impl Lang {
    /// `locale` — "ru_RU.UTF-8", "ru-RU", "en" и т. п.
    pub fn from_locale(locale: &str) -> Self {
        let primary = locale.split(['-', '_', '.']).next().unwrap_or("");
        if primary.eq_ignore_ascii_case("ru") {
            Lang::Ru
        } else {
            Lang::En
        }
    }

    pub fn pick<T>(self, ru: T, en: T) -> T {
        match self {
            Lang::Ru => ru,
            Lang::En => en,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_detection() {
        for l in ["ru", "ru_RU.UTF-8", "ru-RU", "RU"] {
            assert_eq!(Lang::from_locale(l), Lang::Ru, "{l}");
        }
        for l in ["", "C", "en_US.UTF-8", "rue", "uk-UA"] {
            assert_eq!(Lang::from_locale(l), Lang::En, "{l}");
        }
    }
}
