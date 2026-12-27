//! Задачи сборки: `cargo xtask apk`, `linux`, `windows`.

mod apk;
mod ffmpeg;
mod linux;
mod windows;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub type Result<T> = std::result::Result<T, String>;

const HELP: &str = "\
cargo xtask apk [--release] [--abi ABI]...
    Собирает dist/WiFiCam-android.apk (debug) или dist/WiFiCam-<версия>-android.apk.
    ABI: arm64-v8a, armeabi-v7a, x86_64 (по умолчанию все).
    Нужны Android SDK (build-tools, platform), NDK и Java; пути берутся из
    ANDROID_HOME и ANDROID_NDK_HOME, иначе ищутся в обычных местах.

cargo xtask linux
    Собирает dist/linux/wificam — одну программу со встроенными FFmpeg и APK.

cargo xtask windows [--target TARGET]
    Собирает dist/windows/WiFiCam.exe — то же и виртуальная камера внутри.

    Обе команды встраивают готовый APK (сначала cargo xtask apk) и при первом запуске
    скачивают и собирают FFmpeg: нужны компилятор C, make, nasm, pkg-config и Python 3.
    Для Windows из Linux — mingw-w64-gcc или zig.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("apk") => apk::run(&args[1..]),
        Some("linux") => linux::run(&args[1..]),
        Some("windows") => windows::run(&args[1..]),
        _ => {
            println!("{HELP}");
            return if args.is_empty() || args[0] == "--help" {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            };
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ошибка: {e}");
            ExitCode::FAILURE
        }
    }
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("workspace root").to_owned()
}

/// Каталог сборки: учитывает CARGO_TARGET_DIR.
pub fn target_dir() -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(d) => root().join(d),
        None => root().join("target"),
    }
}

pub fn cargo() -> Command {
    let mut c = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    c.current_dir(root());
    c
}

pub fn exec(cmd: &mut Command) -> Result<()> {
    let name = Path::new(cmd.get_program()).file_name().unwrap_or_default().to_string_lossy().into_owned();
    let status = cmd.status().map_err(|e| format!("не удалось запустить {name}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{name}: {status}"))
    }
}

pub fn copy(from: &Path, to: &Path) -> Result<()> {
    std::fs::copy(from, to).map(drop).map_err(|e| format!("{} → {}: {e}", from.display(), to.display()))
}

pub const APK: &str = "WiFiCam-android.apk";
pub const LICENSES: &str = "THIRD-PARTY.txt";

/// APK, который встраивается в программу и раздаётся телефону по QR-коду.
pub fn find_apk() -> Result<PathBuf> {
    let dist = root().join("dist");
    let release = dist.join(format!("WiFiCam-{}-android.apk", env!("CARGO_PKG_VERSION")));
    [release, dist.join(APK)]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or("сначала соберите приложение для телефона: cargo xtask apk".into())
}

/// Готовит папку и убирает из неё файлы прошлых сборок; чужие файлы не трогает.
pub fn reset_dir(dir: &Path, ours: &[&str]) -> Result<()> {
    create_dir(dir)?;
    for name in ours.iter().filter(|n| **n != "wificam") {
        let _ = std::fs::remove_file(dir.join(name));
    }
    Ok(())
}

pub fn copy_licenses(out: &Path) -> Result<()> {
    copy(&root().join("LICENSE"), &out.join("LICENSE"))?;
    copy(&root().join("packaging").join(LICENSES), &out.join(LICENSES))
}

pub fn create_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
}
