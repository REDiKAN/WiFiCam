//! Окно приложения.

use crate::client::Pairing;
use crate::discovery::Phone;
use crate::engine::{Action, Engine, Snapshot};
use crate::looks;
use crate::pipeline::FrameStore;
use crate::recorder;
use crate::session::{CodecSupport, Link, Outdated, Session};
use crate::settings::{BlurMode, Resolution, Theme, FPS};
use crate::settings_ui::{saver_notice, sound_card, Page};
use crate::theme::{self, colors, ON_VIDEO};
use crate::tools::Tools;
use crate::update;
use crate::usb;
use crate::vcam::Problem;
use eframe::egui::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wificam_core::convert::nv12_to_rgba_scaled;
use wificam_core::geometry::fit_rect;
use wificam_core::lang::Lang;
use wificam_core::pairing::CODE_LEN;
use wificam_core::proto::{
    CameraSide, Choice, Codec, Effect, Flicker, Processing, WhiteBalance, BITRATE_RANGE,
};

const PANEL_WIDTH: f32 = 600.0;
/// Один столбец справа в высоком окне.
const SIDE_WIDTH: f32 = 304.0;
const CARD_GAP: f32 = 10.0;
/// Кнопки и строка статистики под превью.
const BAR_HEIGHT: f32 = 58.0;
const MARGIN: i8 = 16;
/// Столько ждём второй щелчок, прежде чем считать первый одиночным (как в egui).
const DOUBLE_CLICK: Duration = Duration::from_millis(300);
/// Сколько видно, куда сохранена запись.
const RECORDING_NOTE: Duration = Duration::from_secs(8);
const ZOOM_WHEEL_STEP: f64 = 0.25;
/// Меньшие значения выставляет только автоматика.
const SLIDER_MIN_BITRATE: u32 = 1_000_000;

pub struct App {
    session: Arc<Mutex<Session>>,
    /// Нет в тестах интерфейса.
    engine: Option<Arc<Engine>>,
    preview: Preview,
    /// Картинка второго телефона в углу превью.
    second: Preview,
    /// Открытое окно своих пресетов.
    presets: Option<PresetEditor>,
    /// Просьбу обновить приложение отложили до следующего запуска.
    update_later: bool,
    tools: Tools,
    /// Поле ввода адреса открыто.
    address: Option<Address>,
    /// Открытая страница настроек.
    settings: Option<Page>,
    /// Введённая часть кода или пароля с телефона.
    code: String,
    theme: Theme,
    /// Нажата кнопка снимка: он делается, когда сессия уже не заблокирована.
    snapshot: bool,
    /// Высота карточек под превью и добавка к коротким столбцам — из прошлого кадра.
    below: f32,
    stretch: [f32; 2],
}

#[derive(Clone, Copy)]
enum Card {
    Phone,
    Camera,
    Background,
    Presets,
    Zoom,
    Focus,
    Video,
    Sound,
}

/// В высоком окне видео занимает почти всю ширину, а часть карточек уходит под него.
fn is_tall(window: Vec2) -> bool {
    let video = window.x - SIDE_WIDTH - 3.0 * MARGIN as f32;
    window.y >= 960.0 && video >= 620.0 && window.y >= video * 9.0 / 16.0 * 0.85 + 380.0
}

#[derive(Default)]
struct PresetEditor {
    name: String,
    /// Поле уже получило фокус.
    focused: bool,
    /// Удаление ждёт второго нажатия.
    confirm: Option<usize>,
}

#[derive(Default)]
pub struct Address {
    text: String,
    wrong: bool,
}

#[derive(Default)]
pub struct Preview {
    texture: Option<TextureHandle>,
    shown: (u64, [usize; 2]),
    rgba: Vec<u8>,
    /// Одиночный щелчок ждёт, не окажется ли он двойным.
    pending_focus: Option<(f64, f64, Instant)>,
}

impl App {
    pub fn start(ctx: &Context, engine: Arc<Engine>) -> Self {
        engine.window.attach(Some(ctx.clone()));
        Self::new(ctx, engine.session.clone(), Some(engine))
    }

    fn new(ctx: &Context, session: Arc<Mutex<Session>>, engine: Option<Arc<Engine>>) -> Self {
        let (lang, theme) = {
            let s = session.lock().unwrap();
            (s.lang, s.settings.theme)
        };
        theme::select(ctx, theme);
        apply_theme(ctx);
        Self {
            tools: Tools::new(lang),
            session,
            engine,
            preview: Preview::default(),
            second: Preview::default(),
            presets: None,
            update_later: false,
            address: None,
            settings: None,
            code: String::new(),
            theme,
            snapshot: false,
            below: 330.0,
            stretch: [0.0; 2],
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let session = self.session.clone();
        let mut s = session.lock().unwrap();
        s.tick();
        let engine = self.engine.clone();
        let problem = engine.as_ref().and_then(|e| e.cameras.output.problem());
        if engine.as_ref().is_some_and(|e| e.window.take_settings_request()) && self.settings.is_none() {
            self.settings = Some(Page::new());
        }
        self.tools.set_lang(s.lang);
        if self.theme != s.settings.theme {
            self.theme = s.settings.theme;
            theme::select(ui.ctx(), self.theme);
            apply_theme(ui.ctx());
            ui.ctx().request_repaint();
        }
        let window = ui.available_size();
        // страница настроек рассчитана на широкую панель
        let tall = is_tall(window) && self.settings.is_none();
        let panel = if tall { SIDE_WIDTH } else { PANEL_WIDTH };
        Panel::right(if tall { "side" } else { "controls" })
            .exact_size(panel + 2.0 * MARGIN as f32)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new().fill(colors().window).inner_margin(Margin { left: 0, ..Margin::same(MARGIN) }),
            )
            .show(ui, |ui| {
                let id = if self.settings.is_some() { "settings" } else { "main" };
                ScrollArea::vertical().id_salt(id).auto_shrink(false).show(ui, |ui| {
                    if let Some(page) = &mut self.settings {
                        if !page.show(ui, &mut s, engine.as_deref()) {
                            self.settings = None;
                        }
                    } else {
                        self.controls(ui, &mut s, tall, problem);
                    }
                });
            });
        CentralPanel::default().frame(Frame::new().fill(colors().window).inner_margin(MARGIN)).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.y = CARD_GAP;
                let below = BAR_HEIGHT + CARD_GAP + if tall { self.below + CARD_GAP } else { 0.0 };
                let size = vec2(ui.available_width(), (ui.available_height() - below).max(200.0));
                let area = ui.allocate_ui(size, |ui| self.preview.show(ui, &mut s)).response.rect;
                self.second.show_second(ui, &mut s, area);
                self.bar(ui, &mut s, engine.as_deref());
                if !tall {
                    return;
                }
                let cards = [&[Card::Video, Card::Presets][..], &[Card::Focus]];
                let below = ui.scope(|ui| self.columns(ui, &mut s, cards)).response.rect.height();
                if (below - self.below).abs() > 0.5 {
                    self.below = below;
                    ui.ctx().request_repaint();
                }
            },
        );
        if s.pairing.is_none() {
            // код может просить и второй телефон
            s.with_other(|s| self.pairing_window(ui.ctx(), s)).unwrap_or_else(|| self.code.clear());
        } else {
            self.pairing_window(ui.ctx(), &mut s);
        }
        self.presets_window(ui.ctx(), &mut s);
        if let Some(e) = engine.filter(|_| std::mem::take(&mut self.snapshot)) {
            drop(s);
            e.act(Action::Snapshot);
            s = session.lock().unwrap();
        }
        let next = if s.has_pending() || self.preview.pending_focus.is_some() { 30 } else { 250 };
        ui.ctx().request_repaint_after(Duration::from_millis(next));
    }
}

fn apply_theme(ctx: &Context) {
    let c = colors();
    ctx.set_theme(if c.dark { eframe::egui::Theme::Dark } else { eframe::egui::Theme::Light });
    // в оба стиля egui: какой из них действует, решает не только set_theme
    ctx.all_styles_mut(|style| {
        style.visuals = if c.dark { Visuals::dark() } else { Visuals::light() };
        for (kind, size) in [
            (TextStyle::Heading, 24.0),
            (TextStyle::Body, 13.0),
            (TextStyle::Button, 13.0),
            (TextStyle::Small, 11.5),
        ] {
            style.text_styles.insert(kind, FontId::proportional(size));
        }
        style.interaction.selectable_labels = false;
        style.spacing.item_spacing = vec2(8.0, 8.0);
        let v = &mut style.visuals;
        v.override_text_color = None;
        v.panel_fill = c.window;
        v.window_fill = c.card;
        v.window_stroke = Stroke::new(1.0, c.card_border);
        v.extreme_bg_color = c.list;
        v.text_edit_bg_color = Some(c.list);
        v.hyperlink_color = c.link;
        v.weak_text_color = Some(c.muted);
        v.selection.bg_fill = colors().checked;
        v.selection.stroke = Stroke::new(1.0, c.on_primary);
        v.disabled_alpha = 0.45;
        v.slider_trailing_fill = true;
        for (w, fill) in [
            (&mut v.widgets.inactive, colors().control),
            (&mut v.widgets.hovered, colors().control_hover),
            (&mut v.widgets.active, colors().control_hover),
        ] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, colors().control_border);
            w.fg_stroke = Stroke::new(1.0, colors().text);
            w.corner_radius = CornerRadius::same(8);
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.fg_stroke.color = colors().text;
    });
}

// ---------------------------------------------------------------- элементы

pub fn card(ui: &mut Ui, title: &str, content: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(colors().card)
        .stroke(Stroke::new(1.0, colors().card_border))
        .corner_radius(10)
        .inner_margin(13)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Ui::columns растягивает строки по ширине
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(title).size(11.0).strong().color(colors().muted));
                content(ui);
            });
        });
}

pub fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(colors().secondary));
}

pub fn hint(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(colors().muted));
}

/// Ряд кнопок-переключателей одинаковой ширины; возвращает нажатую.
/// Кнопка: (подпись, включена, доступна, подсказка).
pub fn toggles<const N: usize>(ui: &mut Ui, buttons: [(&str, bool, bool, &str); N]) -> Option<usize> {
    toggle_row(ui, &buttons, N)
}

