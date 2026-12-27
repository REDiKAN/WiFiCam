//! Регистрация DirectShow-камеры. Приложение запускает само себя с правами администратора
//! (окно UAC); копия с правами кладёт DLL в Program Files и регистрирует её.

use super::{Outcome, Task};
use std::borrow::Cow;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use wificam_core::lang::Lang;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

const DLL: &str = "WiFiCamVirtualCam.dll";
pub const ELEVATED_FLAG: &str = "--elevated-setup";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn run(task: Task, _: Option<String>, lang: Lang) -> Outcome {
    let verb = match task {
        Task::Camera => "camera",
        Task::RemoveCamera => "remove",
        Task::Decoder => {
            return Outcome::Failed(
                lang.pick(
                    "Рядом с WiFiCam.exe нет файлов FFmpeg. Распакуйте архив WiFiCam целиком.",
                    "The FFmpeg files next to WiFiCam.exe are missing. Unpack the whole WiFiCam archive.",
                )
                .into(),
            )
        }
    };
    let code = match elevate(verb) {
        Ok(code) => code,
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Outcome::Cancelled,
        Err(e) => return Outcome::Failed(e.message()),
    };
    crate::log!("setup {verb}: exit code {code}");
    Outcome::Failed(
        match code {
            0 => return Outcome::Done,
            20 => lang.pick(
                "Рядом с WiFiCam.exe нет файла WiFiCamVirtualCam.dll. Распакуйте архив WiFiCam целиком.",
                "WiFiCamVirtualCam.dll is missing next to WiFiCam.exe. Unpack the whole WiFiCam archive.",
            ),
            21 => lang.pick(
                "Не удалось записать камеру в Program Files. Закройте программы, которые её используют.",
                "Could not write the camera to Program Files. Close the programs that are using it.",
            ),
            _ => lang.pick(
                "Windows не зарегистрировала виртуальную камеру.",
                "Windows did not register the virtual camera.",
            ),
        }
        .into(),
    )
}

fn elevate(verb: &str) -> windows::core::Result<u32> {
    let exe = HSTRING::from(std::env::current_exe().unwrap_or_default().as_path());
    let args = HSTRING::from(format!("{ELEVATED_FLAG} {verb}"));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        ..Default::default()
    };
    let mut code = 0;
    // SAFETY: строки живут до конца вызова; полученный дескриптор закрывается здесь же.
    unsafe {
        ShellExecuteExW(&mut info)?;
        WaitForSingleObject(info.hProcess, INFINITE);
        let result = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        result?;
    }
    Ok(code)
}

/// Работа копии с правами администратора.
pub fn elevated(verb: &str) -> ExitCode {
    let dir =
        std::env::var_os("ProgramFiles").map_or("C:\\Program Files".into(), PathBuf::from).join("WiFiCam");
    let target = dir.join(DLL);
    ExitCode::from(match verb {
        "camera" => install(&dir, &target),
        "remove" => {
            let code = regsvr32(&["/s", "/u"], &target);
            // загруженную другой программой DLL удалить нельзя, но камеры в системе уже нет
            let _ = std::fs::remove_file(&target);
            remove_old(&dir);
            let _ = std::fs::remove_dir(&dir);
            code
        }
        _ => 2,
    })
}

/// DLL виртуальной камеры: встроена в готовые сборки, иначе лежит рядом с программой.
#[cfg(embed_vcam)]
fn load_dll() -> Option<Cow<'static, [u8]>> {
    Some(Cow::Borrowed(include_bytes!(env!("WIFICAM_VCAM_FILE"))))
}
#[cfg(not(embed_vcam))]
fn load_dll() -> Option<Cow<'static, [u8]>> {
    std::fs::read(std::env::current_exe().ok()?.with_file_name(DLL)).ok().map(Cow::Owned)
}

/// Прежние копии DLL, которые уже никто не держит.
fn remove_old(dir: &Path) {
    for old in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if old.file_name().to_string_lossy().ends_with(".old") {
            let _ = std::fs::remove_file(old.path());
        }
    }
}

fn install(dir: &Path, target: &Path) -> u8 {
    let Some(dll) = load_dll() else { return 20 };
    // та же версия уже на месте — остаётся только регистрация
    if std::fs::read(target).ok().as_deref() != Some(&*dll) {
        if std::fs::create_dir_all(dir).is_err() {
            return 21;
        }
        remove_old(dir);
        // загруженную DLL Windows не даёт перезаписать, но даёт переименовать
        if target.exists() {
            let _ = std::fs::rename(target, target.with_extension(format!("{}.old", std::process::id())));
        }
        if std::fs::write(target, &dll).is_err() {
            return 21;
        }
    }
    regsvr32(&["/s"], target)
}

fn regsvr32(flags: &[&str], dll: &Path) -> u8 {
    let ok = Command::new("regsvr32.exe")
        .args(flags)
        .arg(dll)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        0
    } else {
        22
    }
}
