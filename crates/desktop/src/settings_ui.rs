//! Страница настроек. Занимает место панели управления, поэтому превью остаётся на виду,
//! и оверлеи видны на нём сразу.

use crate::app::{
    bitrate_row, camera_label, caption, card, codec_row, hint, manual_rows, picture_card, primary,
    rotation_card, slider, stabilization_row, toggles, warning, Preview,
};
use crate::audio::SILENCE_DB;
use crate::engine::Engine;
use crate::hotkey;
use crate::microphone;
use crate::overlay::{open_image, ClockMode, FrameMode, OverlaySettings};
use crate::pipeline::FrameStore;
use crate::session::{Link, Session};
use crate::settings::{Language, SaverAction, Settings, Theme, LOW_BATTERY, OVERHEAT};
use crate::shutter::{BackgroundMode, Screen, ShutterSettings};
use crate::theme::colors;
use crate::update::{self, PROJECT};
use crate::voice::{Preset, SignalgramSettings};
use eframe::egui::*;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wificam_core::lang::Lang;
use wificam_core::proto::{AudioSource, CameraSide, Thermal};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    General,
    Camera,
    Overlays,
    Shutter,
    Signalgram,
    Battery,
    Sound,
    Themes,
    Updates,
}

/// Для какой настройки выбирается картинка.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Frame,
    Watermark,
    Shutter,
}

pub struct Page {
    tab: Tab,
    /// Открыто системное окно выбора файла.
    picking: Option<(Target, Receiver<Option<PathBuf>>)>,
    error: Option<String>,
    /// Микрофоны компьютера; список составляется в своём потоке.
    microphones: Arc<Mutex<Vec<String>>>,
    demo: Demo,
}

/// Экран шторки в самих настройках.
#[derive(Default)]
struct Demo {
    screen: Screen,
    frames: FrameStore,
    nv12: Vec<u8>,
    preview: Preview,
}

impl Demo {
    fn show(&mut self, ui: &mut Ui, settings: &ShutterSettings, elapsed: Duration) {
        const SIZE: (usize, usize) = (960, 540);
        self.screen.set(settings);
        self.screen.render(&mut self.nv12, SIZE.0, SIZE.1, elapsed);
        self.frames.publish(&mut self.nv12, SIZE.0, SIZE.1);
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::hover());
        self.preview.paint_frame(ui, &self.frames, rect);
        let next = if settings.show_signalgram { 33 } else { 500 };
        ui.ctx().request_repaint_after(Duration::from_millis(next));
    }
}

impl Page {
    pub fn new() -> Self {
        Self {
            tab: Tab::General,
            picking: None,
            error: None,
            microphones: Arc::default(),
            demo: Demo::default(),
        }
    }

    pub fn camera() -> Self {
        Self { tab: Tab::Camera, ..Self::new() }
    }