/// Ряд, рассчитанный на `columns` кнопок; их может быть и меньше.
fn toggle_row(ui: &mut Ui, buttons: &[(&str, bool, bool, &str)], columns: usize) -> Option<usize> {
    let gap = if columns > 2 { 6.0 } else { 8.0 };
    let width = (ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32;
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        // иначе пять кнопок в ряду не поместятся в карточку
        ui.spacing_mut().button_padding.x = 3.0;
        for (i, (text, on, enabled, tip)) in buttons.iter().copied().enumerate() {
            let border = if on { colors().checked_border } else { colors().control_border };
            let button =
                Button::new(text).selected(on).stroke(Stroke::new(1.0, border)).min_size(vec2(width, 34.0));
            let mut r = ui.add_enabled(enabled, button);
            if !tip.is_empty() {
                r = r.on_hover_text(tip).on_disabled_hover_text(tip);
            }
            if r.clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

pub fn warning(ui: &mut Ui, content: impl FnOnce(&mut Ui, Color32)) {
    Frame::new()
        .fill(colors().warning)
        .stroke(Stroke::new(1.0, colors().warning_border))
        .corner_radius(10)
        .inner_margin(13)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui, colors().warning_text);
        });
}

pub fn primary(ui: &mut Ui, text: &str, enabled: bool, height: f32) -> bool {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (w, fill) in [
            (&mut w.inactive, colors().primary),
            (&mut w.hovered, colors().primary_hover),
            (&mut w.active, colors().primary_pressed),
        ] {
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke.color = colors().on_primary;
        }
        let size = vec2(ui.available_width(), height);
        let button = Button::new(RichText::new(text).strong());
        ui.add_enabled_ui(enabled, |ui| ui.add_sized(size, button).clicked()).inner
    })
    .inner
}

/// Ползунок со значением справа; возвращает новое значение, если его сдвинули.
pub fn slider(
    ui: &mut Ui,
    name: &str,
    enabled: bool,
    value: f64,
    range: (f64, f64),
    step: f64,
    text: &str,
) -> Option<f64> {
    let mut v = value;
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let color = if enabled { colors().text } else { colors().muted };
            ui.add(Label::new(RichText::new(text).size(12.0).color(color)));
            ui.spacing_mut().slider_width = ui.available_width();
            let w = Slider::new(&mut v, range.0..=range.1).show_value(false);
            let r = ui.add_enabled(enabled, w);
            r.widget_info(|| WidgetInfo::slider(enabled, value, name));
            r.changed()
        })
        .inner
    })
    .inner
    // Slider::step_by округлял бы и значение, которое никто не трогал, и слал бы его телефону
    .then(|| ((v / step).round() * step).clamp(range.0, range.1))
}

pub fn camera_label(lang: Lang, camera: CameraSide) -> &'static str {
    match camera {
        CameraSide::Back => lang.pick("Основная", "Back"),
        CameraSide::Front => lang.pick("Фронтальная", "Front"),
    }
}

// ---------------------------------------------------------------- панель управления

impl App {
    fn card(&mut self, ui: &mut Ui, s: &mut Session, which: Card, stretch: f32) {
        let l = s.lang;
        let title = match which {
            Card::Phone => l.pick("ТЕЛЕФОН", "PHONE"),
            Card::Camera => l.pick("КАМЕРА И ЗЕРКАЛО", "CAMERA AND MIRROR"),
            Card::Presets => l.pick("ПРЕСЕТЫ", "PRESETS"),
            Card::Background => l.pick("ФОН", "BACKGROUND"),
            Card::Zoom => l.pick("ЗУМ И ОБЪЕКТИВ", "ZOOM AND LENS"),
            Card::Focus => l.pick("ФОКУС И ЭКСПОЗИЦИЯ", "FOCUS AND EXPOSURE"),
            Card::Video => l.pick("ВИДЕО", "VIDEO"),
            Card::Sound => l.pick("ЗВУК С ТЕЛЕФОНА", "PHONE SOUND"),
        };
        card(ui, title, |ui| {
            match which {
                Card::Phone => phone_card(ui, s, &mut self.address),
                Card::Camera => camera_card(ui, s),
                Card::Presets => presets_card(ui, s, &mut self.presets),
                Card::Background => background_card(ui, s),
                Card::Zoom => zoom_card(ui, s),
                Card::Focus => {
                    focus_card(ui, s);
                    let tip = l.pick(
                        "Поворот, выдержка, ручной фокус, резкость, эффекты, битрейт и кодек",
                        "Rotation, shutter speed, manual focus, sharpness, effects, bitrate and codec",
                    );
                    let text = l.pick("Другие настройки камеры…", "More camera settings…");
                    if toggles(ui, [(text, false, true, tip)]).is_some() {
                        self.settings = Some(Page::camera());
                    }
                }
                Card::Video => video_card(ui, s),
                Card::Sound => sound_card(ui, s),
            }
            ui.expand_to_include_y(ui.min_rect().bottom() + stretch);
        });
    }

    /// Два столбца с общей нижней границей: последняя карточка короткого столбца вытягивается.
    fn columns(&mut self, ui: &mut Ui, s: &mut Session, cards: [&[Card]; 2]) {
        let old = self.stretch;
        let mut natural = [0.0; 2];
        ui.columns(2, |c| {
            for (i, ui) in c.iter_mut().enumerate() {
                ui.spacing_mut().item_spacing.y = CARD_GAP;
                for (n, which) in cards[i].iter().enumerate() {
                    let last = n + 1 == cards[i].len();
                    self.card(ui, s, *which, if last { old[i] } else { 0.0 });
                }
                natural[i] = ui.min_rect().height() - old[i];
            }
        });
        let max = natural[0].max(natural[1]);
        let new = natural.map(|h| max - h);
        if (0..2).any(|i| (new[i] - old[i]).abs() > 0.5) {
            self.stretch = new;
            ui.ctx().request_repaint();
        }
    }

    fn controls(&mut self, ui: &mut Ui, s: &mut Session, tall: bool, problem: Option<Problem>) {
        let l = s.lang;
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new("WiFiCam").heading().strong().color(colors().text));
        ui.label(
            RichText::new(l.pick("Телефон как веб-камера для Discord", "Your phone as a webcam for Discord"))
                .color(colors().muted),
        );
        ui.add_space(6.0);
        if let Some(text) = saver_notice(s) {
            warning(ui, |ui, color| {
                ui.label(RichText::new(text).size(12.0).color(color));
            });
        }
        self.outdated_notice(ui, s);
        let updates = self.engine.as_ref().map(|e| e.updates.state());
        if let Some(update::State::Available { version, url }) = updates {
            warning(ui, |ui, _| {
                ui.hyperlink_to(format!("{} {version}", l.pick("Вышла версия", "New version:")), url);
            });
        }
        if tall {
            ui.spacing_mut().item_spacing.y = CARD_GAP;
            for c in [Card::Phone, Card::Camera, Card::Background, Card::Zoom, Card::Sound] {
                self.card(ui, s, c, 0.0);
            }
        } else {
            let left = [Card::Phone, Card::Camera, Card::Background, Card::Zoom];
            self.columns(ui, s, [&left, &[Card::Video, Card::Focus, Card::Presets, Card::Sound]]);
            ui.add_space(CARD_GAP - ui.spacing().item_spacing.y);
        }
        self.tools.show(ui, problem);
        ui.add_space(4.0);
        hint(
            ui,
            l.pick(
                "В Discord: Настройки пользователя › Голос и видео › Камера › «WiFiCam Virtual Camera».",
                "In Discord: User Settings › Voice & Video › Camera › “WiFiCam Virtual Camera”.",
            ),
        );
    }
}

