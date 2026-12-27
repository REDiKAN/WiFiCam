//! WiFiCam для ПК: принимает видео с телефона и отдаёт его как веб-камеру.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod client;
mod decoder;
mod discovery;
mod log;
mod pipeline;
mod session;
mod settings;
mod setup;
mod tools;
mod vcam;

use discovery::Phone;
use std::process::ExitCode;
use wificam_core::lang::Lang;

const HELP: &str = "\
WiFiCam — камера Android-телефона как веб-камера / Android phone as a webcam

wificam [--connect IP[:PORT]]

  --connect   подключиться по адресу, если поиск в сети не находит телефон
              connect to this address when discovery does not find the phone";

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<Phone>, String> {
    let mut phone = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--connect" => {
                let v = args.next().unwrap_or_default();
                let addr = discovery::parse_address(&v)
                    .ok_or_else(|| format!("--connect: IP[:PORT], получено/got «{v}»"))?;
                phone = Some(Phone::manual(addr));
            }
            _ => return Err(HELP.into()),
        }
    }
    Ok(phone)
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let [_, flag, verb] = &std::env::args().collect::<Vec<_>>()[..] {
        if flag == setup::ELEVATED_FLAG {
            return setup::elevated(verb);
        }
    }
    let manual = match parse_args(std::env::args().skip(1)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    log::init();
    let lang = Lang::from_locale(&sys_locale::get_locale().unwrap_or_default());
    log!("WiFiCam {}", env!("CARGO_PKG_VERSION"));

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("WiFiCam")
            .with_app_id("wificam")
            .with_inner_size([1320.0, 880.0])
            .with_min_inner_size([980.0, 600.0]),
        centered: true,
        ..Default::default()
    };
    match eframe::run_native(
        "wificam",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::start(&cc.egui_ctx, lang, manual)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log!("window: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let parse = |a: &[&str]| parse_args(a.iter().map(|s| s.to_string()));
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(
            parse(&["--connect", "10.0.0.2"]).unwrap().unwrap().addr,
            "10.0.0.2:45891".parse().unwrap()
        );
        assert_eq!(parse(&["--connect", "10.0.0.2:5"]).unwrap().unwrap().addr, "10.0.0.2:5".parse().unwrap());
        assert!(
            parse(&["--connect"]).is_err()
                && parse(&["--connect", "phone"]).is_err()
                && parse(&["-x"]).is_err()
        );
    }
}