    /// `false` — пользователь закрыл настройки.
    pub fn show(&mut self, ui: &mut Ui, s: &mut Session, engine: Option<&Engine>) -> bool {
        let l = s.lang;
        let mut open = true;
        ui.horizontal(|ui| {
            ui.label(RichText::new(l.pick("Настройки", "Settings")).heading().strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let done = Button::new(l.pick("Готово", "Done")).min_size(vec2(90.0, 30.0));
                open = !ui.add(done).clicked();
            });
        });
        self.tabs(
            ui,
            [Tab::General, Tab::Camera, Tab::Overlays, Tab::Shutter, Tab::Sound],
            l.pick(
                ["Общие", "Камера", "Оверлеи", "Шторка", "Звук"],
                ["General", "Camera", "Overlays", "Shutter", "Sound"],
            ),
        );
        self.tabs(
            ui,
            [Tab::Signalgram, Tab::Battery, Tab::Themes, Tab::Updates],
            l.pick(
                ["Сигналограмма", "Батарея", "Темы", "Обновления"],
                ["Visualizer", "Battery", "Themes", "Updates"],
            ),
        );
        ui.spacing_mut().item_spacing.y = 8.0;
        if self.tab == Tab::Camera {
            // меняет сессию сама, копия настроек затёрла бы изменения
            camera(ui, s);
            return open;
        }
        let mut new = s.settings.clone();
        self.picked(l, &mut new);
        match self.tab {
            Tab::Camera => {}
            Tab::General => self.general(ui, l, &mut new, engine),
            Tab::Overlays => self.overlays(ui, l, &mut new.overlay),
            Tab::Shutter => self.shutter(ui, s, &mut new.shutter),
            Tab::Signalgram => self.signalgram(ui, s, &mut new.signalgram),
            Tab::Battery => battery(ui, s, &mut new),
            Tab::Sound => sound(ui, s, &mut new),
            Tab::Themes => themes(ui, l, &mut new.theme),
            Tab::Updates => updates(ui, l, &mut new, engine),
        }
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).size(12.0).color(colors().error));
        }
        s.update_settings(|old| *old = new);
        open
    }

    fn tabs<const N: usize>(&mut self, ui: &mut Ui, tabs: [Tab; N], names: [&str; N]) {
        let buttons = std::array::from_fn::<_, N, _>(|i| (names[i], self.tab == tabs[i], true, ""));
        if let Some(i) = toggles(ui, buttons) {
            self.tab = tabs[i];
            self.error = None;
            if matches!(self.tab, Tab::Shutter | Tab::Signalgram) {
                self.find_microphones(ui.ctx().clone());
            }
        }
    }

    fn general(&mut self, ui: &mut Ui, l: Lang, s: &mut Settings, engine: Option<&Engine>) {
        card(ui, l.pick("ЗАПУСК", "STARTUP"), |ui| {
            ui.checkbox(
                &mut s.minimize_to_tray,
                l.pick("Закрытое окно остаётся в трее", "Keep running in the tray when the window is closed"),
            );
            let mut autostart = s.autostart;
            let text = l.pick("Запускать при входе в систему", "Start when I log in");
            if ui.checkbox(&mut autostart, text).changed() {
                self.error = None;
                match crate::setup::autostart::set(autostart) {
                    Ok(()) => s.autostart = autostart,
                    Err(e) => {
                        let text = l.pick("Не удалось изменить автозапуск", "Could not change autostart");
                        self.error = Some(format!("{text}: {e}"));
                    }
                }
            }
        });
        card(ui, l.pick("ВИДЕО", "VIDEO"), |ui| {
            ui.checkbox(
                &mut s.adaptive_bitrate,
                l.pick(
                    "Снижать битрейт, если Wi-Fi не успевает",
                    "Lower the bitrate when Wi-Fi cannot keep up",
                ),
            );
            caption(ui, l.pick("Камера при запуске", "Camera at startup"));
            let sides = [CameraSide::Front, CameraSide::Back];
            let buttons = sides.map(|c| (camera_label(l, c), s.default_camera == c, true, ""));
            if let Some(i) = toggles(ui, buttons) {
                s.default_camera = sides[i];
            }
            caption(
                ui,
                l.pick(
                    "Зеркало по умолчанию (при переключении камеры)",
                    "Mirror by default (when switching cameras)",
                ),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.mirror_front, camera_label(l, CameraSide::Front));
                ui.checkbox(&mut s.mirror_back, camera_label(l, CameraSide::Back));
            });
        });
        card(ui, l.pick("ГЛОБАЛЬНЫЕ КЛАВИШИ", "GLOBAL SHORTCUTS"), |ui| {
            shortcut(ui, l, s, engine)
        });
        card(ui, l.pick("ЯЗЫК", "LANGUAGE"), |ui| {
            let all = [Language::System, Language::Ru, Language::En];
            let names = [l.pick("Как в системе", "System"), "Русский", "English"];
            let buttons = std::array::from_fn::<_, 3, _>(|i| (names[i], s.language == all[i], true, ""));
            if let Some(i) = toggles(ui, buttons) {
                s.language = all[i];
            }
        });
    }

    fn overlays(&mut self, ui: &mut Ui, l: Lang, o: &mut OverlaySettings) {
        hint(
            ui,
            l.pick(
                "Рисуются поверх видео на компьютере: их видят и превью, и программы.",
                "Drawn over the video on this computer: both the preview and other programs show them.",
            ),
        );
        card(ui, l.pick("ВРЕМЯ И ДАТА", "TIME AND DATE"), |ui| {
            let all = [ClockMode::Off, ClockMode::Time, ClockMode::Date, ClockMode::DateTime];
            let names = l.pick(["Нет", "Время", "Дата", "Время и дата"], ["Off", "Time", "Date", "Both"]);
            let buttons = std::array::from_fn::<_, 4, _>(|i| (names[i], o.clock_mode == all[i], true, ""));
            if let Some(i) = toggles(ui, buttons) {
                o.clock_mode = all[i];
            }
            if o.clock_mode != ClockMode::Off {
                position(ui, l, &mut o.clock_x, &mut o.clock_y);
            }
        });
        card(ui, l.pick("ИМЯ", "NAME"), |ui| {
            text_row(ui, l.pick("Имя", "First name"), &mut o.show_name, &mut o.name_text);
            text_row(ui, l.pick("Фамилия", "Last name"), &mut o.show_surname, &mut o.surname_text);
            text_row(ui, l.pick("Должность", "Job title"), &mut o.show_title, &mut o.title_text);
            if o.show_name || o.show_surname || o.show_title {
                position(ui, l, &mut o.name_x, &mut o.name_y);
            }
        });
        card(ui, l.pick("РАМКА", "FRAME"), |ui| {
            let all =
                [FrameMode::None, FrameMode::Thin, FrameMode::Double, FrameMode::Corners, FrameMode::Custom];
            let names = l.pick(
                ["Нет", "Тонкая", "Двойная", "Уголки", "Своя"],
                ["None", "Thin", "Double", "Corners", "Custom"],
            );
            let buttons = std::array::from_fn::<_, 5, _>(|i| (names[i], o.frame_mode == all[i], true, ""));
            if let Some(i) = toggles(ui, buttons) {
                o.frame_mode = all[i];
            }
            if o.frame_mode == FrameMode::Custom {
                self.picture_row(ui, l, Target::Frame, &o.custom_frame_path);
                hint(
                    ui,
                    l.pick(
                        "PNG с прозрачной серединой, растягивается на весь кадр.",
                        "A PNG with a transparent middle, stretched over the whole picture.",
                    ),
                );
            }
        });
        card(ui, l.pick("ВОДЯНОЙ ЗНАК", "WATERMARK"), |ui| {
            text_row(ui, l.pick("Надпись", "Text"), &mut o.show_watermark_text, &mut o.watermark_text_value);
            if o.show_watermark_text {
                position(ui, l, &mut o.watermark_text_x, &mut o.watermark_text_y);
            }
            ui.checkbox(&mut o.show_watermark_image, l.pick("Картинка", "Picture"));
            if o.show_watermark_image {
                self.picture_row(ui, l, Target::Watermark, &o.watermark_image_path);
                position(ui, l, &mut o.watermark_image_x, &mut o.watermark_image_y);
                percent(ui, l.pick("Ширина", "Width"), &mut o.watermark_image_width, 3.0);
            }
        });
        card(ui, l.pick("ЦВЕТ", "COLOUR"), |ui| {
            ui.checkbox(&mut o.black_and_white, l.pick("Чёрно-белое видео", "Black and white video"));
        });
    }

    fn shutter(&mut self, ui: &mut Ui, s: &Session, o: &mut ShutterSettings) {
        let l = s.lang;
        hint(
            ui,
            l.pick(
                "Это видят вместо камеры, пока шторка закрыта. Если ничего не выбрано — чёрный кадр.",
                "What others see instead of the camera while the shutter is closed. Black if nothing is set.",
            ),
        );
        let closed = s.pipeline.closed_at().map(|t| t.elapsed()).unwrap_or_default();
        self.demo.screen.sample = false;
        self.demo.show(ui, o, closed);
        card(ui, l.pick("НАДПИСЬ", "TEXT"), |ui| {
            let field = TextEdit::multiline(&mut o.text).char_limit(500).desired_rows(2);
            let r = ui.add(field.desired_width(f32::INFINITY));
            let name = l.pick("Надпись на шторке", "Shutter text");
            r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, name));
            ui.checkbox(
                &mut o.show_timer,
                l.pick("Таймер: сколько шторка уже закрыта", "Timer: how long the shutter has been closed"),
            );
        });
        card(ui, l.pick("ФОН", "BACKGROUND"), |ui| {
            self.picture_row(ui, l, Target::Shutter, &o.background_path);
            if !o.background_path.is_empty() {
                let all = [BackgroundMode::Fill, BackgroundMode::Fit];
                let names =
                    l.pick(["Заполнить кадр", "Показать целиком"], ["Fill the picture", "Show it whole"]);
                let buttons =
                    std::array::from_fn::<_, 2, _>(|i| (names[i], o.background_mode == all[i], true, ""));
                if let Some(i) = toggles(ui, buttons) {
                    o.background_mode = all[i];
                }
                if ui.button(l.pick("Убрать фон", "Remove the background")).clicked() {
                    o.background_path.clear();
                }
            }
        });
        let mut g = o.signalgram();
        card(ui, l.pick("СИГНАЛОГРАММА ГОЛОСА", "VOICE VISUALIZER"), |ui| {
            let text = l.pick("Показывать на экране шторки", "Show on the shutter screen");
            ui.checkbox(&mut g.enabled, text);
            if g.enabled {
                self.signalgram_rows(ui, l, &mut g);
            }
        });
        o.set_signalgram(g);
    }

    fn signalgram(&mut self, ui: &mut Ui, s: &Session, g: &mut SignalgramSettings) {
        let l = s.lang;
        hint(
            ui,
            l.pick(
                "Движется в такт голосу с микрофона компьютера. Сам звук никуда не отправляется.",
                "Moves with the voice from this computer's microphone. The sound itself is not sent anywhere.",
            ),
        );
        // при работающей камере всё видно на самом видео
        if !g.enabled || s.pipeline.shutter() || s.pipeline.frames().size().is_none() {
            let mut demo = ShutterSettings::default();
            demo.set_signalgram(SignalgramSettings { enabled: true, ..g.clone() });
            // выключенная сигналограмма не должна включать микрофон
            self.demo.screen.sample = !g.enabled;
            self.demo.show(ui, &demo, Duration::ZERO);
        }
        card(ui, l.pick("ПОВЕРХ ВИДЕО", "OVER THE VIDEO"), |ui| {
            ui.checkbox(&mut g.enabled, l.pick("Показывать поверх видео", "Show over the video"));
            self.signalgram_rows(ui, l, g);
        });
        hint(
            ui,
            l.pick(
                "Когда шторка закрыта, она не видна: у экрана шторки своя сигналограмма.",
                "Hidden while the shutter is closed: the shutter screen has its own visualizer.",
            ),
        );
    }

    fn signalgram_rows(&mut self, ui: &mut Ui, l: Lang, g: &mut SignalgramSettings) {
        let all = [Preset::Bars, Preset::Wave, Preset::Pulse];
        let names = l.pick(["Спектр", "Волна", "Пульс"], ["Bars", "Wave", "Pulse"]);
        let buttons = std::array::from_fn::<_, 3, _>(|i| (names[i], g.preset == all[i], true, ""));
        if let Some(i) = toggles(ui, buttons) {
            g.preset = all[i];
        }
        self.microphone_row(ui, l, &mut g.mic_device_name);
        let names = match g.preset {
            Preset::Bars => l.pick(["Верх", "Низ"], ["Top", "Bottom"]),
            Preset::Wave => l.pick(["Волна", "Свечение"], ["Wave", "Glow"]),
            Preset::Pulse => l.pick(["Первый", "Второй"], ["First", "Second"]),
        };
        let mut colors = g.colors.get(g.preset);
        let old = colors;
        ui.horizontal(|ui| {
            ui.scope(|ui| {
                ui.set_width(120.0);
                caption(ui, l.pick("Цвета", "Colours"));
            });
            for (name, color) in names.into_iter().zip(&mut colors) {
                ui.color_edit_button_srgb(color);
                caption(ui, name);
            }
        });
        if colors != old {
            g.colors.set(g.preset, colors);
        }
        percent(ui, l.pick("По горизонтали", "Across"), &mut g.x, 0.0);
        percent(ui, l.pick("По вертикали", "Down"), &mut g.y, 0.0);
        percent(ui, l.pick("Размер", "Size"), &mut g.size, 5.0);
        ui.horizontal(|ui| {
            let name = l.pick("Поворот", "Turn");
            ui.scope(|ui| {
                ui.set_width(120.0);
                caption(ui, name);
            });
            let text = format!("{:.0}°", g.rotation);
            if let Some(v) = slider(ui, name, true, g.rotation, (0.0, 360.0), 1.0, &text) {
                g.rotation = v;
            }
        });
        ui.checkbox(&mut g.backdrop, l.pick("Тёмная подложка", "Dark backdrop"));
    }

    fn microphone_row(&mut self, ui: &mut Ui, l: Lang, name: &mut String) {
        let default = l.pick("Микрофон по умолчанию", "Default microphone");
        let shown = if name.is_empty() { default } else { name.as_str() }.to_owned();
        let list = self.microphones.lock().unwrap().clone();
        let r = ComboBox::from_id_salt("microphone")
            .width(ui.available_width())
            .truncate()
            .selected_text(shown)
            .show_ui(ui, |ui| {
                ui.selectable_value(name, String::new(), default);
                for m in &list {
                    ui.selectable_value(name, m.clone(), m);
                }
            })
            .response;
        // могли подключить новый
        if r.clicked() {
            self.find_microphones(ui.ctx().clone());
        }
        if microphone::silent(name) {
            let text = l.pick(
                "С этого микрофона не приходит звук. Проверьте, подключён ли он и разрешён ли к нему доступ.",
                "No sound from this microphone. Check that it is connected and that access to it is allowed.",
            );
            warning(ui, |ui, color| {
                ui.label(RichText::new(text).size(12.0).color(color));
            });
        }
    }

    fn find_microphones(&self, ctx: Context) {
        let list = self.microphones.clone();
        std::thread::spawn(move || {
            let found = microphone::devices();
            *list.lock().unwrap() = found;
            ctx.request_repaint();
        });
    }

    /// Файл выбран?
    fn picked(&mut self, l: Lang, s: &mut Settings) {
        let Some((target, rx)) = &self.picking else { return };
        match rx.try_recv() {
            Ok(path) => {
                self.set_picture(l, s, *target, path);
                self.picking = None;
            }
            Err(TryRecvError::Disconnected) => self.picking = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    fn picture_row(&mut self, ui: &mut Ui, l: Lang, target: Target, path: &str) {
        ui.horizontal(|ui| {
            let button = Button::new(l.pick("Выбрать файл…", "Choose a file…"));
            if ui.add_enabled(self.picking.is_none(), button).clicked() {
                self.pick(ui.ctx().clone(), l, target);
            }
            let name = PathBuf::from(path).file_name().map(|n| n.to_string_lossy().into_owned());
            let text = name.unwrap_or_else(|| l.pick("файл не выбран", "no file chosen").into());
            ui.add(Label::new(RichText::new(text).size(12.0)).truncate()).on_hover_text(path);
        });
    }

    /// Системное окно выбора файла открывается в своём потоке, чтобы видео не замирало.
    fn pick(&mut self, ctx: Context, l: Lang, target: Target) {
        self.error = None;
        let (tx, rx) = mpsc::channel();
        let title = l.pick("Выберите картинку", "Choose a picture");
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_title(title);
            let _ = tx.send(
                dialog.add_filter("PNG, JPEG, BMP, GIF", &["png", "jpg", "jpeg", "bmp", "gif"]).pick_file(),
            );
            ctx.request_repaint();
        });
        self.picking = Some((target, rx));
    }

    fn set_picture(&mut self, l: Lang, s: &mut Settings, target: Target, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        let path = path.to_string_lossy().into_owned();
        if open_image(&path).is_none() {
            let text = l.pick("Не удалось прочитать картинку.", "Could not read this picture.");
            self.error = Some(text.into());
            return;
        }
        *match target {
            Target::Frame => &mut s.overlay.custom_frame_path,
            Target::Watermark => &mut s.overlay.watermark_image_path,
            Target::Shutter => &mut s.shutter.background_path,
        } = path;
    }
}