impl App {
    /// Код с телефона при первом подключении.
    fn pairing_window(&mut self, ctx: &Context, s: &mut Session) {
        let l = s.lang;
        let Some(step) = s.pairing else {
            self.code.clear();
            return;
        };
        if let Pairing::Password { wrong } = step {
            return self.password_window(ctx, s, wrong);
        }
        let (mut submit, mut cancel) = (false, false);
        let modal = Modal::new(Id::unique("pairing")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(RichText::new(l.pick("Сопряжение с телефоном", "Pair with the phone")).size(16.0));
            if step == Pairing::Open {
                caption(
                    ui,
                    l.pick(
                        "Откройте WiFiCam на телефоне: на его экране появится код.",
                        "Open WiFiCam on the phone: a code will appear on its screen.",
                    ),
                );
            } else {
                caption(
                    ui,
                    l.pick(
                        "Введите код с экрана телефона. Это нужно один раз.",
                        "Enter the code from the phone's screen. You only do this once.",
                    ),
                );
                let ready = matches!(step, Pairing::Code { .. });
                let field = TextEdit::singleline(&mut self.code)
                    .hint_text("000000")
                    .char_limit(CODE_LEN)
                    .font(FontId::proportional(22.0))
                    .desired_width(f32::INFINITY);
                let field = ui.add_enabled(ready, field);
                field.widget_info(|| WidgetInfo::labeled(Role::TextInput, ready, "PIN"));
                self.code.retain(|c| c.is_ascii_digit());
                if step == (Pairing::Code { wrong: true }) {
                    let text =
                        l.pick("Код не подошёл, попробуйте ещё раз.", "That code did not work, try again.");
                    ui.label(RichText::new(text).size(12.0).color(colors().error));
                }
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if ready && !field.has_focus() && !enter {
                    field.request_focus();
                }
                let complete = ready && self.code.len() == CODE_LEN;
                submit = primary(ui, l.pick("Подключить", "Pair"), complete, 34.0) || enter && complete;
            }
            cancel = ui.button(l.pick("Отмена", "Cancel")).clicked();
        });
        if submit {
            s.enter_code(&std::mem::take(&mut self.code));
        } else if cancel || modal.should_close() {
            s.toggle_connection();
        }
    }

    /// Пароль, заданный на телефоне с версией 1.6–1.7.
    fn password_window(&mut self, ctx: &Context, s: &mut Session, wrong: bool) {
        let l = s.lang;
        let (mut submit, mut cancel) = (false, false);
        let modal = Modal::new(Id::unique("password")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(RichText::new(l.pick("Пароль телефона", "Phone password")).size(16.0));
            caption(
                ui,
                l.pick(
                    "Введите пароль, заданный в WiFiCam на телефоне. Видео и звук будут зашифрованы.",
                    "Enter the password set in WiFiCam on the phone. Video and sound will be encrypted.",
                ),
            );
            let field = ui.add(TextEdit::singleline(&mut self.code).desired_width(f32::INFINITY));
            field.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Password"));
            if wrong {
                let text = l.pick("Пароль не подошёл.", "That password did not work.");
                ui.label(RichText::new(text).size(12.0).color(colors().error));
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !field.has_focus() && !enter {
                field.request_focus();
            }
            let ready = !self.code.trim().is_empty();
            submit = primary(ui, l.pick("Подключить", "Connect"), ready, 34.0) || enter && ready;
            cancel = ui.button(l.pick("Отмена", "Cancel")).clicked();
        });
        if submit {
            s.enter_password(&std::mem::take(&mut self.code));
        } else if cancel || modal.should_close() {
            s.toggle_connection();
        }
    }

    fn presets_window(&mut self, ctx: &Context, s: &mut Session) {
        let l = s.lang;
        let Some(editor) = &mut self.presets else { return };
        let mut close = false;
        let modal = Modal::new(Id::unique("presets")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new(l.pick("Свои пресеты", "My presets")).size(16.0));
            caption(
                ui,
                l.pick(
                    "Пресет запоминает зум, фокус, экспозицию, баланс белого и обработку картинки.",
                    "A preset keeps the zoom, focus, exposure, white balance and picture settings.",
                ),
            );
            let field = TextEdit::singleline(&mut editor.name)
                .hint_text(l.pick("Название", "Name"))
                .char_limit(looks::NAME_LEN)
                .desired_width(f32::INFINITY);
            let field = ui.add(field);
            field.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Preset name"));
            if !std::mem::replace(&mut editor.focused, true) {
                field.request_focus();
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = s.streaming && !editor.name.trim().is_empty();
            let exists = s.settings.presets.iter().any(|p| p.name == editor.name.trim());
            let text = match exists {
                true => l.pick("Заменить нынешними настройками", "Replace with the current settings"),
                false => l.pick("Сохранить нынешние настройки", "Save the current settings"),
            };
            if (primary(ui, text, ready, 34.0) || enter && ready) && s.save_preset(&editor.name) {
                editor.name.clear();
            }
            if !s.streaming {
                hint(ui, l.pick("Сначала подключите телефон.", "Connect the phone first."));
            }
            let mut list = s.settings.presets.clone();
            let mut delete = None;
            ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for (i, p) in list.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        let sure = editor.confirm == Some(i);
                        let text = match sure {
                            true => l.pick("Точно удалить?", "Really delete?"),
                            false => l.pick("Удалить", "Delete"),
                        };
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button(text).clicked() {
                                if sure {
                                    delete = Some(i);
                                } else {
                                    editor.confirm = Some(i);
                                }
                            }
                            let width = ui.available_width();
                            let name = TextEdit::singleline(&mut p.name).char_limit(looks::NAME_LEN);
                            ui.add(name.desired_width(width));
                        });
                    });
                }
            });
            if let Some(i) = delete {
                list.remove(i);
                editor.confirm = None;
            }
            s.update_settings(|s| s.presets = list);
            close = ui.button(l.pick("Готово", "Done")).clicked();
        });
        if close || modal.should_close() {
            // пресет без имени на кнопке не виден
            s.update_settings(|s| {
                s.presets.iter_mut().filter(|p| p.name.trim().is_empty()).for_each(|p| p.name = "…".into())
            });
            self.presets = None;
        }
    }

    /// Одна из программ старее другой.
    fn outdated_notice(&mut self, ui: &mut Ui, s: &mut Session) {
        let l = s.lang;
        let name = |s: &Session| s.target.as_ref().map(|(_, name)| name.clone()).unwrap_or_default();
        let first = s.outdated().map(|o| (o, name(s)));
        let found = first.or_else(|| s.with_other(|s| s.outdated().map(|o| (o, name(s)))).flatten());
        let Some((which, name)) = found.filter(|_| !self.update_later) else { return };
        let (text, button) = match which {
            Outdated::Phone => (
                l.pick(
                    format!("Приложение на телефоне «{name}» устарело: часть функций недоступна."),
                    format!("The app on “{name}” is outdated: some features are unavailable."),
                ),
                l.pick("Обновить на телефоне", "Update the phone app"),
            ),
            Outdated::Pc => (
                l.pick(
                    format!("На телефоне «{name}» более новая версия WiFiCam, чем на компьютере."),
                    format!("“{name}” runs a newer WiFiCam than this computer."),
                ),
                l.pick("Скачать новую версию", "Download the new version"),
            ),
        };
        let mut clicked = false;
        warning(ui, |ui, color| {
            ui.label(RichText::new(text).size(12.0).color(color));
            clicked = primary(ui, button, true, 32.0);
            self.update_later = ui.button(l.pick("Позже", "Later")).clicked();
        });
        match which {
            Outdated::Phone if clicked => self.tools.open_phone_install(),
            Outdated::Pc if clicked => ui.ctx().open_url(OpenUrl::new_tab(crate::update::PROJECT)),
            _ => {}
        }
    }

    /// Кнопки и статистика под превью.
    fn bar(&mut self, ui: &mut Ui, s: &mut Session, engine: Option<&Engine>) {
        let l = s.lang;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let snapshot = match engine.and_then(|e| e.snapshot_note()) {
                Some(Snapshot::Copied) => l.pick("Скопировано ✓", "Copied ✓"),
                Some(Snapshot::NoFrame) => l.pick("Нет кадра", "No picture"),
                Some(Snapshot::Failed) => l.pick("Не удалось", "Failed"),
                None => l.pick("Снимок", "Snapshot"),
            };
            let recording = match s.pipeline.recorder.state() {
                recorder::State::Recording { since, .. } => {
                    Some(format!("{} {}", l.pick("Стоп", "Stop"), recorder::elapsed(since.elapsed())))
                }
                _ => None,
            };
            let audible = s.settings.audio_enabled && !s.settings.mic_muted;
            let buttons = [
                (
                    l.pick("Шторка", "Shutter"),
                    s.pipeline.shutter(),
                    true,
                    l.pick(
                        "Заставка вместо камеры: чёрный кадр или свой экран (Настройки → Шторка)",
                        "A cover instead of the camera: black or your own screen (Settings → Shutter)",
                    ),
                ),
                (
                    snapshot,
                    false,
                    engine.is_some(),
                    l.pick("Скопировать кадр в буфер обмена", "Copy the picture to the clipboard"),
                ),
                (
                    recording.as_deref().unwrap_or(l.pick("Запись", "Record")),
                    recording.is_some(),
                    recording.is_some() || s.streaming,
                    l.pick(
                        "Записать видео в файл в исходном качестве, без зеркала и оверлеев",
                        "Record the video to a file in original quality, without the mirror and overlays",
                    ),
                ),
                (
                    l.pick("Микрофон", "Microphone"),
                    audible,
                    true,
                    l.pick("Передавать звук с телефона", "Send sound from the phone"),
                ),
                (l.pick("Настройки", "Settings"), self.settings.is_some(), true, ""),
            ];
            match toggles(ui, buttons) {
                Some(0) => s.pipeline.set_shutter(!s.pipeline.shutter()),
                Some(1) => self.snapshot = true,
                Some(2) => s.toggle_recording(),
                Some(3) => s.update_settings(|s| (s.audio_enabled, s.mic_muted) = (true, audible)),
                Some(_) => {
                    self.settings = if self.settings.is_some() { None } else { Some(Page::new()) };
                }
                None => {}
            }
            let text = recording_note(s).unwrap_or_else(|| statistics(s));
            ui.add(Label::new(RichText::new(text).size(12.0).color(colors().muted)).truncate());
        });
    }
}

/// Чем закончилась недавняя запись.
pub fn recording_note(s: &Session) -> Option<String> {
    let l = s.lang;
    let (at, text) = match s.pipeline.recorder.state() {
        recorder::State::Saved { file, at } => {
            (at, format!("{}: {}", l.pick("Запись сохранена", "Recording saved"), file.display()))
        }
        recorder::State::Empty { at } => {
            (at, l.pick("Видео не было, записывать нечего.", "There was no video to record.").into())
        }
        recorder::State::Failed { error, at } => {
            (at, format!("{}: {error}", l.pick("Не удалось записать видео", "Could not record the video")))
        }
        recorder::State::Idle | recorder::State::Recording { .. } => return None,
    };
    (at.elapsed() < RECORDING_NOTE).then_some(text)
}

fn statistics(s: &Session) -> String {
    let l = s.lang;
    if !s.streaming || s.stats.fps == 0.0 {
        return l.pick("Статистика появится при трансляции.", "Statistics appear while streaming.").into();
    }
    let (st, mbit) = (&s.stats, l.pick("Мбит/с", "Mbit/s"));
    format!(
        "{:.0} {} · {:.1} {mbit} · {} {:.0} {} · {} {:.0} % · {} {:.1} {mbit} ({})",
        st.fps,
        l.pick("к/с", "fps"),
        st.bitrate / 1e6,
        l.pick("обработка", "processing"),
        st.decode_ms,
        l.pick("мс", "ms"),
        l.pick("потери", "loss"),
        st.loss(s.expected_fps()),
        l.pick("цель", "target"),
        s.target_bitrate() as f64 / 1e6,
        s.active_codec.label(),
    )
}

fn phone_card(ui: &mut Ui, s: &mut Session, address: &mut Option<Address>) {
    let l = s.lang;
    let phones = s.phones.clone();
    Frame::new()
        .fill(colors().list)
        .stroke(Stroke::new(1.0, colors().list_border))
        .corner_radius(8)
        .inner_margin(4)
        .show(ui, |ui| {
            ScrollArea::vertical().max_height(68.0).min_scrolled_height(68.0).auto_shrink(false).show(
                ui,
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for p in &phones {
                        let selected = s.target.as_ref().is_some_and(|(id, _)| *id == p.id);
                        if phone_row(ui, p, selected, !s.want_connected).clicked() {
                            s.select_phone(p);
                        }
                    }
                },
            );
        });
    hint(
        ui,
        &match phones.len() {
            0 => l.pick("Поиск телефонов в сети…", "Looking for phones on the network…").to_owned(),
            n => format!("{}: {n}", l.pick("Найдено устройств", "Devices found")),
        },
    );
    let text = if s.want_connected {
        l.pick("Отключиться", "Disconnect")
    } else {
        l.pick("Подключиться", "Connect")
    };
    if primary(ui, text, s.can_toggle_connection(), 38.0) {
        s.toggle_connection();
    }
    caption(ui, &describe(s).detail);
    second_phone(ui, s);
    if !s.want_connected {
        address_row(ui, s, address);
        usb_row(ui, s);
    }
}

