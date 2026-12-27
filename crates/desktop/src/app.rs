//! Окно приложения.

use crate::client::Pairing;
use crate::discovery::Phone;
use crate::engine::{Action, Engine, Snapshot};
use crate::recorder;
use crate::session::{CodecSupport, Link, Session};
use crate::settings::{Resolution, FPS};
use crate::settings_ui::{saver_notice, sound_card, Page};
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
use wificam_core::proto::{CameraSide, Codec, WhiteBalance, BITRATE_RANGE};

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

const WINDOW: Color32 = rgb(0x0E1117);
const PREVIEW: Color32 = rgb(0x04060A);
const CARD: Color32 = rgb(0x161B24);
const CARD_BORDER: Color32 = rgb(0x242C3A);
const TEXT: Color32 = rgb(0xE8ECF2);
const SECONDARY: Color32 = rgb(0xB9C3D3);
const MUTED: Color32 = rgb(0x8B95A7);
const LIST: Color32 = rgb(0x0E131B);
const LIST_BORDER: Color32 = rgb(0x2A3242);
const LIST_HOVER: Color32 = rgb(0x1C2330);
const LIST_SELECTED: Color32 = rgb(0x26406B);
const CONTROL: Color32 = rgb(0x1E2430);
const CONTROL_BORDER: Color32 = rgb(0x2E3646);
const CONTROL_HOVER: Color32 = rgb(0x262E3D);
const CHECKED: Color32 = rgb(0x2B4F8F);
const CHECKED_BORDER: Color32 = rgb(0x4C8DFF);
const PRIMARY: Color32 = rgb(0x3B7BFF);
const PRIMARY_HOVER: Color32 = rgb(0x528BFF);
const PRIMARY_PRESSED: Color32 = rgb(0x2F66DB);
const WARNING: Color32 = rgb(0x2A2113);
const WARNING_BORDER: Color32 = rgb(0x6B5220);
const WARNING_TEXT: Color32 = rgb(0xF2D08A);
pub const ERROR_TEXT: Color32 = rgb(0xFF8A8A);
const GRAY: Color32 = rgb(0x8A94A6);
const YELLOW: Color32 = rgb(0xF0B43C);
const GREEN: Color32 = rgb(0x3FD18A);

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
    tools: Tools,
    /// Поле ввода адреса открыто.
    address: Option<Address>,
    /// Открытая страница настроек.
    settings: Option<Page>,
    /// Введённая часть кода с телефона.
    code: String,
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
    Rotation,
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
pub struct Address {
    text: String,
    wrong: bool,
}

#[derive(Default)]
struct Preview {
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
        apply_theme(ctx);
        let lang = session.lock().unwrap().lang;
        Self {
            tools: Tools::new(lang),
            session,
            engine,
            preview: Preview::default(),
            address: None,
            settings: None,
            code: String::new(),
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
        let window = ui.available_size();
        // страница настроек рассчитана на широкую панель
        let tall = is_tall(window) && self.settings.is_none();
        let panel = if tall { SIDE_WIDTH } else { PANEL_WIDTH };
        Panel::right(if tall { "side" } else { "controls" })
            .exact_size(panel + 2.0 * MARGIN as f32)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(WINDOW).inner_margin(Margin { left: 0, ..Margin::same(MARGIN) }))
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
        CentralPanel::default().frame(Frame::new().fill(WINDOW).inner_margin(MARGIN)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = CARD_GAP;
            let below = BAR_HEIGHT + CARD_GAP + if tall { self.below + CARD_GAP } else { 0.0 };
            let size = vec2(ui.available_width(), (ui.available_height() - below).max(200.0));
            ui.allocate_ui(size, |ui| self.preview.show(ui, &mut s));
            self.bar(ui, &mut s, engine.as_deref());
            if !tall {
                return;
            }
            let cards = [&[Card::Video][..], &[Card::Focus, Card::Rotation]];
            let below = ui.scope(|ui| self.columns(ui, &mut s, cards)).response.rect.height();
            if (below - self.below).abs() > 0.5 {
                self.below = below;
                ui.ctx().request_repaint();
            }
        });
        self.pairing_window(ui.ctx(), &mut s);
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
    ctx.set_theme(Theme::Dark);
    ctx.global_style_mut(|style| {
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
        v.panel_fill = WINDOW;
        v.selection.bg_fill = CHECKED;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.disabled_alpha = 0.45;
        v.slider_trailing_fill = true;
        for (w, fill) in [
            (&mut v.widgets.inactive, CONTROL),
            (&mut v.widgets.hovered, CONTROL_HOVER),
            (&mut v.widgets.active, CONTROL_HOVER),
        ] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, CONTROL_BORDER);
            w.fg_stroke = Stroke::new(1.0, TEXT);
            w.corner_radius = CornerRadius::same(8);
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.fg_stroke.color = TEXT;
    });
}