fn percent(ui: &mut Ui, name: &str, value: &mut f64, min: f64) {
    ui.horizontal(|ui| {
        ui.scope(|ui| {
            ui.set_width(120.0);
            caption(ui, name);
        });
        if let Some(v) = slider(ui, name, true, *value, (min, 100.0), 1.0, &format!("{value:.0} %")) {
            *value = v;
        }
    });
}

fn position(ui: &mut Ui, l: Lang, x: &mut f64, y: &mut f64) {
    percent(ui, l.pick("Отступ слева", "From the left"), x, 0.0);
    percent(ui, l.pick("Отступ сверху", "From the top"), y, 0.0);
}

fn text_row(ui: &mut Ui, name: &str, show: &mut bool, text: &mut String) {
    ui.horizontal(|ui| {
        ui.scope(|ui| {
            ui.set_width(120.0);
            ui.checkbox(show, name);
        });
        let field = TextEdit::singleline(text).char_limit(80).desired_width(f32::INFINITY);
        let r = ui.add(field);
        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, name));
        // набранный текст хотят увидеть сразу
        if r.changed() && !text.is_empty() {
            *show = true;
        }
    });
}

fn shortcut(ui: &mut Ui, l: Lang, s: &mut Settings, engine: Option<&Engine>) {
    let state = engine.map(|e| e.hotkey.state()).unwrap_or_default();
    match &state {
        hotkey::State::Active(keys) if *keys == hotkey::Keys::default() => {
            caption(ui, l.pick("Клавиши работают в любой программе.", "The shortcuts work in any program."));
        }
        hotkey::State::Active(keys) => {
            let all = [
                (&keys.shutter, l.pick("закрывает камеру", "blanks the camera")),
                (
                    &keys.camera,
                    l.pick("основная или фронтальная камера", "flips between back and front camera"),
                ),
                (&keys.switch, l.pick("переключает телефоны", "switches between two phones")),
            ];
            for (key, text) in all.iter().filter(|(key, _)| !key.is_empty()) {
                caption(ui, &format!("{key} — {text}"));
            }
            hint(ui, l.pick("Работают в любой программе.", "They work in any program."));
        }
        hotkey::State::Waiting => {
            caption(ui, l.pick("Ответьте на вопрос системы…", "Answer the system's question…"));
        }
        hotkey::State::Unavailable if cfg!(windows) => {
            let text = l.pick(
                "Ctrl+Alt+S и Ctrl+Alt+Shift+S уже заняты другими программами.",
                "Ctrl+Alt+S and Ctrl+Alt+Shift+S are taken by other programs.",
            );
            caption(ui, text);
        }
        hotkey::State::Off | hotkey::State::Declined | hotkey::State::Unavailable => {
            if state != hotkey::State::Unavailable {
                let text = l.pick("Включить глобальную клавишу", "Turn on a global shortcut");
                if primary(ui, text, engine.is_some(), 32.0) {
                    s.global_shortcut = true;
                }
            } else {
                caption(
                    ui,
                    l.pick(
                        "Эта система не даёт программам назначать глобальные клавиши.",
                        "This system does not let programs register global shortcuts.",
                    ),
                );
            }
            hint(
                ui,
                l.pick(
                    "Клавишу можно назначить и в настройках рабочего стола, команды: wificam --shutter, --camera и --switch",
                    "You can also assign a key in your desktop settings, commands: wificam --shutter, --camera and --switch",
                ),
            );
        }
    }
}