/// Второй телефон: подключить, показать вместо первого, убрать.
fn second_phone(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let taken = |s: &Session, id: &str| {
        let is = |t: &Option<(String, String)>| t.as_ref().is_some_and(|t| t.0 == id);
        is(&s.target) || s.other().is_some_and(|o| is(&o.target))
    };
    if s.other().is_none() {
        if !s.want_connected {
            return;
        }
        let free: Vec<Phone> = s.phones.iter().filter(|p| !taken(s, &p.id)).cloned().collect();
        for p in free {
            let text = format!("{} {}", l.pick("Добавить второй:", "Add as second:"), short(&p.name, 20));
            let tip = l.pick(
                "Подключить одновременно с первым и переключаться между ними",
                "Connect it alongside the first one and switch between them",
            );
            if toggles(ui, [(&text, false, true, tip)]).is_some() {
                s.add_second(&p);
            }
        }
        return;
    }
    ui.separator();
    let (name, wanted, status) = s
        .with_other(|s| {
            let name = s.target.as_ref().map(|(_, name)| name.clone()).unwrap_or_default();
            (name, s.want_connected, describe(s))
        })
        .expect("second phone");
    ui.label(RichText::new(format!("{}: {name}", l.pick("Второй телефон", "Second phone"))).size(12.5));
    caption(ui, if status.detail.is_empty() { status.title } else { &status.detail });
    let first = match wanted {
        true => (
            l.pick("Переключить", "Switch"),
            false,
            s.can_switch(),
            l.pick("Показать в эфире этот телефон", "Put this phone on air"),
        ),
        false => (l.pick("Подключиться", "Connect"), false, true, ""),
    };
    match toggles(ui, [first, (l.pick("Убрать", "Remove"), false, true, "")]) {
        Some(0) if wanted => s.switch_phone(),
        Some(0) => {
            s.with_other(|s| s.toggle_connection());
        }
        Some(_) => s.remove_second(),
        None => {}
    }
}

/// Длинное имя не растягивает кнопку.
fn short(name: &str, max: usize) -> String {
    match name.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", name[..i].trim_end()),
        None => name.to_owned(),
    }
}

/// Обрезает по ширине: у широких букв и девять штук не помещаются на кнопку.
fn fit_text(ui: &Ui, text: &str, width: f32) -> String {
    let font = TextStyle::Button.resolve(ui.style());
    let fits =
        |t: &str| ui.painter().layout_no_wrap(t.to_owned(), font.clone(), Color32::WHITE).size().x <= width;
    let n = text.chars().count();
    (0..=n).rev().map(|n| short(text, n)).find(|t| fits(t)).unwrap_or_default()
}

fn presets_card(ui: &mut Ui, s: &mut Session, editor: &mut Option<PresetEditor>) {
    let l = s.lang;
    let now = s.saved_look();
    let mut chosen = None;
    let ready = looks::built_in(l);
    let buttons = ready
        .each_ref()
        .map(|(name, tip, look)| (*name, s.streaming && now.matches(look), s.streaming, *tip));
    if let Some(i) = toggles(ui, buttons) {
        chosen = Some(ready[i].2.clone());
    }
    // три кнопки, два промежутка и поля внутри кнопок
    let width = (ui.available_width() - 12.0) / 3.0 - 8.0;
    for row in s.settings.presets.chunks(3) {
        let names: Vec<String> = row.iter().map(|p| fit_text(ui, &p.name, width)).collect();
        let buttons: Vec<_> = row
            .iter()
            .zip(&names)
            .map(|(p, n)| (n.as_str(), s.streaming && now.matches(&p.look), s.streaming, p.name.as_str()))
            .collect();
        if let Some(i) = toggle_row(ui, &buttons, 3) {
            chosen = Some(row[i].look.clone());
        }
    }
    if let Some(look) = chosen {
        s.apply_look(&look);
    }
    let tip = l.pick(
        "Сохранить нынешние зум, фокус, экспозицию и цвет одной кнопкой",
        "Save the current zoom, focus, exposure and colour as one button",
    );
    if toggles(ui, [(l.pick("Свои пресеты…", "My presets…"), false, true, tip)]).is_some() {
        *editor = Some(PresetEditor::default());
    }
}

fn usb_row(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let mut on = s.settings.usb;
    let tip = l.pick(
        "Надёжнее и быстрее Wi-Fi. На телефоне нужна «Отладка по USB», на компьютере — adb.",
        "Steadier and faster than Wi-Fi. Needs USB debugging on the phone and adb on the computer.",
    );
    let text = RichText::new(l.pick("Искать и по USB-кабелю", "Look for phones on USB too")).size(12.0);
    if ui.checkbox(&mut on, text).on_hover_text(tip).changed() {
        s.set_usb(on);
    }
    if !on {
        return;
    }
    let text = match s.usb_state() {
        usb::State::Ready | usb::State::Searching => return,
        usb::State::NoAdb => l.pick(
            "Не найдена программа adb (Android Platform Tools).",
            "The adb program (Android Platform Tools) was not found.",
        ),
        usb::State::NoPhone => l.pick(
            "Подключите телефон и включите на нём «Отладку по USB».",
            "Plug the phone in and turn on USB debugging on it.",
        ),
        usb::State::Unauthorized => {
            l.pick("Разрешите отладку на экране телефона.", "Allow debugging on the phone's screen.")
        }
    };
    hint(ui, text);
}

/// Подключение по адресу, если поиск не находит телефон (например, мешает брандмауэр).
fn address_row(ui: &mut Ui, s: &mut Session, address: &mut Option<Address>) {
    let l = s.lang;
    let Some(a) = address else {
        let link = eframe::egui::Link::new(
            RichText::new(l.pick("Телефона нет в списке?", "Phone not listed?")).size(12.0),
        );
        if ui.add(link).clicked() {
            *address = Some(Address::default());
        }
        return;
    };
    caption(ui, l.pick("Введите адрес с экрана телефона:", "Enter the address shown on the phone's screen:"));
    let mut submit = false;
    ui.horizontal(|ui| {
        let field = TextEdit::singleline(&mut a.text).hint_text("192.168.1.50").desired_width(150.0);
        let r = ui.add(field);
        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "IP"));
        if r.changed() {
            a.wrong = false;
        }
        submit = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        submit |= ui.button("OK").clicked();
    });
    if a.wrong {
        ui.label(
            RichText::new(l.pick("Это не похоже на адрес.", "This does not look like an address."))
                .size(12.0)
                .color(colors().error),
        );
    }
    if submit {
        if s.connect_to_address(&a.text) {
            *address = None;
        } else {
            a.wrong = true;
        }
    }
}

fn phone_row(ui: &mut Ui, p: &Phone, selected: bool, enabled: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), sense);
    r.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, enabled, selected, &p.name));
    let fill = match (selected, enabled && r.hovered()) {
        (true, _) => colors().list_selected,
        (_, true) => colors().list_hover,
        _ => Color32::TRANSPARENT,
    };
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, 6, fill);
    let pos = rect.left_top() + vec2(8.0, 6.0);
    painter.text(pos, Align2::LEFT_TOP, &p.name, FontId::proportional(13.0), colors().text);
    let ip = p.addr.ip().to_string();
    painter.text(pos + vec2(0.0, 17.0), Align2::LEFT_TOP, ip, FontId::proportional(11.0), colors().muted);
    r
}

fn camera_card(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let sides = [CameraSide::Back, CameraSide::Front];
    if let Some(i) = toggles(ui, sides.map(|c| (camera_label(l, c), s.camera == c, true, ""))) {
        s.select_camera(sides[i]);
    }
    let mirror = s.pipeline.mirror();
    let clicked = toggles(
        ui,
        [
            (
                l.pick("Зеркало", "Mirror"),
                mirror,
                true,
                l.pick("Горизонтальное отражение изображения", "Flip the picture horizontally"),
            ),
            (
                l.pick("Фонарик", "Torch"),
                s.torch.on,
                s.can_torch(),
                l.pick("Вспышка телефона (только основная камера)", "Phone flash (back camera only)"),
            ),
        ],
    );
    match clicked {
        Some(0) => s.pipeline.set_mirror(!mirror),
        Some(_) => s.toggle_torch(),
        None => {}
    }
}

fn background_card(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let all = [BlurMode::Off, BlurMode::Light, BlurMode::Strong];
    let names = l.pick(["Как есть", "Размыть", "Сильно"], ["As is", "Blur", "Strong blur"]);
    let tip = l.pick(
        "Человек остаётся чётким, фон размывается на этом компьютере",
        "You stay sharp, the background is blurred on this computer",
    );
    let now = s.settings.blur;
    if let Some(i) = toggles(ui, std::array::from_fn::<_, 3, _>(|i| (names[i], now == all[i], true, tip))) {
        s.update_settings(|s| s.blur = all[i]);
    }
    if now != BlurMode::Off {
        hint(ui, l.pick("В записи фон не размыт.", "Recordings are not blurred."));
    }
}

pub fn rotation_card(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let angle = s.pipeline.user_rotation();
    let angles = [0, 90, 180, 270];
    let labels = ["0°", "90°", "180°", "270°"];
    if let Some(i) =
        toggles(ui, std::array::from_fn::<_, 4, _>(|i| (labels[i], angle == angles[i], true, "")))
    {
        s.pipeline.set_user_rotation(angles[i]);
    }
    let portrait = angle % 180 == 90;
    let tip = l.pick(
        "Вертикальное видео (90°/270°): вписывается в кадр 16:9 без искажений",
        "Vertical video (90°/270°), fitted into the 16:9 frame without distortion",
    );
    if toggles(ui, [(l.pick("Портретный режим", "Portrait mode"), portrait, true, tip)]).is_some()
    {
        s.pipeline.set_user_rotation(if portrait { 0 } else { 90 });
    }
}

fn zoom_card(ui: &mut Ui, s: &mut Session) {
    let presets = [(0.5, "0.5×"), (1.0, "1×"), (2.0, "2×"), (3.0, "3×")];
    let can = s.can_zoom();
    if let Some(i) =
        toggles(ui, presets.map(|(p, t)| (t, can && s.zoom.is_preset(p), can && s.zoom.has_preset(p), "")))
    {
        s.zoom_to_preset(presets[i].0);
    }
    let text = format!("{:.1}×", s.zoom.value);
    if let Some(v) =
        slider(ui, s.lang.pick("Зум", "Zoom"), can, s.zoom.value, (s.zoom.min, s.zoom.max), 0.1, &text)
    {
        s.drag_zoom(v);
    }
}