// ---------------------------------------------------------------- элементы

pub fn card(ui: &mut Ui, title: &str, content: impl FnOnce(&mut Ui)) {
    Frame::new().fill(CARD).stroke(Stroke::new(1.0, CARD_BORDER)).corner_radius(10).inner_margin(13).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            // Ui::columns растягивает строки по ширине
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(title).size(11.0).strong().color(MUTED));
                content(ui);
            });
        },
    );
}

pub fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(SECONDARY));
}

pub fn hint(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(MUTED));
}

/// Ряд кнопок-переключателей одинаковой ширины; возвращает нажатую.
/// Кнопка: (подпись, включена, доступна, подсказка).
pub fn toggles<const N: usize>(ui: &mut Ui, buttons: [(&str, bool, bool, &str); N]) -> Option<usize> {
    let gap = if N > 2 { 6.0 } else { 8.0 };
    let width = (ui.available_width() - gap * (N as f32 - 1.0)) / N as f32;
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        // иначе пять кнопок в ряду не поместятся в карточку
        ui.spacing_mut().button_padding.x = 3.0;
        for (i, (text, on, enabled, tip)) in buttons.into_iter().enumerate() {
            let border = if on { CHECKED_BORDER } else { CONTROL_BORDER };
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
        .fill(WARNING)
        .stroke(Stroke::new(1.0, WARNING_BORDER))
        .corner_radius(10)
        .inner_margin(13)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui, WARNING_TEXT);
        });
}

