//! Интерфейс настройки: камера, FFmpeg, установка на телефон, меню приложений.

use crate::app::{caption, card, hint, primary, toggles, warning};
use crate::setup::{menu, phone, Outcome, Setup, State, Task};
use crate::theme::colors;
use crate::vcam::Problem;
use eframe::egui::*;
use qrcodegen::{QrCode, QrCodeEcc};
use wificam_core::lang::Lang;

pub struct Tools {
    setup: Setup,
    password: String,
    has_decoder: bool,
    menu_available: bool,
    /// Итог последнего действия.
    note: Option<Result<String, String>>,
    share: Option<Result<phone::Share, String>>,
    lang: Lang,
}

impl Tools {
    pub fn new(lang: Lang) -> Self {
        Self {
            setup: Setup::new(lang),
            password: String::new(),
            has_decoder: crate::decoder::detect(),
            menu_available: menu::available(),
            note: None,
            share: None,
            lang,
        }
    }

    pub fn set_lang(&mut self, lang: Lang) {
        if self.lang != lang {
            self.lang = lang;
            self.setup.lang = lang;
        }
    }

    pub fn open_phone_install(&mut self) {
        let l = self.lang;
        self.share = Some(match phone::load_apk() {
            None => Err(format!(
                "{} {}",
                l.pick("Рядом с программой нет файла", "This file is missing next to the program:"),
                phone::APK
            )),
            Some(apk) => phone::Share::start(apk).map_err(|e| {
                crate::log!("apk server: {e}");
                l.pick("Компьютер не подключён к локальной сети.", "This computer is not on a local network.")
                    .into()
            }),
        });
    }