fn focus_card(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let name = l.pick("Экспозиция (EV)", "Exposure (EV)");
    caption(ui, name);
    let e = &s.exposure;
    let supported = s.can_expose();
    let manual = s.look.tuning.manual_exposure.is_some_and(|m| m.enabled);
    let can = supported && !manual;
    let (range, step, text) = if manual {
        ((e.min, e.max.max(e.min + 0.1)), 0.1, l.pick("вручную", "manual").to_owned())
    } else if can {
        ((e.min, e.max), e.step, format!("{:.1} EV", e.value))
    } else {
        ((-2.0, 2.0), 0.1, l.pick("не поддерживается", "not supported").to_owned())
    };
    if let Some(v) = slider(ui, name, can, e.value, range, step, &text) {
        s.drag_exposure(v);
    }
    let look = &s.look;
    let locks = [
        (
            l.pick("Держать EV", "Lock EV"),
            look.exposure_lock == Some(true),
            s.streaming && look.exposure_lock.is_some(),
            l.pick(
                "Яркость и цвет перестают подстраиваться под сцену",
                "Brightness and colour stop adapting to the scene",
            ),
        ),
        (
            l.pick("Держать фокус", "Lock focus"),
            look.focus_lock == Some(true),
            s.streaming && look.focus_lock.is_some(),
            l.pick("Фокус остаётся на текущем расстоянии", "Focus stays at the current distance"),
        ),
    ];
    match toggles(ui, locks) {
        Some(0) => s.toggle_exposure_lock(),
        Some(_) => s.toggle_focus_lock(),
        None => {}
    }
    white_balance_row(ui, s);
    if primary(ui, l.pick("Сброс фокуса", "Reset focus"), s.link == Link::Connected, 32.0) {
        s.reset_focus();
    }
    hint(
        ui,
        l.pick(
            "Клик по превью — фокус, двойной клик — сброс",
            "Click the preview to focus, double-click to reset",
        ),
    );
}

/// Обычные выдержки, как на фотоаппаратах: 1/N секунды.
const SHUTTERS: [u32; 17] =
    [8000, 4000, 2000, 1000, 500, 250, 200, 125, 120, 100, 60, 50, 40, 30, 25, 24, 15];
const ISOS: [u32; 28] = [
    25, 32, 40, 50, 64, 80, 100, 125, 160, 200, 250, 320, 400, 500, 640, 800, 1000, 1250, 1600, 2000, 2500,
    3200, 4000, 5000, 6400, 8000, 10000, 12800,
];

/// Ползунок по готовым значениям: в середине шкалы они идут так же часто, как по краям.
fn stops_slider(
    ui: &mut Ui,
    name: &str,
    enabled: bool,
    value: u32,
    stops: impl Iterator<Item = u32>,
    range: (u32, u32),
    text: &str,
) -> Option<u32> {
    let stops: Vec<u32> = stops.filter(|v| (range.0..=range.1).contains(v)).collect();
    let far = |v: u32| (v as f64 / value.max(1) as f64).ln().abs();
    let at = (0..stops.len()).min_by(|a, b| far(stops[*a]).total_cmp(&far(stops[*b])))?;
    let last = (stops.len() - 1).max(1) as f64;
    let i = slider(ui, name, enabled && stops.len() > 1, at as f64, (0.0, last), 1.0, text)?;
    stops.get(i as usize).copied()
}

fn distance_label(lang: Lang, dioptres: f64) -> String {
    let m = 1.0 / dioptres;
    if m > 10.0 {
        "∞".into()
    } else if m >= 1.0 {
        format!("≈{m:.1} {}", lang.pick("м", "m"))
    } else {
        format!("≈{:.0} {}", m * 100.0, lang.pick("см", "cm"))
    }
}

/// Ручные выдержка, ISO и фокус; ползунки видны, только когда режим включён.
pub fn stabilization_row(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let on = s.look.stabilization;
    let tip = l.pick(
        "Сглаживает дрожание рук; картинка может стать чуть крупнее",
        "Smooths shaky hands; the picture may get slightly cropped",
    );
    let button =
        (l.pick("Стабилизация", "Stabilization"), on == Some(true), s.streaming && on.is_some(), tip);
    if toggles(ui, [button]).is_some() {
        s.toggle_stabilization();
    }
}

pub fn manual_rows(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let (exposure, focus) = (s.look.tuning.manual_exposure, s.look.tuning.manual_focus);
    let unavailable = l.pick("Эта камера телефона так не умеет", "This phone camera cannot do it");
    let tip = |ok: bool, text| if ok { text } else { unavailable };
    let buttons = [
        (
            l.pick("Выдержка и ISO", "Shutter & ISO"),
            exposure.is_some_and(|e| e.enabled),
            s.streaming && exposure.is_some(),
            tip(
                exposure.is_some(),
                l.pick(
                    "Яркость задаёте вы: выдержка и чувствительность не меняются сами",
                    "You set the brightness: shutter and sensitivity stop changing on their own",
                ),
            ),
        ),
        (
            l.pick("Ручной фокус", "Manual focus"),
            focus.is_some_and(|f| f.enabled),
            s.streaming && focus.is_some(),
            tip(
                focus.is_some(),
                l.pick(
                    "Расстояние задаёте вы; клик по превью возвращает автофокус",
                    "You set the distance; clicking the preview returns to autofocus",
                ),
            ),
        ),
    ];
    match toggles(ui, buttons) {
        Some(0) => s.toggle_manual_exposure(),
        Some(_) => s.toggle_manual_focus(),
        None => {}
    }
    if let Some(e) = exposure.filter(|e| e.enabled) {
        let name = l.pick("Выдержка", "Shutter speed");
        caption(ui, name);
        let text = format!("1/{:.0} {}", 1e6 / e.shutter.max(1) as f64, l.pick("с", "s"));
        let stops = SHUTTERS.into_iter().map(|n| 1_000_000 / n);
        let range = (e.shutter_min, e.shutter_max);
        if let Some(v) = stops_slider(ui, name, s.streaming, e.shutter, stops, range, &text) {
            s.drag_manual_exposure(None, Some(v));
        }
        let name = l.pick("Чувствительность", "Sensitivity");
        caption(ui, name);
        let (range, text) = ((e.iso_min, e.iso_max), format!("ISO {}", e.iso));
        if let Some(v) = stops_slider(ui, name, s.streaming, e.iso, ISOS.into_iter(), range, &text) {
            s.drag_manual_exposure(Some(v), None);
        }
    }
    if let Some(f) = focus.filter(|f| f.enabled) {
        let name = l.pick("Расстояние до объекта", "Focus distance");
        caption(ui, name);
        let text = distance_label(l, f.distance);
        if let Some(v) = slider(ui, name, s.streaming, f.distance, (0.0, f.max), f.max / 100.0, &text) {
            s.drag_manual_focus(v);
        }
    }
}

fn mode_row<T: Copy + PartialEq, const N: usize>(
    ui: &mut Ui,
    s: &Session,
    name: &str,
    choice: &Option<Choice<T>>,
    modes: [(T, &str); N],
) -> Option<T> {
    caption(ui, name);
    let unavailable = s.lang.pick("Эта камера телефона так не умеет", "This phone camera cannot do it");
    let buttons = modes.map(|(mode, label)| {
        let ok = choice.as_ref().is_some_and(|c| c.available.contains(&mode));
        let on = choice.as_ref().is_some_and(|c| c.value == mode);
        (label, on, s.streaming && ok, if ok { "" } else { unavailable })
    });
    toggles(ui, buttons).map(|i| modes[i].0)
}

pub fn picture_card(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let off = l.pick("Выкл", "Off");
    let t = s.look.tuning.clone();
    let modes = [
        (Flicker::Auto, l.pick("Авто", "Auto")),
        (Flicker::Hz50, l.pick("50 Гц", "50 Hz")),
        (Flicker::Hz60, l.pick("60 Гц", "60 Hz")),
        (Flicker::Off, off),
    ];
    if let Some(m) = mode_row(ui, s, l.pick("Мерцание ламп", "Light flicker"), &t.flicker, modes)
    {
        s.set_flicker(m);
    }
    let strength = [
        (Processing::Off, off),
        (Processing::Fast, l.pick("Обычно", "Normal")),
        (Processing::High, l.pick("Сильно", "High")),
    ];
    let name = l.pick("Шумоподавление", "Noise reduction");
    if let Some(m) = mode_row(ui, s, name, &t.noise_reduction, strength) {
        s.set_noise_reduction(m);
    }
    if let Some(m) = mode_row(ui, s, l.pick("Резкость", "Sharpness"), &t.sharpness, strength) {
        s.set_sharpness(m);
    }
    let modes = [
        (Effect::Off, l.pick("Нет", "None")),
        (Effect::Mono, l.pick("Ч/б", "B&W")),
        (Effect::Sepia, l.pick("Сепия", "Sepia")),
        (Effect::Negative, l.pick("Негат.", "Neg.")),
        (Effect::Aqua, l.pick("Аква", "Aqua")),
    ];
    if let Some(m) = mode_row(ui, s, l.pick("Эффект", "Effect"), &t.effect, modes) {
        s.set_effect(m);
    }
}

fn white_balance_row(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    caption(ui, l.pick("Баланс белого", "White balance"));
    let buttons = WhiteBalance::ALL.map(|w| {
        let (label, tip) = match w {
            WhiteBalance::Auto => {
                (l.pick("Авто", "Auto"), l.pick("Подбирает камера", "Picked by the camera"))
            }
            WhiteBalance::Incandescent => {
                (l.pick("Лампа", "Bulb"), l.pick("Лампа накаливания", "Incandescent light"))
            }
            WhiteBalance::Fluorescent => {
                (l.pick("Люм.", "Tube"), l.pick("Люминесцентная лампа", "Fluorescent light"))
            }
            WhiteBalance::Daylight => (l.pick("День", "Sun"), l.pick("Дневной свет", "Daylight")),
            WhiteBalance::Cloudy => (l.pick("Тучи", "Cloud"), l.pick("Облачно", "Cloudy")),
        };
        (label, s.look.white_balance == w, s.has_white_balance(w), tip)
    });
    if let Some(i) = toggles(ui, buttons) {
        s.set_white_balance(WhiteBalance::ALL[i]);
    }
}

fn video_card(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let unavailable = l.pick("Эта камера телефона так не умеет", "This phone camera cannot do it");
    caption(ui, l.pick("Разрешение", "Resolution"));
    let buttons = Resolution::ALL.map(|r| {
        let ok = s.max_fps(r).is_some();
        (r.label(), s.settings.resolution == r, ok, if ok { "" } else { unavailable })
    });
    if let Some(i) = toggles(ui, buttons) {
        s.set_resolution(Resolution::ALL[i]);
    }
    caption(ui, l.pick("Кадров в секунду", "Frames per second"));
    let max = s.max_fps(s.settings.resolution).unwrap_or(30);
    let labels = ["15", "24", "30", "60"];
    let buttons = std::array::from_fn::<_, 4, _>(|i| {
        let ok = FPS[i] <= max;
        (labels[i], s.settings.fps == FPS[i], ok, if ok { "" } else { unavailable })
    });
    if let Some(i) = toggles(ui, buttons) {
        s.set_fps(FPS[i]);
    }
}