fn thermal_text(l: Lang, t: Thermal) -> &'static str {
    match t {
        Thermal::None => l.pick("нормальный", "normal"),
        Thermal::Light => l.pick("небольшой", "light"),
        Thermal::Moderate => l.pick("умеренный", "moderate"),
        Thermal::Severe => l.pick("сильный", "severe"),
        Thermal::Critical | Thermal::Emergency | Thermal::Shutdown => l.pick("опасный", "critical"),
    }
}

/// Сообщение о том, что делается ради батареи; `None` — всё в порядке.
pub fn saver_notice(s: &Session) -> Option<String> {
    let l = s.lang;
    let action = s.saving?;
    let v = s.saver();
    let why = match (v.low, v.hot) {
        (true, true) => l.pick("Телефон разряжен и перегрелся", "The phone is low on battery and too hot"),
        (_, true) => l.pick("Телефон перегрелся", "The phone is too hot"),
        _ => l.pick("Телефон разряжается", "The phone's battery is low"),
    };
    let what = match action {
        SaverAction::Notify => "",
        SaverAction::Reduce => l.pick(": качество снижено", ": quality is reduced"),
        SaverAction::Pause => l.pick(": камера на паузе", ": the camera is paused"),
    };
    Some(format!("{why}{what}."))
}