    /// Баннеры и карточка «Установка» под остальными карточками.
    pub fn show(&mut self, ui: &mut Ui, camera: Option<Problem>) {
        let l = self.lang;
        self.collect_result();
        let state = self.setup.state();
        if let State::Running(task) = state {
            warning(ui, |ui, color| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(running_text(l, task)).size(12.0).color(color));
                });
            });
        } else {
            if !self.has_decoder {
                let text = l.pick(
                    "Для показа видео нужны библиотеки FFmpeg.",
                    "The FFmpeg libraries are needed to show video.",
                );
                self.fixable(ui, text, l.pick("Установить FFmpeg", "Install FFmpeg"), Task::Decoder);
            }
            match &camera {
                Some(Problem::NotSetUp) => {
                    let text = if cfg!(windows) {
                        l.pick(
                            "Другие программы пока не видят камеру или микрофон: их нужно один раз добавить в систему.",
                            "Other programs cannot see the camera or the microphone yet: they have to be added to the system once.",
                        )
                    } else {
                        l.pick(
                            "Другие программы пока не видят камеру: её нужно один раз добавить в систему.",
                            "Other programs cannot see the camera yet: it has to be added to the system once.",
                        )
                    };
                    self.fixable(ui, text, l.pick("Настроить камеру", "Set up camera"), Task::Camera);
                }
                Some(Problem::Busy) => warning(ui, |ui, color| {
                    let text = l.pick(
                        "Виртуальную камеру занимает другая программа. Закройте второе окно WiFiCam.",
                        "Another program is feeding the virtual camera. Close the other WiFiCam window.",
                    );
                    ui.label(RichText::new(text).size(12.0).color(color));
                }),
                Some(Problem::Other(e)) => warning(ui, |ui, color| {
                    let text =
                        l.pick("Не удалось открыть виртуальную камеру", "Cannot open the virtual camera");
                    let text = format!("{text}: {e}");
                    ui.label(RichText::new(text).size(12.0).color(color));
                }),
                None => {}
            }
        }
        match &self.note {
            Some(Ok(text)) => caption(ui, text),
            Some(Err(text)) => {
                ui.label(RichText::new(text).size(12.0).color(colors().error));
            }
            None => {}
        }
        card(ui, l.pick("УСТАНОВКА", "INSTALLATION"), |ui| {
            let idle = !matches!(self.setup.state(), State::Running(_));
            let buttons = [
                (l.pick("Приложение на телефон", "App on the phone"), false, true, ""),
                (l.pick("Добавить в меню", "Add to app menu"), false, self.menu_available, ""),
                (
                    l.pick("Удалить камеру", "Remove camera"),
                    false,
                    idle && camera.is_none(),
                    l.pick(
                        "Убрать виртуальную камеру из системы",
                        "Take the virtual camera out of the system",
                    ),
                ),
            ];
            let clicked = if ui.available_width() > 450.0 {
                toggles(ui, buttons)
            } else {
                let mut clicked = None;
                for (i, b) in buttons.into_iter().enumerate() {
                    if toggles(ui, [b]).is_some() {
                        clicked = Some(i);
                    }
                }
                clicked
            };
            match clicked {
                Some(0) => self.open_phone_install(),
                Some(1) => self.add_to_menu(),
                Some(2) => self.start(Task::RemoveCamera),
                _ => {}
            }
        });
        self.password_window(ui.ctx());
        self.phone_window(ui.ctx());
    }

    fn fixable(&mut self, ui: &mut Ui, text: &str, button: &str, task: Task) {
        let mut clicked = false;
        warning(ui, |ui, color| {
            ui.label(RichText::new(text).size(12.0).color(color));
            clicked = primary(ui, button, true, 32.0);
        });
        if clicked {
            self.start(task);
        }
    }

    fn start(&mut self, task: Task) {
        self.note = None;
        self.setup.start(task, None);
    }

    fn collect_result(&mut self) {
        let l = self.lang;
        let State::Finished(task, outcome) = self.setup.state() else { return };
        match outcome {
            // окно пароля остаётся, пока пользователь не ответит
            Outcome::NeedPassword { .. } => return,
            Outcome::Cancelled => self.note = None,
            Outcome::Failed(e) => self.note = Some(Err(e)),
            Outcome::Done => {
                self.has_decoder = crate::decoder::detect();
                self.note = Some(Ok(match task {
                    Task::Camera => l.pick(
                        "Камера добавлена. Если Discord или браузер открыт, перезапустите его.",
                        "Camera added. If Discord or a browser is open, restart it.",
                    ),
                    Task::RemoveCamera => l.pick("Камера удалена.", "Camera removed."),
                    Task::Decoder => l.pick("FFmpeg установлен.", "FFmpeg installed."),
                }
                .into()));
            }
        }
        self.setup.reset();
    }

    fn add_to_menu(&mut self) {
        let l = self.lang;
        self.note = Some(match menu::add() {
            Ok(()) => {
                Ok(l.pick("WiFiCam добавлен в меню приложений.", "WiFiCam is now in the app menu.").into())
            }
            Err(e) => {
                Err(format!("{}: {e}", l.pick("Не удалось добавить в меню", "Could not add to the menu")))
            }
        });
        self.menu_available = menu::available();
    }

    fn password_window(&mut self, ctx: &Context) {
        let l = self.lang;
        let State::Finished(task, Outcome::NeedPassword { wrong }) = self.setup.state() else { return };
        let (mut submit, mut cancel) = (false, false);
        let modal = Modal::new(Id::unique("password")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(
                RichText::new(l.pick("Нужен пароль администратора", "Administrator password")).size(16.0),
            );
            caption(
                ui,
                l.pick(
                    "Чтобы изменить систему, введите пароль, с которым вы входите в компьютер. \
                     WiFiCam его не сохраняет.",
                    "To change the system, enter the password you use to log in to this computer. \
                     WiFiCam does not store it.",
                ),
            );
            let field =
                ui.add(TextEdit::singleline(&mut self.password).password(true).desired_width(f32::INFINITY));
            if wrong {
                ui.label(
                    RichText::new(l.pick("Неверный пароль.", "Wrong password."))
                        .size(12.0)
                        .color(colors().error),
                );
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !field.has_focus() && !enter {
                field.request_focus();
            }
            submit = primary(ui, l.pick("Продолжить", "Continue"), !self.password.is_empty(), 34.0)
                || enter && !self.password.is_empty();
            cancel = ui.button(l.pick("Отмена", "Cancel")).clicked();
        });
        if submit {
            self.setup.start(task, Some(std::mem::take(&mut self.password)));
        } else if cancel || modal.should_close() {
            self.password.clear();
            self.setup.reset();
        }
    }

    fn phone_window(&mut self, ctx: &Context) {
        let l = self.lang;
        let Some(share) = &self.share else { return };
        let mut close = false;
        let modal = Modal::new(Id::unique("phone")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(RichText::new(l.pick("Установка на телефон", "Install on the phone")).size(16.0));
            match share {
                Err(e) => {
                    ui.label(RichText::new(e).size(12.0).color(colors().error));
                }
                Ok(share) => {
                    caption(
                        ui,
                        l.pick(
                            "1. Подключите телефон к той же сети Wi-Fi.\n\
                             2. Наведите на код камеру телефона и откройте ссылку.\n\
                             3. Откройте скачанный файл и разрешите установку.",
                            "1. Connect the phone to the same Wi-Fi network.\n\
                             2. Point the phone's camera at the code and open the link.\n\
                             3. Open the downloaded file and allow the installation.",
                        ),
                    );
                    ui.vertical_centered(|ui| qr(ui, &share.url));
                    ui.add(Label::new(RichText::new(&share.url).size(13.0)).selectable(true));
                    hint(
                        ui,
                        l.pick(
                            "Не закрывайте это окно, пока файл скачивается.",
                            "Keep this window open until the download finishes.",
                        ),
                    );
                }
            }
            close = primary(ui, l.pick("Закрыть", "Close"), true, 34.0);
        });
        if close || modal.should_close() {
            self.share = None;
        }
    }
}

fn running_text(l: Lang, task: Task) -> &'static str {
    match task {
        Task::Camera => l.pick(
            "Настраиваю камеру… Первая установка может занять несколько минут.",
            "Setting up the camera… The first time can take a few minutes.",
        ),
        Task::RemoveCamera => l.pick("Удаляю камеру…", "Removing the camera…"),
        Task::Decoder => l.pick("Устанавливаю FFmpeg…", "Installing FFmpeg…"),
    }
}

/// Тёмное на белом с полем в 4 модуля — иначе часть сканеров код не читает.
fn qr(ui: &mut Ui, text: &str) {
    let Ok(code) = QrCode::encode_text(text, QrCodeEcc::Medium) else { return };
    let modules = code.size() + 8;
    let scale = (240.0 / modules as f32).floor();
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(modules as f32 * scale), Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(Role::Image, true, "QR"));
    let painter = ui.painter();
    painter.rect_filled(rect, 0, Color32::WHITE);
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                let min = rect.min + vec2(x as f32 + 4.0, y as f32 + 4.0) * scale;
                painter.rect_filled(Rect::from_min_size(min, Vec2::splat(scale)), 0, Color32::BLACK);
            }
        }
    }
}