pub fn bitrate_row(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    let name = l.pick("Битрейт", "Bitrate");
    let mut auto = s.settings.bitrate.is_none();
    ui.horizontal(|ui| {
        caption(ui, name);
        let tip = l.pick("Подбирать по разрешению и частоте кадров", "Pick by resolution and frame rate");
        if ui.checkbox(&mut auto, l.pick("Авто", "Auto")).on_hover_text(tip).changed() {
            s.set_bitrate((!auto).then(|| s.settings.bitrate()));
        }
    });
    let mbit = |bits: u32| bits as f64 / 1e6;
    let value = mbit(s.settings.bitrate());
    let text = format!("{value:.1} {}", l.pick("Мбит/с", "Mbit/s"));
    let range = (mbit(SLIDER_MIN_BITRATE), mbit(BITRATE_RANGE.1));
    if let Some(v) = slider(ui, name, true, value, range, 0.5, &text) {
        s.set_bitrate(Some((v * 1e6) as u32));
    }
}

pub fn codec_row(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    caption(ui, l.pick("Кодек", "Codec"));
    let buttons = Codec::ALL.map(|c| {
        let support = s.codec_support(c);
        let tip = match (support, c) {
            (CodecSupport::NotOnPc, _) => l.pick(
                "FFmpeg на этом компьютере не поддерживает этот кодек",
                "FFmpeg on this computer does not support this codec",
            ),
            (CodecSupport::NotOnPhone, _) => l.pick(
                "Телефон не умеет аппаратно кодировать этот кодек",
                "The phone has no hardware encoder for it",
            ),
            (_, Codec::H264) => l.pick("Работает на всех телефонах", "Works on every phone"),
            _ => l.pick(
                "Лучше качество при том же трафике, выше нагрузка на компьютер",
                "Better quality at the same bitrate, more work for the computer",
            ),
        };
        (c.label(), s.settings.codec == c, support == CodecSupport::Yes, tip)
    });
    if let Some(i) = toggles(ui, buttons) {
        s.set_codec(Codec::ALL[i]);
    }
    if s.streaming && s.active_codec != s.settings.codec {
        let (wanted, used) = (s.settings.codec.label(), s.active_codec.label());
        hint(
            ui,
            &format!("{wanted} {} {used}.", l.pick("недоступен, используется", "is unavailable, using")),
        );
    }
}

// ---------------------------------------------------------------- состояние

struct Description {
    title: &'static str,
    color: Color32,
    detail: String,
}

fn stream_info(s: &Session) -> Option<String> {
    let (w, h) = s.pipeline.frames().size().filter(|_| s.link == Link::Connected)?;
    let codec = s.active_codec.label();
    Some(format!("{w}×{h} · {} {} · {codec}", s.stats.fps.round(), s.lang.pick("к/с", "fps")))
}

fn describe(s: &Session) -> Description {
    let l = s.lang;
    let d = |title, color, detail: String| Description { title, color, detail };
    if !s.want_connected {
        let detail = if s.phones.is_empty() {
            l.pick(
                "Запустите приложение WiFiCam на телефоне в той же Wi-Fi сети — телефон появится в списке.",
                "Start the WiFiCam app on a phone in the same Wi-Fi network and it will appear in the list.",
            )
        } else {
            l.pick(
                "Выберите телефон из списка и нажмите «Подключиться».",
                "Pick a phone in the list and press Connect.",
            )
        };
        let detail = match &s.last_error {
            Some(e) => format!("{e} {detail}"),
            None => detail.into(),
        };
        return d(l.pick("Отключено", "Disconnected"), ON_VIDEO.muted, detail);
    }
    let name = match &s.target {
        Some((_, name)) if !name.trim().is_empty() => name.as_str(),
        _ => l.pick("телефон", "phone"),
    };
    match s.link {
        Link::Connecting => d(
            l.pick("Подключение…", "Connecting…"),
            ON_VIDEO.yellow,
            l.pick(format!("Подключение к «{name}»…"), format!("Connecting to “{name}”…")),
        ),
        Link::Connected if s.streaming => {
            let camera = match s.active_camera {
                CameraSide::Back => l.pick("Камера: основная", "Camera: back"),
                CameraSide::Front => l.pick("Камера: фронтальная", "Camera: front"),
            };
            let protection = match s.encrypted() {
                true => l.pick("зашифровано", "encrypted"),
                false => l.pick("без шифрования", "not encrypted"),
            };
            let detail = match stream_info(s) {
                Some(info) => format!("{camera} · {info} · {protection}"),
                None => format!("{camera} · {protection}"),
            };
            d(l.pick("Трансляция", "Streaming"), ON_VIDEO.green, detail)
        }
        Link::Connected if s.paused() => d(
            l.pick("Пауза", "Paused"),
            ON_VIDEO.yellow,
            l.pick(
                "Камера выключена, чтобы сберечь телефон. Она включится сама.",
                "The camera is off to protect the phone. It turns back on by itself.",
            )
            .into(),
        ),
        Link::Connected => d(
            l.pick("Подключено", "Connected"),
            ON_VIDEO.yellow,
            match &s.last_error {
                None => l.pick("Ожидание видеопотока…", "Waiting for video…").into(),
                Some(e) => format!("{}: {e}", l.pick("Ошибка камеры на телефоне", "Phone camera error")),
            },
        ),
        Link::Idle if s.target_phone().is_some() => {
            let again = l.pick("Повторное подключение…", "Trying again…");
            d(
                l.pick("Переподключение…", "Reconnecting…"),
                ON_VIDEO.yellow,
                s.last_error.as_ref().map_or(again.into(), |e| format!("{e}. {again}")),
            )
        }
        Link::Idle => d(
            l.pick("Ожидание телефона", "Waiting for the phone"),
            ON_VIDEO.yellow,
            l.pick(
                format!("Телефон «{name}» не найден в сети. Запустите приложение WiFiCam на телефоне (тот же Wi-Fi)."),
                format!("“{name}” is not on the network. Start the WiFiCam app on the phone (same Wi-Fi)."),
            ),
        ),
    }
}

// ---------------------------------------------------------------- превью

impl Preview {
    fn show(&mut self, ui: &mut Ui, s: &mut Session) {
        let l = s.lang;
        let area = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(area, Sense::click());
        ui.painter().rect_filled(area, 12, colors().preview);

        let image = s.pipeline.frames().size().map(|size| fit(area.shrink(1.0), size));
        match image {
            Some(rect) => self.paint_frame(ui, &s.pipeline.frames(), rect),
            None => {
                self.texture = None;
                ui.painter().text(
                    area.center(),
                    Align2::CENTER_CENTER,
                    l.pick("Нет сигнала", "No signal"),
                    FontId::proportional(20.0),
                    colors().preview_muted,
                );
            }
        }
        ui.painter().rect_stroke(area, 12, Stroke::new(1.0, colors().card_border), StrokeKind::Inside);

        let status = describe(s);
        badge(ui, area.left_top() + vec2(12.0, 12.0), Align2::LEFT_TOP, status.title, Some(status.color));
        let info = stream_info(s).unwrap_or_else(|| "—".into());
        badge(ui, area.right_bottom() - vec2(12.0, 12.0), Align2::RIGHT_BOTTOM, &info, None);

        self.interact(ui, s, &response, image);
        if image.is_some() {
            response.on_hover_text_at_pointer(l.pick(
                "Клик — фокус, двойной клик — сброс; колесо мыши — зум",
                "Click to focus, double-click to reset, mouse wheel to zoom",
            ));
        }
    }

    /// Второй телефон в углу: щелчок выводит его в эфир. Зрители этого окошка не видят.
    fn show_second(&mut self, ui: &mut Ui, s: &mut Session, area: Rect) {
        let l = s.lang;
        let Some(other) = s.other() else {
            self.texture = None;
            return;
        };
        let frames = other.pipeline.frames();
        let Some(size) = frames.size() else { return };
        let name = other.target.as_ref().map(|(_, name)| short(name, 18)).unwrap_or_default();
        let most = area.size() * 0.28;
        let image = fit(Rect::from_min_size(Pos2::ZERO, most), size).size();
        let rect = Align2::LEFT_BOTTOM.anchor_size(area.left_bottom() + vec2(12.0, -12.0), image);
        let r = ui.interact(rect, Id::unique("second phone"), Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Second phone"));
        self.paint_frame(ui, &frames, rect);
        let border = if r.hovered() { colors().checked_border } else { ON_VIDEO.muted };
        ui.painter().rect_stroke(rect, 2, Stroke::new(1.5, border), StrokeKind::Outside);
        badge(ui, rect.left_top() + vec2(4.0, 4.0), Align2::LEFT_TOP, &name, None);
        let clicked = r.clicked();
        r.on_hover_text(l.pick(
            "Нажмите, чтобы показать этот телефон. Зрители это окошко не видят.",
            "Click to put this phone on air. Viewers do not see this small picture.",
        ));
        if clicked {
            s.switch_phone();
        }
    }

    pub fn paint_frame(&mut self, ui: &Ui, frames: &FrameStore, rect: Rect) {
        let ppp = ui.ctx().pixels_per_point();
        let id = frames.id();
        frames.with_latest(|frame| {
            let Some((nv12, w, h)) = frame else { return };
            // точнее пикселей экрана и самого кадра превью быть незачем
            let size = [
                ((rect.width() * ppp).round() as usize).clamp(1, w),
                ((rect.height() * ppp).round() as usize).clamp(1, h),
            ];
            if self.texture.is_some() && self.shown == (id, size) {
                return;
            }
            self.shown = (id, size);
            nv12_to_rgba_scaled(nv12, w, h, &mut self.rgba, size[0], size[1]);
            let image = ColorImage::from_rgba_premultiplied(size, &self.rgba);
            match &mut self.texture {
                Some(t) => t.set(image, TextureOptions::LINEAR),
                None => self.texture = Some(ui.ctx().load_texture("preview", image, TextureOptions::LINEAR)),
            }
        });
        if let Some(t) = &self.texture {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().image(t.id(), rect, uv, Color32::WHITE);
        }
    }

    fn interact(&mut self, ui: &Ui, s: &mut Session, r: &Response, image: Option<Rect>) {
        let point =
            r.interact_pointer_pos().zip(image).filter(|(p, rect)| rect.contains(*p)).map(|(p, rect)| {
                let v = (p - rect.min) / rect.size();
                (v.x as f64, v.y as f64)
            });
        if r.double_clicked() {
            self.pending_focus = None;
            if point.is_some() {
                s.reset_focus();
            }
        } else if r.clicked() {
            self.pending_focus = point.map(|(x, y)| (x, y, Instant::now() + DOUBLE_CLICK));
        }
        if let Some((x, y, _)) = self.pending_focus.take_if(|(_, _, at)| Instant::now() >= *at) {
            s.focus_at(x, y);
        }

        if r.hovered() {
            let steps: f32 = ui.input(|i| {
                i.events
                    .iter()
                    .map(|e| match e {
                        Event::MouseWheel { unit: MouseWheelUnit::Point, delta, .. } => delta.y / 50.0,
                        Event::MouseWheel { delta, .. } => delta.y,
                        _ => 0.0,
                    })
                    .sum()
            });
            if steps != 0.0 {
                s.drag_zoom(s.zoom.value + steps as f64 * ZOOM_WHEEL_STEP);
            }
        }
    }
}

fn fit(area: Rect, (w, h): (usize, usize)) -> Rect {
    let (x, y, w, h) = fit_rect(area.width() as f64, area.height() as f64, w as f64, h as f64);
    Rect::from_min_size(area.min + vec2(x as f32, y as f32), vec2(w as f32, h as f32))
}

fn badge(ui: &Ui, pos: Pos2, anchor: Align2, text: &str, dot: Option<Color32>) {
    let galley = ui.painter().layout_no_wrap(text.into(), FontId::proportional(12.0), ON_VIDEO.text);
    let indent = if dot.is_some() { 16.0 } else { 0.0 };
    let rect = anchor.anchor_size(pos, galley.size() + vec2(22.0 + indent, 12.0));
    ui.painter().rect_filled(rect, 13, Color32::from_black_alpha(184));
    if let Some(color) = dot {
        ui.painter().circle_filled(rect.left_center() + vec2(15.5, 0.0), 4.5, color);
    }
    ui.painter().galley(rect.min + vec2(11.0 + indent, 6.0), galley, ON_VIDEO.text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::EventSink;
    use crate::settings::Settings;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;
    use std::sync::mpsc;

    fn harness(lang: Lang) -> Harness<'static, App> {
        harness_with(lang, Settings::default())
    }

    fn harness_with(lang: Lang, settings: Settings) -> Harness<'static, App> {
        Harness::builder().with_size([1320.0, 880.0]).build_eframe(move |cc| {
            let (tx, rx) = mpsc::channel();
            let sink = EventSink { tx, wake: Arc::new(|| {}) };
            let mut session = Session::new(settings, lang, None, sink, rx);
            session.persist = false;
            App::new(&cc.egui_ctx, Arc::new(Mutex::new(session)), None)
        })
    }

