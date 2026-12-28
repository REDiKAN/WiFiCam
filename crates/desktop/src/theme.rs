//! Цвета интерфейса: те же шесть тем, что в версии 1.5.

use crate::settings::Theme;
use eframe::egui::{Color32, Context, SystemTheme, ViewportCommand};
use std::cell::Cell;
use wificam_core::lang::Lang;

pub const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

#[derive(Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub window: Color32,
    pub card: Color32,
    pub card_border: Color32,
    pub text: Color32,
    pub secondary: Color32,
    pub muted: Color32,
    pub primary: Color32,
    pub primary_hover: Color32,
    pub primary_pressed: Color32,
    /// Текст на главной кнопке и на включённых переключателях.
    pub on_primary: Color32,
    pub control: Color32,
    pub control_border: Color32,
    pub control_hover: Color32,
    pub checked: Color32,
    pub checked_border: Color32,
    /// Списки и поля ввода.
    pub list: Color32,
    pub list_border: Color32,
    pub list_hover: Color32,
    pub list_selected: Color32,
    pub link: Color32,
    pub green: Color32,
    pub yellow: Color32,
    pub error: Color32,
    pub warning: Color32,
    pub warning_border: Color32,
    pub warning_text: Color32,
    pub preview: Color32,
    pub preview_muted: Color32,
}

const DARK: Palette = Palette {
    dark: true,
    window: rgb(0x0E1117),
    card: rgb(0x161B24),
    card_border: rgb(0x242C3A),
    text: rgb(0xE8ECF2),
    secondary: rgb(0xB9C3D3),
    muted: rgb(0x8B95A7),
    primary: rgb(0x3B7BFF),
    primary_hover: rgb(0x528BFF),
    primary_pressed: rgb(0x2F66DB),
    on_primary: rgb(0xFFFFFF),
    control: rgb(0x1E2430),
    control_border: rgb(0x2E3646),
    control_hover: rgb(0x262E3D),
    checked: rgb(0x2B4F8F),
    checked_border: rgb(0x4C8DFF),
    list: rgb(0x0E131B),
    list_border: rgb(0x2A3242),
    list_hover: rgb(0x1C2330),
    list_selected: rgb(0x26406B),
    link: rgb(0x6FA8FF),
    green: rgb(0x3FD18A),
    yellow: rgb(0xF0B43C),
    error: rgb(0xFF8A8A),
    warning: rgb(0x2A2113),
    warning_border: rgb(0x6B5220),
    warning_text: rgb(0xF2D08A),
    preview: rgb(0x04060A),
    preview_muted: rgb(0x4E5A6E),
};

const CORP_BLUE: Palette = Palette {
    dark: true,
    window: rgb(0x0A192B),
    card: rgb(0x0F2439),
    card_border: rgb(0x1E3D5C),
    text: rgb(0xEAF3FC),
    secondary: rgb(0xB9D2EA),
    muted: rgb(0x85A4C4),
    primary: rgb(0x2E7BE6),
    primary_hover: rgb(0x4A91F2),
    primary_pressed: rgb(0x2065C4),
    on_primary: rgb(0xFFFFFF),
    control: rgb(0x15314E),
    control_border: rgb(0x274A70),
    control_hover: rgb(0x1C4068),
    checked: rgb(0x1F4E8C),
    checked_border: rgb(0x5FA4FF),
    list: rgb(0x081A2E),
    list_border: rgb(0x274A70),
    list_hover: rgb(0x163555),
    list_selected: rgb(0x1F4776),
    link: rgb(0x7FB9FF),
    green: rgb(0x46D19A),
    yellow: rgb(0xF2B84B),
    error: rgb(0xFF7A7A),
    warning: rgb(0x152B44),
    warning_border: rgb(0x3D6EA6),
    warning_text: rgb(0xD6E9FF),
    preview: rgb(0x040C18),
    preview_muted: rgb(0x54708E),
};