fn battery(ui: &mut Ui, session: &Session, s: &mut Settings) {
    let l = session.lang;
    card(ui, l.pick("ТЕЛЕФОН", "PHONE"), |ui| match session.power() {
        None => {
            let text = match session.link {
                Link::Connected => l.pick(
                    "Телефон не сообщает о батарее. Обновите на нём WiFiCam.",
                    "The phone does not report its battery. Update WiFiCam on it.",
                ),
                _ => l.pick("Данные появятся после подключения.", "Shown after connecting."),
            };
            caption(ui, text);
        }
        Some(p) => {
            let mut parts = Vec::new();
            if let Some(b) = p.battery {
                let charging = if p.charging == Some(true) {
                    l.pick(", заряжается", ", charging")
                } else {
                    ""
                };
                parts.push(format!("{}: {b} %{charging}", l.pick("Заряд", "Battery")));
            }
            if let Some(t) = p.battery_temp {
                parts.push(format!("{}: {t:.1} °C", l.pick("Температура", "Temperature")));
            }
            if let Some(t) = p.thermal {
                parts.push(format!("{}: {}", l.pick("Нагрев", "Heating"), thermal_text(l, t)));
            }
            caption(ui, &parts.join("\n"));
        }
    });
    if let Some(text) = saver_notice(session) {
        warning(ui, |ui, color| {
            ui.label(RichText::new(text).size(12.0).color(color));
        });
    }
    card(ui, l.pick("ЭКОНОМИЯ БАТАРЕИ", "BATTERY SAVER"), |ui| {
        ui.checkbox(
            &mut s.power_saver_enabled,
            l.pick("Следить за зарядом и нагревом телефона", "Watch the phone's battery and temperature"),
        );
        ui.add_enabled_ui(s.power_saver_enabled, |ui| {
            let name = l.pick("Низкий заряд", "Low battery");
            threshold(ui, l, name, (&mut s.low_battery_percent, LOW_BATTERY, "%"), &mut s.low_battery_action);
            let name = l.pick("Перегрев", "Overheating");
            threshold(ui, l, name, (&mut s.overheat_temp, OVERHEAT, "°C"), &mut s.overheat_action);
            ui.checkbox(
                &mut s.ignore_charging,
                l.pick(
                    "Не реагировать на заряд, пока телефон заряжается",
                    "Ignore the battery level while the phone is charging",
                ),
            );
        });
        hint(
            ui,
            l.pick(
                "«Снизить» — 720p, 30 к/с. Обычная работа возвращается сама.",
                "“Reduce” means 720p at 30 fps. Normal quality returns by itself.",
            ),
        );
    });
}