    /// Кнопки управляют сессией, недоступное без телефона — отключено.
    #[test]
    fn buttons_change_session() {
        let mut h = harness(Lang::En);
        h.step();
        for label in ["720p", "60", "Mirror", "Strong blur"] {
            h.get_by_label(label).click();
            h.step();
        }
        // «Connect» не проверяется: в сети может оказаться настоящий телефон
        for label in ["Torch", "2×", "Reset focus"] {
            assert!(h.get_by_label(label).accesskit_node().is_disabled(), "{label}");
        }
        let s = h.state().session.lock().unwrap();
        assert!(!s.has_pending(), "ползунки никто не трогал");
        assert_eq!(s.settings.blur, BlurMode::Strong);
        assert_eq!((s.settings.resolution, s.settings.fps), (Resolution::P720, 60));
        assert_eq!((s.settings.bitrate, s.settings.bitrate()), (None, 4_500_000));
        assert!(!s.pipeline.mirror());
    }

    /// Ни одна карточка не шире панели.
    #[test]
    fn controls_fit_the_panel() {
        for lang in [Lang::Ru, Lang::En] {
            let mut h = harness(lang);
            h.run_steps(3);
            for label in ["540p", "4K", "60", "3×"] {
                let r = h.get_by_label(label).rect();
                assert!(r.right() <= 1320.0 - MARGIN as f32 - 13.0, "{label} {r:?}");
            }
            let left = 1320.0 - PANEL_WIDTH - 2.0 * MARGIN as f32;
            let r = h.get_by_label(lang.pick("Как есть", "As is")).rect();
            assert!(r.left() >= left, "{r:?}");
            // редкие настройки — на странице настроек, туда ведёт кнопка
            assert!(h.query_by_label("VP9").is_none());
            h.get_by_label(lang.pick("Другие настройки камеры…", "More camera settings…")).click();
            h.run_steps(3);
            for label in ["0°", "VP9", lang.pick("Аква", "Aqua")] {
                let r = h.get_by_label(label).rect();
                let inside = r.left() >= left && r.right() <= 1320.0 - MARGIN as f32 - 13.0;
                assert!(inside && r.bottom() < 880.0, "{label} {r:?}");
            }
            h.get_by_label("90°").click();
            h.get_by_label(lang.pick("Готово", "Done")).click();
            h.run_steps(3);
            assert_eq!(h.state().session.lock().unwrap().pipeline.user_rotation(), 90);
            assert!(h.query_by_label("0°").is_none());
        }
    }

    /// В высоком окне видео почти во всю ширину, карточки под ним и сбоку помещаются целиком.
    #[test]
    fn tall_window() {
        let mut h = harness(Lang::En);
        // в окне пониже до кнопок установки нужно прокрутить, настройки камеры видны сразу
        for (size, labels) in [
            (vec2(1278.0, 1410.0), ["More camera settings…", "Strong blur", "3×", "Remove camera"]),
            (vec2(1395.0, 1060.0), ["More camera settings…", "Strong blur", "3×", "540p"]),
        ] {
            h.set_size(size);
            h.run_steps(5);
            for label in labels {
                let r = h.get_by_label(label).rect();
                assert!(r.bottom() < size.y - MARGIN as f32, "{size} {label} {r:?}");
            }
        }
        assert!(h.get_by_label("540p").rect().top() > 600.0);
        assert!(h.state().stretch.contains(&0.0), "вытягивается только короткий столбец");
    }

    /// Кнопки не шире своих столбцов, иначе панель обрезается слева.
    #[test]
    fn cards_fit_the_panel() {
        for lang in [Lang::Ru, Lang::En] {
            let mut settings = Settings::default();
            for name in ["WWWWWWWWWWWWWW", "Стол", "Щщщщщщщщщщщщщ"] {
                looks::save(&mut settings.presets, name, looks::Look::default());
            }
            let mut h = harness_with(lang, settings);
            h.run_steps(5);
            let title = h.get_by_label("WiFiCam").rect();
            let left = 1320.0 - PANEL_WIDTH - 2.0 * MARGIN as f32;
            assert!((title.left() - left).abs() < 1.0, "{lang:?} {title:?} {left}");
            let card = h.get_by_label(lang.pick("Свои пресеты…", "My presets…")).rect();
            assert!(card.right() <= 1320.0 - MARGIN as f32 - 13.0, "{card:?}");
        }
    }

    /// Свой пресет: сохранить под именем, увидеть кнопкой, удалить со второго нажатия.
    #[test]
    fn own_presets() {
        let mut h = harness(Lang::En);
        h.step();
        h.state().session.lock().unwrap().streaming = true;
        h.get_by_label("My presets…").click();
        h.run_steps(3);
        assert!(h.get_by_label("Save the current settings").accesskit_node().is_disabled());
        h.get_by_label("Preset name").type_text("Desk");
        h.run_steps(2);
        h.get_by_label("Save the current settings").click();
        h.run_steps(2);
        assert_eq!(h.state().session.lock().unwrap().settings.presets[0].name, "Desk");
        for label in ["Delete", "Really delete?"] {
            assert_eq!(h.state().session.lock().unwrap().settings.presets.len(), 1);
            h.get_by_label(label).click();
            h.run_steps(2);
        }
        assert!(h.state().session.lock().unwrap().settings.presets.is_empty());
        h.get_by_label("Done").click();
        h.run_steps(2);
        assert!(h.query_by_label("Preset name").is_none());
    }

    /// Код вводится в окне; лишние символы не мешают, без шести цифр кнопка недоступна.
    #[test]
    fn pairing_code() {
        let mut h = harness(Lang::En);
        h.step();
        h.state().session.lock().unwrap().pairing = Some(Pairing::Code { wrong: true });
        h.run_steps(3);
        assert!(h.query_by_label("That code did not work, try again.").is_some());
        for (text, code, ready) in [("12a4", "124", false), ("567", "124567", true)] {
            h.get_by_label("PIN").type_text(text);
            h.run_steps(2);
            assert_eq!(h.state().code, code);
            assert_eq!(h.get_by_label("Pair").accesskit_node().is_disabled(), !ready);
        }
        h.state().session.lock().unwrap().pairing = None;
        h.run_steps(2);
        assert!(h.query_by_label("PIN").is_none() && h.state().code.is_empty());
    }

    /// Пароль версии 1.6–1.7: буквы допустимы, отмена прекращает попытки.
    #[test]
    fn phone_password() {
        let mut h = harness(Lang::En);
        h.step();
        h.state().session.lock().unwrap().pairing = Some(Pairing::Password { wrong: true });
        h.run_steps(3);
        assert!(
            h.query_by_label("That password did not work.").is_some() && h.query_by_label("PIN").is_none()
        );
        h.get_by_label("Password").type_text("abc 1");
        h.run_steps(2);
        assert_eq!(h.state().code, "abc 1");
        h.state().session.lock().unwrap().want_connected = true;
        h.get_by_label("Cancel").click();
        h.run_steps(3);
        assert!(h.query_by_label("Password").is_none() && h.state().code.is_empty());
        assert!(!h.state().session.lock().unwrap().want_connected);
    }

    /// Сохранённая тема действует с запуска и на все элементы.
    #[test]
    fn saved_theme() {
        for theme in Theme::ALL {
            let mut h = harness_with(Lang::En, Settings { theme, ..Settings::default() });
            h.run_steps(2);
            let (style, c) = (h.ctx.global_style(), theme.palette());
            let v = &style.visuals;
            assert_eq!(v.widgets.inactive.weak_bg_fill, c.control, "{theme:?}");
            assert_eq!((v.selection.bg_fill, v.selection.stroke.color), (c.checked, c.on_primary));
            assert_eq!((v.panel_fill, v.dark_mode), (c.window, c.dark));
        }
    }