const MONO: Palette = Palette {
    dark: true,
    window: rgb(0x0A0A0A),
    card: rgb(0x141414),
    card_border: rgb(0x2C2C2C),
    text: rgb(0xF2F2F2),
    secondary: rgb(0xC8C8C8),
    muted: rgb(0x8F8F8F),
    primary: rgb(0xEDEDED),
    primary_hover: rgb(0xFFFFFF),
    primary_pressed: rgb(0xCFCFCF),
    on_primary: rgb(0x0A0A0A),
    control: rgb(0x1A1A1A),
    control_border: rgb(0x3A3A3A),
    control_hover: rgb(0x262626),
    checked: rgb(0xE8E8E8),
    checked_border: rgb(0xFFFFFF),
    list: rgb(0x0F0F0F),
    list_border: rgb(0x3A3A3A),
    list_hover: rgb(0x242424),
    list_selected: rgb(0x3A3A3A),
    link: rgb(0xFFFFFF),
    green: rgb(0xDADADA),
    yellow: rgb(0xBDBDBD),
    error: rgb(0xFFFFFF),
    warning: rgb(0x1E1E1E),
    warning_border: rgb(0x5C5C5C),
    warning_text: rgb(0xDDDDDD),
    preview: rgb(0x000000),
    preview_muted: rgb(0x6E6E6E),
};

const SAND: Palette = Palette {
    dark: false,
    window: rgb(0xF2E7D3),
    card: rgb(0xFBF5EA),
    card_border: rgb(0xE0CEB0),
    text: rgb(0x3A2E20),
    secondary: rgb(0x6B5842),
    muted: rgb(0x8A765E),
    primary: rgb(0xBE7426),
    primary_hover: rgb(0xD1883A),
    primary_pressed: rgb(0xA3611C),
    on_primary: rgb(0xFFFFFF),
    control: rgb(0xF3E8D4),
    control_border: rgb(0xD9C5A4),
    control_hover: rgb(0xEADBC0),
    checked: rgb(0x8C5A2B),
    checked_border: rgb(0xC2782A),
    list: rgb(0xFFFBF4),
    list_border: rgb(0xD9C5A4),
    list_hover: rgb(0xF1E4CF),
    list_selected: rgb(0xE7D3B4),
    link: rgb(0xA25B12),
    green: rgb(0x2E7D4F),
    yellow: rgb(0xA86500),
    error: rgb(0xB3412E),
    warning: rgb(0xFFF3D6),
    warning_border: rgb(0xE0BF76),
    warning_text: rgb(0x6B4A00),
    preview: rgb(0x1B140B),
    preview_muted: rgb(0x8A7A64),
};

const MINT: Palette = Palette {
    dark: false,
    window: rgb(0xE6F6F2),
    card: rgb(0xF7FFFC),
    card_border: rgb(0xBEE2D9),
    text: rgb(0x123B36),
    secondary: rgb(0x3C625D),
    muted: rgb(0x5E8882),
    primary: rgb(0x0E9C89),
    primary_hover: rgb(0x17B39D),
    primary_pressed: rgb(0x0B8373),
    on_primary: rgb(0xFFFFFF),
    control: rgb(0xEFFAF7),
    control_border: rgb(0xB5DAD2),
    control_hover: rgb(0xDDF2ED),
    checked: rgb(0x0E7F72),
    checked_border: rgb(0x16A394),
    list: rgb(0xFFFFFF),
    list_border: rgb(0xB5DAD2),
    list_hover: rgb(0xE3F4EF),
    list_selected: rgb(0xC9E9E2),
    link: rgb(0x087F73),
    green: rgb(0x0C8A63),
    yellow: rgb(0xA86500),
    error: rgb(0xC23B3B),
    warning: rgb(0xFFF3D6),
    warning_border: rgb(0xE0BF76),
    warning_text: rgb(0x6B4A00),
    preview: rgb(0x04120F),
    preview_muted: rgb(0x5E8882),
};

