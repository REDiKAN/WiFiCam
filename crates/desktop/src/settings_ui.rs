//! Страница настроек. Занимает место панели управления, поэтому превью остаётся на виду,
//! и оверлеи видны на нём сразу.

use crate::app::{camera_label, caption, card, hint, primary, slider, toggles, warning, ERROR_TEXT};
use crate::audio::SILENCE_DB;
use crate::engine::Engine;
use crate::hotkey;
use crate::overlay::{open_image, ClockMode, FrameMode, OverlaySettings};
use crate::session::{Link, Session};
use crate::settings::{Language, SaverAction, Settings, LOW_BATTERY, OVERHEAT};
use crate::update::{self, PROJECT};
use eframe::egui::*;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use wificam_core::lang::Lang;
use wificam_core::proto::{AudioSource, CameraSide, Thermal};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    General,
    Overlays,
    Battery,
    Sound,
    Updates,
}

/// Для какой настройки выбирается картинка.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Frame,
    Watermark,
}

pub struct Page {
    tab: Tab,
    /// Открыто системное окно выбора файла.
    picking: Option<(Target, Receiver<Option<PathBuf>>)>,
    error: Option<String>,
}

impl Page {
    pub fn new() -> Self {
        Self { tab: Tab::General, picking: None, error: None }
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
        let tabs = [Tab::General, Tab::Overlays, Tab::Battery, Tab::Sound, Tab::Updates];
        let names = l.pick(
            ["Общие", "Оверлеи", "Батарея", "Звук", "Обновления"],
            ["General", "Overlays", "Battery", "Sound", "Updates"],
        );
        let buttons = std::array::from_fn::<_, 5, _>(|i| (names[i], self.tab == tabs[i], true, ""));
        if let Some(i) = toggles(ui, buttons) {
            self.tab = tabs[i];
            self.error = None;
        }
        ui.spacing_mut().item_spacing.y = 8.0;
        let mut new = s.settings.clone();
        match self.tab {
            Tab::General => self.general(ui, l, &mut new, engine),
            Tab::Overlays => self.overlays(ui, l, &mut new.overlay),
            Tab::Battery => battery(ui, s, &mut new),
            Tab::Sound => sound(ui, s, &mut new),
            Tab::Updates => updates(ui, l, &mut new, engine),
        }
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).size(12.0).color(ERROR_TEXT));
        }
        s.update_settings(|old| *old = new);
        open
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
        card(ui, l.pick("КЛАВИША ДЛЯ ШТОРКИ", "SHUTTER KEY"), |ui| {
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
        if let Some((target, rx)) = &self.picking {
            match rx.try_recv() {
                Ok(path) => {
                    self.set_picture(l, o, *target, path);
                    self.picking = None;
                }
                Err(TryRecvError::Disconnected) => self.picking = None,
                Err(TryRecvError::Empty) => {}
            }
        }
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
            let _ = tx.send(dialog.add_filter("PNG, JPEG", &["png", "jpg", "jpeg"]).pick_file());
            ctx.request_repaint();
        });
        self.picking = Some((target, rx));
    }

    fn set_picture(&mut self, l: Lang, o: &mut OverlaySettings, target: Target, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        let path = path.to_string_lossy().into_owned();
        if open_image(&path).is_none() {
            let text = l.pick("Не удалось прочитать картинку.", "Could not read this picture.");
            self.error = Some(text.into());
            return;
        }
        *match target {
            Target::Frame => &mut o.custom_frame_path,
            Target::Watermark => &mut o.watermark_image_path,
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
        hotkey::State::Active(name) if name.is_empty() => {
            caption(ui, l.pick("Клавиша работает в любой программе.", "The shortcut works in any program."));
        }
        hotkey::State::Active(name) => {
            let text = l.pick("закрывает камеру в любой программе", "blanks the camera from any program");
            caption(ui, &format!("{name} — {text}"));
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
                    "Клавишу можно назначить и в настройках рабочего стола, команда: wificam --shutter",
                    "You can also assign a key in your desktop settings, command: wificam --shutter",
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
    ui.painter().rect_filled(rect, 5, Color32::from_rgb(0x0E, 0x13, 0x1B));
    let part = (1.0 - db / SILENCE_DB).clamp(0.0, 1.0);
    let color =
        if db > -6.0 { Color32::from_rgb(0xF0, 0xB4, 0x3C) } else { Color32::from_rgb(0x3F, 0xD1, 0x8A) };
    let filled = Rect::from_min_size(rect.min, vec2(rect.width() * part, rect.height()));
    ui.painter().rect_filled(filled, 5, color);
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