    /// Тема меняется сразу, и на любой из них страница помещается в панель.
    #[test]
    fn themes() {
        for lang in [Lang::Ru, Lang::En] {
            let mut h = harness(lang);
            h.step();
            h.get_by_label(lang.pick("Настройки", "Settings")).click();
            h.run_steps(2);
            h.get_by_label(lang.pick("Темы", "Themes")).click();
            h.run_steps(2);
            let last = h.get_by_label(lang.pick("Обновления", "Updates")).rect();
            assert!(last.right() <= 1320.0 - MARGIN as f32, "{last:?}");
            for theme in Theme::ALL.into_iter().rev() {
                h.get_by_label(theme.name(lang)).click();
                h.run_steps(2);
                assert_eq!(h.state().session.lock().unwrap().settings.theme, theme);
                assert_eq!(h.ctx.global_style().visuals.panel_fill, theme.palette().window);
                assert_eq!(h.ctx.global_style().visuals.dark_mode, theme.palette().dark);
            }
        }
    }

    /// Вкладки «Шторка» и «Сигналограмма»: помещаются и меняют настройки.
    #[test]
    fn shutter_and_visualizer_settings() {
        for lang in [Lang::Ru, Lang::En] {
            let mut settings = Settings::default();
            settings.shutter.background_path = "/no/such/picture.png".into();
            settings.shutter.show_signalgram = true;
            let mut h = harness_with(lang, settings);
            h.step();
            h.get_by_label(lang.pick("Настройки", "Settings")).click();
            h.run_steps(2);
            let left = 1320.0 - PANEL_WIDTH - 2.0 * MARGIN as f32;
            let inside = |h: &Harness<App>, label: &str| {
                let r = h.get_all_by_label(label).last().unwrap().rect();
                assert!(r.left() >= left - 1.0 && r.right() <= 1320.0 - MARGIN as f32, "{label} {r:?}");
            };
            let tab = lang.pick("Сигналограмма", "Visualizer");
            inside(&h, tab);
            h.get_by_label(tab).click();
            h.run_steps(3);
            h.get_by_label(lang.pick("Показывать поверх видео", "Show over the video")).click();
            h.get_by_label(lang.pick("Пульс", "Pulse")).click();
            h.run_steps(3);
            inside(&h, lang.pick("Пульс", "Pulse"));
            // вкладка, а не кнопка шторки под видео
            let name = lang.pick("Шторка", "Shutter");
            let all: Vec<_> = h.get_all_by_label(name).collect();
            all.iter().find(|n| n.rect().left() >= left).unwrap().click();
            drop(all);
            h.run_steps(3);
            assert!(!h.state().session.lock().unwrap().pipeline.shutter());
            let text = lang.pick("Надпись на шторке", "Shutter text");
            h.get_by_label(text).focus();
            h.step();
            h.get_by_label(text).type_text("Hi");
            h.run_steps(2);
            h.get_by_label(lang.pick("Показать целиком", "Show it whole")).click();
            h.run_steps(3);
            inside(&h, lang.pick("Показать целиком", "Show it whole"));
            h.get_by_label(lang.pick("Убрать фон", "Remove the background")).click();
            h.run_steps(3);
            let s = &h.state().session.lock().unwrap().settings;
            assert!(s.signalgram.enabled && s.signalgram.preset == crate::voice::Preset::Pulse);
            assert_eq!((s.shutter.text.as_str(), s.shutter.background_path.as_str()), ("Hi", ""));
            assert_eq!(s.shutter.background_mode, crate::shutter::BackgroundMode::Fit);
            assert_eq!(s.shutter.signalgram_preset, crate::voice::Preset::Bars);
        }
    }

    #[test]
    fn codec_buttons() {
        let mut h = harness(Lang::En);
        h.step();
        h.get_by_label("More camera settings…").click();
        h.run_steps(2);
        let av1 = crate::decoder::supports(Codec::Av1);
        assert_eq!(h.get_by_label("AV1").accesskit_node().is_disabled(), !av1);
        h.get_by_label("AV1").click();
        h.step();
        let codec = h.state().session.lock().unwrap().settings.codec;
        assert_eq!(codec, if av1 { Codec::Av1 } else { Codec::H264 });
    }

    /// Адрес вводится в окне, опечатка не приводит к подключению.
    #[test]
    fn connects_by_address() {
        let mut h = harness(Lang::En);
        h.step();
        h.get_by_label("Phone not listed?").click();
        h.run_steps(2);
        for (text, connected) in [("phone", false), ("127.0.0.1:9", true)] {
            h.get_by_label("IP").focus();
            h.step();
            h.get_by_label("IP").type_text(text);
            h.step();
            h.get_by_label("OK").click();
            h.run_steps(2);
            assert_eq!(h.state().session.lock().unwrap().want_connected, connected, "{text}");
            h.state_mut().address = (!connected).then(Address::default);
            h.step();
        }
        let s = h.state().session.lock().unwrap();
        assert_eq!(s.target_phone().unwrap().addr, "127.0.0.1:9".parse().unwrap());
        assert_eq!(s.settings.manual_address.as_deref(), Some("127.0.0.1:9"));
    }

    /// Кнопка настройки без системного окна пароля открывает своё.
    #[test]
    #[ignore = "нужен Linux без агента polkit"]
    fn live_password_window() {
        let mut tools = Tools::new(Lang::Ru);
        let mut h = Harness::builder().with_size([640.0, 420.0]).build_ui(move |ui| {
            apply_theme(ui.ctx());
            tools.show(ui, Some(crate::vcam::Problem::NotSetUp));
        });
        h.step();
        h.get_by_label("Настроить камеру").click();
        for _ in 0..40 {
            h.step();
            std::thread::sleep(Duration::from_millis(25));
        }
        std::fs::write(std::env::var("WIFICAM_SHOT").unwrap(), h.render().unwrap().into_raw()).unwrap();
        h.get_by_label("Отмена").click();
        h.run_steps(3);
        assert!(h.query_by_label("Отмена").is_none());
    }

    /// Код с экрана читается сканером, и по ссылке из него скачивается APK.
    #[test]
    #[ignore = "нужен dist/WiFiCam-android.apk и локальная сеть"]
    fn live_phone_install() {
        let mut h = harness(Lang::Ru);
        h.step();
        h.get_by_label("Приложение на телефон").click();
        h.run_steps(5);
        let shot = h.render().unwrap();
        let (w, height) = (shot.width() as usize, shot.height() as usize);
        let raw = shot.into_raw();
        let mut image =
            rqrr::PreparedImage::prepare_from_greyscale(w, height, |x, y| raw[(y * w + x) * 4 + 1]);
        let (_, url) = image.detect_grids()[0].decode().unwrap();
        std::fs::write(std::env::var("WIFICAM_SHOT").unwrap(), raw).unwrap();
        let out = std::process::Command::new("curl").args(["-sf", "--noproxy", "*", &url]).output().unwrap();
        assert_eq!(out.stdout, crate::setup::phone::load_apk().unwrap().into_owned(), "{url}");
    }

    /// Ручная проверка с настоящим или имитируемым телефоном (test/sim_phone.py):
    /// `WIFICAM_PHONE=127.0.0.1 WIFICAM_SHOT=out.rgba cargo test -p wificam -- --ignored live`
    /// `ffmpeg -f rawvideo -pix_fmt rgba -s 1320x880 -i out.rgba out.png`
    #[test]
    #[ignore = "нужен телефон или test/sim_phone.py"]
    fn live_screenshot() {
        // WIFICAM_WINDOW=1395x1060
        let window = std::env::var("WIFICAM_WINDOW").unwrap_or("1320x880".into());
        let (w, h) = window.split_once('x').unwrap();
        let window = [w.parse::<f32>().unwrap(), h.parse().unwrap()];
        let addr = crate::discovery::parse_address(&std::env::var("WIFICAM_PHONE").unwrap()).unwrap();
        let mut h = Harness::builder().with_size(window).build_eframe(move |cc| {
            let app = App::start(&cc.egui_ctx, Engine::start(Some(Phone::manual(addr))));
            let mut s = app.session.lock().unwrap();
            s.persist = false;
            let var = |name: &str| std::env::var(name).unwrap_or_default();
            s.set_codec(var("WIFICAM_CODEC").into());
            s.set_resolution(var("WIFICAM_SIZE").into());
            s.set_fps(var("WIFICAM_FPS").parse().unwrap_or(30));
            drop(s);
            app
        });
        let seconds = std::env::var("WIFICAM_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(4);
        let run = |h: &mut Harness<App>, time| {
            let end = Instant::now() + time;
            while Instant::now() < end {
                h.step();
                std::thread::sleep(Duration::from_millis(15));
            }
        };
        run(&mut h, Duration::from_secs(seconds));
        // WIFICAM_SECOND=127.0.0.2 — второй телефон
        if let Some(addr) =
            std::env::var("WIFICAM_SECOND").ok().and_then(|a| crate::discovery::parse_address(&a))
        {
            let phone = Phone { name: "Second".into(), ..Phone::manual(addr) };
            let mut s = h.state().session.lock().unwrap();
            s.add_second(&phone);
            s.with_other(|s| s.connect(&phone));
            drop(s);
            run(&mut h, Duration::from_secs(3));
        }
        // WIFICAM_CODE_FILE=code.txt — ждать в этом файле код сопряжения с экрана телефона
        if let Ok(file) = std::env::var("WIFICAM_CODE_FILE") {
            let end = Instant::now() + Duration::from_secs(110);
            while Instant::now() < end && !h.state().session.lock().unwrap().streaming {
                let asked = matches!(h.state().session.lock().unwrap().pairing, Some(Pairing::Code { .. }));
                if let (true, Ok(code)) = (asked, std::fs::read_to_string(&file)) {
                    std::fs::remove_file(&file).unwrap();
                    h.state().session.lock().unwrap().enter_code(code.trim());
                }
                run(&mut h, Duration::from_millis(200));
            }
            run(&mut h, Duration::from_secs(3));
        }
        // WIFICAM_CLICK="Настройки,Оверлеи" — нажать кнопки перед снимком
        for label in std::env::var("WIFICAM_CLICK").unwrap_or_default().split(',').filter(|l| !l.is_empty()) {
            // у кнопки записи в надписи идёт время
            match label {
                "Стоп" => h.get_by_label_contains(label),
                // «Шторка» — и вкладка настроек, и кнопка под видео
                _ => h.get_all_by_label(label).next().unwrap(),
            }
            .click();
            run(&mut h, Duration::from_millis(500));
        }
        if let Ok(shot) = std::env::var("WIFICAM_SHOT") {
            std::fs::write(shot, h.render().unwrap().into_raw()).unwrap();
        }
        let s = h.state().session.lock().unwrap();
        assert!(s.streaming && !s.has_pending());
        println!("{} {:?} {} fps", s.active_codec.label(), s.pipeline.frames().size(), s.stats.fps);
        println!("{} | sound {:?} | {:?}", statistics(&s), s.pipeline.audio.level(), s.audio);
        assert!(s.stats.fps > 0.0 && s.last_error.is_none(), "{:?}", s.last_error);
    }
}