fn threshold(
    ui: &mut Ui,
    l: Lang,
    name: &str,
    (value, range, unit): (&mut i32, std::ops::RangeInclusive<i32>, &str),
    action: &mut SaverAction,
) {
    caption(ui, name);
    let limits = (*range.start() as f64, *range.end() as f64);
    if let Some(v) = slider(ui, name, true, *value as f64, limits, 1.0, &format!("{value} {unit}")) {
        *value = v as i32;
    }
    let all = [SaverAction::Notify, SaverAction::Reduce, SaverAction::Pause];
    let names = l.pick(["Сообщить", "Снизить качество", "Пауза"], ["Tell me", "Reduce quality", "Pause"]);
    let buttons = std::array::from_fn::<_, 3, _>(|i| (names[i], *action == all[i], true, ""));
    if let Some(i) = toggles(ui, buttons) {
        *action = all[i];
    }
}

/// Настройки съёмки, которые меняют редко.
fn camera(ui: &mut Ui, s: &mut Session) {
    let l = s.lang;
    ui.columns(2, |c| {
        let [left, right] = c else { return };
        left.spacing_mut().item_spacing.y = 8.0;
        right.spacing_mut().item_spacing.y = 8.0;
        card(left, l.pick("ПОВОРОТ И ОРИЕНТАЦИЯ", "ROTATION"), |ui| rotation_card(ui, s));
        card(left, l.pick("РУЧНАЯ СЪЁМКА", "MANUAL CONTROL"), |ui| {
            manual_rows(ui, s);
            stabilization_row(ui, s);
        });
        card(right, l.pick("ОБРАБОТКА КАРТИНКИ", "PICTURE"), |ui| picture_card(ui, s));
        card(left, l.pick("КАЧЕСТВО ВИДЕО", "VIDEO QUALITY"), |ui| {
            bitrate_row(ui, s);
            codec_row(ui, s);
        });
    });
}