pub fn primary(ui: &mut Ui, text: &str, enabled: bool, height: f32) -> bool {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (w, fill) in
            [(&mut w.inactive, PRIMARY), (&mut w.hovered, PRIMARY_HOVER), (&mut w.active, PRIMARY_PRESSED)]
        {
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke.color = Color32::WHITE;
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
            let color = if enabled { TEXT } else { MUTED };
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
            Card::Rotation => l.pick("ПОВОРОТ И ОРИЕНТАЦИЯ", "ROTATION"),
            Card::Zoom => l.pick("ЗУМ И ОБЪЕКТИВ", "ZOOM AND LENS"),
            Card::Focus => l.pick("ФОКУС И ЭКСПОЗИЦИЯ", "FOCUS AND EXPOSURE"),
            Card::Video => l.pick("ВИДЕО", "VIDEO"),
            Card::Sound => l.pick("ЗВУК С ТЕЛЕФОНА", "PHONE SOUND"),
        };
        card(ui, title, |ui| {
            match which {
                Card::Phone => phone_card(ui, s, &mut self.address),
                Card::Camera => camera_card(ui, s),
                Card::Rotation => rotation_card(ui, s),
                Card::Zoom => zoom_card(ui, s),
                Card::Focus => focus_card(ui, s),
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
        ui.label(RichText::new("WiFiCam").heading().strong().color(TEXT));
        ui.label(
            RichText::new(l.pick("Телефон как веб-камера для Discord", "Your phone as a webcam for Discord"))
                .color(MUTED),
        );
        ui.add_space(6.0);
        if let Some(text) = saver_notice(s) {
            warning(ui, |ui, color| {
                ui.label(RichText::new(text).size(12.0).color(color));
            });
        }
        let updates = self.engine.as_ref().map(|e| e.updates.state());
        if let Some(update::State::Available { version, url }) = updates {
            warning(ui, |ui, _| {
                ui.hyperlink_to(format!("{} {version}", l.pick("Вышла версия", "New version:")), url);
            });
        }
        if tall {
            ui.spacing_mut().item_spacing.y = CARD_GAP;
            for c in [Card::Phone, Card::Camera, Card::Zoom, Card::Sound] {
                self.card(ui, s, c, 0.0);
            }
        } else {
            let left = [Card::Phone, Card::Camera, Card::Rotation, Card::Zoom];
            self.columns(ui, s, [&left, &[Card::Video, Card::Focus, Card::Sound]]);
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
                    ui.label(RichText::new(text).size(12.0).color(ERROR_TEXT));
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
                        "Чёрный кадр вместо картинки, соединение не прерывается",
                        "A black picture instead of the video, the connection stays",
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
            ui.add(Label::new(RichText::new(text).size(12.0).color(MUTED)).truncate());
        });
    }
}

/// Чем закончилась недавняя запись.
fn recording_note(s: &Session) -> Option<String> {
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
    Frame::new().fill(LIST).stroke(Stroke::new(1.0, LIST_BORDER)).corner_radius(8).inner_margin(4).show(
        ui,
        |ui| {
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
        },
    );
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
    if !s.want_connected {
        address_row(ui, s, address);
        usb_row(ui, s);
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
                .color(ERROR_TEXT),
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
        (true, _) => LIST_SELECTED,
        (_, true) => LIST_HOVER,
        _ => Color32::TRANSPARENT,
    };
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, 6, fill);
    let pos = rect.left_top() + vec2(8.0, 6.0);
    painter.text(pos, Align2::LEFT_TOP, &p.name, FontId::proportional(13.0), TEXT);
    let ip = p.addr.ip().to_string();
    painter.text(pos + vec2(0.0, 17.0), Align2::LEFT_TOP, ip, FontId::proportional(11.0), MUTED);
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

fn rotation_card(ui: &mut Ui, s: &mut Session) {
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
    let can = s.can_expose();
    let (range, step, text) = if can {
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
    bitrate_row(ui, s);
    codec_row(ui, s);
}

fn bitrate_row(ui: &mut Ui, s: &mut Session) {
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

fn codec_row(ui: &mut Ui, s: &mut Session) {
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
    let (w, h) = s.pipeline.frames.size().filter(|_| s.link == Link::Connected)?;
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
        return d(l.pick("Отключено", "Disconnected"), GRAY, detail);
    }
    let name = match &s.target {
        Some((_, name)) if !name.trim().is_empty() => name.as_str(),
        _ => l.pick("телефон", "phone"),
    };
    match s.link {
        Link::Connecting => d(
            l.pick("Подключение…", "Connecting…"),
            YELLOW,
            l.pick(format!("Подключение к «{name}»…"), format!("Connecting to “{name}”…")),
        ),
        Link::Connected if s.streaming => {
            let camera = match s.active_camera {
                CameraSide::Back => l.pick("Камера: основная", "Camera: back"),
                CameraSide::Front => l.pick("Камера: фронтальная", "Camera: front"),
            };
            let detail = match stream_info(s) {
                Some(info) => format!("{camera} · {info}"),
                None => camera.into(),
            };
            d(l.pick("Трансляция", "Streaming"), GREEN, detail)
        }
        Link::Connected if s.paused() => d(
            l.pick("Пауза", "Paused"),
            YELLOW,
            l.pick(
                "Камера выключена, чтобы сберечь телефон. Она включится сама.",
                "The camera is off to protect the phone. It turns back on by itself.",
            )
            .into(),
        ),
        Link::Connected => d(
            l.pick("Подключено", "Connected"),
            YELLOW,
            match &s.last_error {
                None => l.pick("Ожидание видеопотока…", "Waiting for video…").into(),
                Some(e) => format!("{}: {e}", l.pick("Ошибка камеры на телефоне", "Phone camera error")),
            },
        ),
        Link::Idle if s.target_phone().is_some() => {
            let again = l.pick("Повторное подключение…", "Trying again…");
            d(
                l.pick("Переподключение…", "Reconnecting…"),
                YELLOW,
                s.last_error.as_ref().map_or(again.into(), |e| format!("{e}. {again}")),
            )
        }
        Link::Idle => d(
            l.pick("Ожидание телефона", "Waiting for the phone"),
            YELLOW,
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
        ui.painter().rect_filled(area, 12, PREVIEW);

        let image = s.pipeline.frames.size().map(|size| fit(area.shrink(1.0), size));
        match image {
            Some(rect) => self.paint_frame(ui, s, rect),
            None => {
                self.texture = None;
                ui.painter().text(
                    area.center(),
                    Align2::CENTER_CENTER,
                    l.pick("Нет сигнала", "No signal"),
                    FontId::proportional(20.0),
                    rgb(0x4E5A6E),
                );
            }
        }
        ui.painter().rect_stroke(area, 12, Stroke::new(1.0, CARD_BORDER), StrokeKind::Inside);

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

    fn paint_frame(&mut self, ui: &Ui, s: &Session, rect: Rect) {
        let ppp = ui.ctx().pixels_per_point();
        let frames = &s.pipeline.frames;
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
    let galley = ui.painter().layout_no_wrap(text.into(), FontId::proportional(12.0), TEXT);
    let indent = if dot.is_some() { 16.0 } else { 0.0 };
    let rect = anchor.anchor_size(pos, galley.size() + vec2(22.0 + indent, 12.0));
    ui.painter().rect_filled(rect, 13, Color32::from_black_alpha(184));
    if let Some(color) = dot {
        ui.painter().circle_filled(rect.left_center() + vec2(15.5, 0.0), 4.5, color);
    }
    ui.painter().galley(rect.min + vec2(11.0 + indent, 6.0), galley, TEXT);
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
        Harness::builder().with_size([1320.0, 880.0]).build_eframe(move |cc| {
            let (tx, rx) = mpsc::channel();
            let sink = EventSink { tx, wake: Arc::new(|| {}) };
            let mut session = Session::new(Settings::default(), lang, None, sink, rx);
            session.persist = false;
            App::new(&cc.egui_ctx, Arc::new(Mutex::new(session)), None)
        })
    }

    /// Кнопки управляют сессией, недоступное без телефона — отключено.
    #[test]
    fn buttons_change_session() {
        let mut h = harness(Lang::En);
        h.step();
        for label in ["Portrait mode", "720p", "60", "Mirror"] {
            h.get_by_label(label).click();
            h.step();
        }
        // «Connect» не проверяется: в сети может оказаться настоящий телефон
        for label in ["Torch", "2×", "Reset focus"] {
            assert!(h.get_by_label(label).accesskit_node().is_disabled(), "{label}");
        }
        let s = h.state().session.lock().unwrap();
        assert!(!s.has_pending(), "ползунки никто не трогал");
        assert_eq!(s.pipeline.user_rotation(), 90);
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
            for label in ["540p", "4K", "60", "VP9", "3×"] {
                let r = h.get_by_label(label).rect();
                assert!(r.right() <= 1320.0 - MARGIN as f32 - 13.0, "{label} {r:?}");
            }
            let r = h.get_by_label("0°").rect();
            assert!(r.left() >= 1320.0 - PANEL_WIDTH - 2.0 * MARGIN as f32, "{r:?}");
        }
    }

    /// В высоком окне видео почти во всю ширину, карточки под ним и сбоку помещаются целиком.
    #[test]
    fn tall_window() {
        let mut h = harness(Lang::En);
        h.set_size(vec2(1395.0, 1060.0));
        h.run_steps(5);
        for label in ["VP9", "Portrait mode", "Remove camera"] {
            let r = h.get_by_label(label).rect();
            assert!(r.bottom() < 1060.0 - MARGIN as f32, "{label} {r:?}");
        }
        assert!(h.get_by_label("540p").rect().top() > 600.0);
        assert_eq!(h.state().stretch.iter().filter(|s| **s > 0.0).count(), 1);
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

    #[test]
    fn codec_buttons() {
        let mut h = harness(Lang::En);
        h.step();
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
            if label == "Стоп" { h.get_by_label_contains(label) } else { h.get_by_label(label) }.click();
            run(&mut h, Duration::from_millis(500));
        }
        if let Ok(shot) = std::env::var("WIFICAM_SHOT") {
            std::fs::write(shot, h.render().unwrap().into_raw()).unwrap();
        }
        let s = h.state().session.lock().unwrap();
        assert!(s.streaming && !s.has_pending());
        println!("{} {:?} {} fps", s.active_codec.label(), s.pipeline.frames.size(), s.stats.fps);
        println!("{} | sound {:?} | {:?}", statistics(&s), s.pipeline.audio.level(), s.audio);
        assert!(s.stats.fps > 0.0 && s.last_error.is_none(), "{:?}", s.last_error);
    }
}