const LAVENDER: Palette = Palette {
    dark: false,
    window: rgb(0xF1ECFA),
    card: rgb(0xFAF8FF),
    card_border: rgb(0xD9CEEE),
    text: rgb(0x2E2346),
    secondary: rgb(0x564973),
    muted: rgb(0x7A6E92),
    primary: rgb(0x7B5BD6),
    primary_hover: rgb(0x8C6EE3),
    primary_pressed: rgb(0x6848C1),
    on_primary: rgb(0xFFFFFF),
    control: rgb(0xF4EFFC),
    control_border: rgb(0xD5C9EC),
    control_hover: rgb(0xE8E0F7),
    checked: rgb(0x6B4CC9),
    checked_border: rgb(0x9A82E8),
    list: rgb(0xFFFFFF),
    list_border: rgb(0xD5C9EC),
    list_hover: rgb(0xEDE6F9),
    list_selected: rgb(0xDCD0F3),
    link: rgb(0x6544C0),
    green: rgb(0x2E7D5B),
    yellow: rgb(0xA86500),
    error: rgb(0xC0392B),
    warning: rgb(0xFFF3D6),
    warning_border: rgb(0xE0BF76),
    warning_text: rgb(0x6B4A00),
    preview: rgb(0x0C0A16),
    preview_muted: rgb(0x7A6E92),
};

/// Плашки поверх видео одинаковы во всех темах.
pub const ON_VIDEO: &Palette = &DARK;

impl Theme {
    pub const ALL: [Self; 6] =
        [Self::Dark, Self::CorpBlue, Self::Mono, Self::Sand, Self::Mint, Self::Lavender];

    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK,
            Self::CorpBlue => &CORP_BLUE,
            Self::Mono => &MONO,
            Self::Sand => &SAND,
            Self::Mint => &MINT,
            Self::Lavender => &LAVENDER,
        }
    }

    pub fn name(self, l: Lang) -> &'static str {
        match self {
            Self::Dark => l.pick("Стандартная тёмная", "Standard dark"),
            Self::CorpBlue => l.pick("Корпоративный синий", "Corporate blue"),
            Self::Mono => l.pick("Чистый монохром", "Pure monochrome"),
            Self::Sand => l.pick("Тёплый песочный", "Warm sand"),
            Self::Mint => l.pick("Свежий мятно-бирюзовый", "Fresh mint"),
            Self::Lavender => l.pick("Лавандовый пастельный", "Pastel lavender"),
        }
    }
}

thread_local! {
    /// Окно рисуется в одном потоке.
    static CURRENT: Cell<Theme> = const { Cell::new(Theme::Dark) };
}

/// Цвета выбранной темы.
pub fn colors() -> &'static Palette {
    CURRENT.get().palette()
}

/// Переключает тему, заголовок окна — вместе с ней.
pub fn select(ctx: &Context, theme: Theme) {
    CURRENT.set(theme);
    let system = if theme.palette().dark { SystemTheme::Dark } else { SystemTheme::Light };
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(system));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |c: Color32| {
            let [r, g, b, _] = eframe::egui::Rgba::from(c).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    /// Опечатка в палитре сделала бы текст нечитаемым.
    #[test]
    fn text_is_readable() {
        for t in Theme::ALL {
            let p = t.palette();
            for (what, a, b, min) in [
                ("text", p.text, p.card, 7.0),
                ("control", p.text, p.control, 7.0),
                ("control hover", p.text, p.control_hover, 7.0),
                ("list", p.text, p.list_selected, 7.0),
                ("secondary", p.secondary, p.card, 4.5),
                ("muted", p.muted, p.card, 3.5),
                ("checked", p.on_primary, p.checked, 4.5),
                ("primary", p.on_primary, p.primary, 3.0),
                ("error", p.error, p.card, 4.5),
                ("link", p.link, p.card, 4.5),
                ("warning", p.warning_text, p.warning, 4.5),
            ] {
                let c = contrast(a, b);
                assert!(c >= min, "{t:?} {what}: {c}");
            }
            assert_eq!(p.dark, contrast(p.window, Color32::WHITE) > 4.5, "{t:?}");
        }
    }
}