fn sound(ui: &mut Ui, session: &Session, s: &mut Settings) {
    let l = session.lang;
    card(ui, l.pick("МИКРОФОН ТЕЛЕФОНА", "PHONE MICROPHONE"), |ui| {
        ui.checkbox(
            &mut s.audio_enabled,
            l.pick("Передавать звук на компьютер", "Send sound to this computer"),
        );
        ui.add_enabled_ui(s.audio_enabled, |ui| {
            ui.checkbox(&mut s.mic_muted, l.pick("Выключить микрофон", "Mute the microphone"));
            caption(ui, l.pick("Что передавать", "What to send"));
            let all = [AudioSource::Mic, AudioSource::MicSystem];
            let names = l
                .pick(["Микрофон", "Микрофон и звук телефона"], ["Microphone", "Microphone and phone sound"]);
            let buttons = std::array::from_fn::<_, 2, _>(|i| (names[i], s.audio_source == all[i], true, ""));
            if let Some(i) = toggles(ui, buttons) {
                s.audio_source = all[i];
            }
            if s.audio_source == AudioSource::MicSystem {
                hint(
                    ui,
                    l.pick(
                        "Нужен Android 10 или новее. Телефон спросит разрешение на запись экрана: \
                         без него Android не отдаёт звук. Сам экран WiFiCam не записывает.",
                        "Needs Android 10 or newer. The phone asks to allow screen recording: Android does \
                         not share its sound otherwise. WiFiCam does not record the screen.",
                    ),
                );
            }
        });
        sound_card(ui, session);
    });
    card(ui, l.pick("ВИРТУАЛЬНЫЙ МИКРОФОН", "VIRTUAL MICROPHONE"), |ui| {
        let text = if cfg!(windows) {
            l.pick(
                "В программах выберите микрофон «WiFiCam Virtual Microphone». Discord и браузеры в Windows \
                 его не показывают: они не поддерживают микрофоны DirectShow. OBS и другие программы \
                 с DirectShow — показывают.",
                "Pick “WiFiCam Virtual Microphone” in your program. On Windows, Discord and browsers do not \
                 list it because they do not support DirectShow microphones. OBS and other DirectShow \
                 programs do.",
            )
        } else if cfg!(feature = "pipewire") {
            l.pick(
                "В программах выберите микрофон «WiFiCam Virtual Microphone». В Discord: Настройки \
                 пользователя › Голос и видео › Устройство ввода.",
                "Pick “WiFiCam Virtual Microphone” in your program. In Discord: User Settings › Voice & \
                 Video › Input Device.",
            )
        } else {
            l.pick(
                "Эта сборка WiFiCam сделана без PipeWire, поэтому микрофона в ней нет.",
                "This build of WiFiCam was made without PipeWire, so it has no microphone.",
            )
        };
        caption(ui, text);
    });
}

/// Индикатор уровня и пояснение к нему.
pub fn sound_card(ui: &mut Ui, s: &Session) {
    level_meter(ui, s.pipeline.audio.level());
    caption(ui, &sound_status(s));
}

fn sound_status(s: &Session) -> String {
    let l = s.lang;
    let a = &s.audio;
    let set = &s.settings;
    if !set.audio_enabled {
        return l.pick("Звук выключен.", "Sound is off.").into();
    }
    if set.mic_muted {
        return l.pick("Микрофон выключен.", "The microphone is muted.").into();
    }
    if s.link != Link::Connected {
        return l.pick("Звук появится после подключения.", "Sound starts after connecting.").into();
    }
    if let Some(note) = &a.audio_note {
        return note.clone();
    }
    if a.audio_supported == Some(false) {
        return l
            .pick(
                "Разрешите WiFiCam микрофон в настройках телефона.",
                "Allow WiFiCam to use the microphone in the phone's settings.",
            )
            .into();
    }
    if a.audio_active.is_none() {
        return l
            .pick(
                "Этот телефон не передаёт звук. Обновите на нём WiFiCam.",
                "This phone does not send sound. Update WiFiCam on it.",
            )
            .into();
    }
    if s.pipeline.audio.level().is_none() {
        return l.pick("Звука пока нет.", "No sound yet.").into();
    }
    match a.audio_source {
        Some(AudioSource::MicSystem) => {
            l.pick("Идёт звук микрофона и телефона.", "Receiving microphone and phone sound.").into()
        }
        _ => l.pick("Идёт звук микрофона.", "Receiving microphone sound.").into(),
    }
}

