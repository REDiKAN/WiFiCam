//! WiFiCam для ПК: принимает видео с телефона и отдаёт его как веб-камеру.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod audio;
mod blur;
mod client;
mod decoder;
mod discovery;
mod engine;
mod hotkey;
mod instance;
mod log;
mod looks;
mod microphone;
mod mkv;
mod overlay;
mod pipeline;
mod recorder;
mod saver;
mod session;
mod settings;
mod settings_ui;
mod setup;
mod shutter;
mod stats;
mod theme;
mod tools;
mod tray;
mod update;
mod usb;
mod vcam;
mod voice;

use discovery::Phone;
use engine::{Action, Engine};
use std::process::ExitCode;
use std::sync::Arc;

const HELP: &str = "\
WiFiCam — камера Android-телефона как веб-камера / Android phone as a webcam

wificam [--connect IP[:PORT]] [--minimized]
wificam --shutter | --switch | --camera

  --connect    подключиться по адресу, если поиск в сети не находит телефон
               connect to this address when discovery does not find the phone
  --minimized  запустить в трее, без окна
               start in the tray, without a window
  --shutter    закрыть или открыть шторку в уже запущенной программе
               close or open the shutter in the running program
  --switch     показать второй телефон вместо первого в уже запущенной программе
               switch to the second phone in the running program
  --camera     сменить камеру телефона: основная или фронтальная
               flip between the back and front camera in the running program";

#[derive(Debug, Default, PartialEq)]
struct Args {
    phone: Option<Phone>,
    minimized: bool,
    /// Команда уже запущенной программе.
    command: Option<Action>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--connect" => {
                let v = args.next().unwrap_or_default();
                let addr = discovery::parse_address(&v)
                    .ok_or_else(|| format!("--connect: IP[:PORT], получено/got «{v}»"))?;
                parsed.phone = Some(Phone::manual(addr));
            }
            "--minimized" => parsed.minimized = true,
            "--shutter" => parsed.command = Some(Action::Shutter),
            "--switch" => parsed.command = Some(Action::Switch),
            "--camera" => parsed.command = Some(Action::Camera),
            _ => return Err(HELP.into()),
        }
    }
    Ok(parsed)
}

/// Передаёт просьбу уже запущенной программе; `true` — она её приняла.
fn hand_over(args: &Args) -> bool {
    if args.command.is_some() {
        return instance::send(args.command.as_ref());
    }
    match &args.phone {
        Some(p) => instance::send(Some(&Action::Connect(p.addr.to_string()))),
        None if args.minimized => instance::send(None),
        None => instance::send(Some(&Action::Open)),
    }
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let [_, flag, verb] = &std::env::args().collect::<Vec<_>>()[..] {
        if flag == setup::ELEVATED_FLAG {
            return setup::elevated(verb);
        }
    }
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    if hand_over(&args) {
        return ExitCode::SUCCESS;
    }
    if args.command.is_some() {
        eprintln!("WiFiCam не запущен / WiFiCam is not running");
        return ExitCode::FAILURE;
    }
    log::init();
    log!("WiFiCam {}", env!("CARGO_PKG_VERSION"));

    let engine = Engine::start(args.phone);
    instance::listen(engine.actions());
    let mut result = ExitCode::SUCCESS;
    let mut visible = !args.minimized;
    // Закрытое окно уничтожается, а не прячется: в Wayland прятать окна нельзя.
    loop {
        if visible {
            if let Err(e) = run_window(&engine) {
                log!("window: {e}");
                result = ExitCode::FAILURE;
                break;
            }
            if !engine.stays_in_tray() {
                break;
            }
        }
        if !engine.window.wait_for_open() {
            break;
        }
        visible = true;
    }
    engine.hotkey.release();
    let mut session = engine.session.lock().unwrap();
    session.flush();
    session.pipeline.recorder.finish();
    // прошлая запись второго телефона может ещё дописываться
    session.with_other(|s| s.pipeline.recorder.finish());
    result
}

fn run_window(engine: &Arc<Engine>) -> eframe::Result {
    let size = tray::ICON_SIZE as u32;
    let icon = eframe::egui::IconData { rgba: tray::icon(), width: size, height: size };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("WiFiCam")
            .with_app_id("wificam")
            .with_icon(icon)
            .with_inner_size([1320.0, 880.0])
            .with_min_inner_size([980.0, 600.0]),
        centered: true,
        ..Default::default()
    };
    let e = engine.clone();
    let result = eframe::run_native(
        "wificam",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::start(&cc.egui_ctx, e)))),
    );
    engine.window.attach(None);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let parse = |a: &[&str]| parse_args(a.iter().map(|s| s.to_string()));
        let addr = |a: &[&str]| parse(a).unwrap().phone.unwrap().addr;
        assert_eq!(parse(&[]), Ok(Args::default()));
        assert_eq!(addr(&["--connect", "10.0.0.2"]), "10.0.0.2:45891".parse().unwrap());
        assert_eq!(addr(&["--connect", "10.0.0.2:5"]), "10.0.0.2:5".parse().unwrap());
        assert!(parse(&["--minimized"]).unwrap().minimized);
        assert_eq!(parse(&["--shutter"]).unwrap().command, Some(Action::Shutter));
        assert_eq!(parse(&["--switch"]).unwrap().command, Some(Action::Switch));
        assert_eq!(parse(&["--camera"]).unwrap().command, Some(Action::Camera));
        for bad in [&["--connect"][..], &["--connect", "phone"], &["-x"]] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