fn level_meter(ui: &mut Ui, level: Option<f32>) {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
    let db = level.unwrap_or(SILENCE_DB);
    r.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, format!("{db:.0} dB")));
    ui.painter().rect_filled(rect, 5, colors().list);
    let part = (1.0 - db / SILENCE_DB).clamp(0.0, 1.0);
    let color = if db > -6.0 { colors().yellow } else { colors().green };
    let filled = Rect::from_min_size(rect.min, vec2(rect.width() * part, rect.height()));
    ui.painter().rect_filled(filled, 5, color);
}

fn themes(ui: &mut Ui, l: Lang, current: &mut Theme) {
    card(ui, l.pick("ТЕМА", "THEME"), |ui| {
        for row in Theme::ALL.chunks(2) {
            ui.columns(2, |c| {
                for (ui, theme) in c.iter_mut().zip(row) {
                    if theme_tile(ui, *theme, l, *current == *theme).clicked() {
                        *current = *theme;
                    }
                }
            });
        }
    });
}

/// Окно программы в миниатюре: превью, панель с текстом и главная кнопка.
fn theme_tile(ui: &mut Ui, theme: Theme, l: Lang, selected: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 112.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, selected, theme.name(l)));
    let (c, now, p) = (theme.palette(), colors(), ui.painter());
    let border = match (selected, r.hovered() || r.has_focus()) {
        (true, _) => Stroke::new(2.0, now.checked_border),
        (_, true) => Stroke::new(1.0, now.checked_border),
        _ => Stroke::new(1.0, now.control_border),
    };
    p.rect(rect, 8, now.control, border, StrokeKind::Inside);
    let window = Rect::from_min_max(rect.min + vec2(8.0, 8.0), rect.max - vec2(8.0, 30.0));
    p.rect(window, 5, c.window, Stroke::new(1.0, c.card_border), StrokeKind::Inside);
    let inner = window.shrink(7.0);
    let (video, side) = inner.split_left_right_at_fraction(0.55);
    p.rect_filled(video, 3, c.preview);
    let side = side.with_min_x(side.left() + 7.0);
    p.rect(side, 3, c.card, Stroke::new(1.0, c.card_border), StrokeKind::Inside);
    let line = |y: f32, width: f32, color, height: f32| {
        let min = side.min + vec2(7.0, y);
        p.rect_filled(Rect::from_min_size(min, vec2((side.width() - 14.0) * width, height)), 2, color);
    };
    line(8.0, 0.8, c.text, 4.0);
    line(17.0, 0.55, c.muted, 4.0);
    line(29.0, 1.0, c.primary, 12.0);
    let pos = pos2(rect.left() + 10.0, rect.bottom() - 15.0);
    p.text(pos, Align2::LEFT_CENTER, theme.name(l), FontId::proportional(12.5), now.text);
    if selected {
        let at = pos2(rect.right() - 18.0, pos.y);
        let check = vec![at + vec2(-5.0, 0.0), at + vec2(-1.5, 3.5), at + vec2(5.0, -4.0)];
        p.line(check, Stroke::new(2.0, now.checked_border));
    }
    r
}

fn updates(ui: &mut Ui, l: Lang, s: &mut Settings, engine: Option<&Engine>) {
    let state = engine.map(|e| e.updates.state()).unwrap_or_default();
    card(ui, l.pick("ОБНОВЛЕНИЯ", "UPDATES"), |ui| {
        caption(
            ui,
            &format!("{} {}", l.pick("Установлена версия", "Installed version"), env!("CARGO_PKG_VERSION")),
        );
        match &state {
            update::State::Unknown => {}
            update::State::Checking => hint(ui, l.pick("Проверяю…", "Checking…")),
            update::State::UpToDate => {
                hint(ui, l.pick("Это последняя версия.", "This is the latest version."))
            }
            update::State::Failed => {
                hint(
                    ui,
                    l.pick(
                        "Не удалось проверить: нет связи с GitHub.",
                        "Could not check: GitHub is unreachable.",
                    ),
                );
            }
            update::State::Available { version, url } => {
                let text = l.pick("Скачать версию", "Download version");
                ui.hyperlink_to(format!("{text} {version}"), url);
            }
        }
        let ready = engine.is_some() && state != update::State::Checking;
        if primary(ui, l.pick("Проверить сейчас", "Check now"), ready, 32.0) {
            if let Some(e) = engine {
                let window = e.window.clone();
                e.updates.check(std::sync::Arc::new(move || window.wake()));
            }
        }
        ui.checkbox(&mut s.auto_update, l.pick("Проверять при запуске", "Check when WiFiCam starts"));
        hint(
            ui,
            l.pick(
                "WiFiCam только сообщает о новой версии и ничего не скачивает сам.",
                "WiFiCam only tells you about a new version and never downloads it by itself.",
            ),
        );
    });
    card(ui, l.pick("О ПРОГРАММЕ", "ABOUT"), |ui| {
        ui.hyperlink_to(l.pick("Страница проекта на GitHub", "Project page on GitHub"), PROJECT);
    });
}
