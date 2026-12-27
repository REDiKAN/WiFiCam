//! «Добавить в меню»: на Linux копирует программу в ~/.local, на Windows создаёт ярлык.

use std::io;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::fs;
    use std::path::Path;

    const DESKTOP: &str = include_str!("../../../../packaging/linux/wificam.desktop");

    fn home() -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute())
    }

    pub fn available() -> bool {
        let same = |a: &Path, b: &Path| fs::canonicalize(a).ok() == fs::canonicalize(b).ok();
        match (home(), std::env::current_exe()) {
            (Some(h), Ok(exe)) => exe.is_file() && !same(&exe, &h.join(".local/bin/wificam")),
            _ => false,
        }
    }

    pub fn add() -> io::Result<()> {
        install(&home().ok_or(io::ErrorKind::NotFound)?.join(".local"))
    }

    pub(super) fn install(prefix: &Path) -> io::Result<()> {
        let bin = prefix.join("bin/wificam");
        replace(&std::env::current_exe()?, &bin)?;
        let entry = prefix.join("share/applications/wificam.desktop");
        fs::create_dir_all(entry.parent().unwrap())?;
        fs::write(entry, DESKTOP.replace("Exec=wificam", &format!("Exec={}", exec_quoted(&bin))))
    }

    /// Путь для поля Exec: кавычки, обратная косая черта, $ и ` экранируются, % удваивается.
    pub fn exec_quoted(path: &Path) -> String {
        let mut exec = String::from('"');
        for c in path.to_string_lossy().chars() {
            match c {
                '"' | '`' | '$' => exec.extend(['\\', '\\', c]),
                '\\' => exec.push_str("\\\\\\\\"),
                '%' => exec.push_str("%%"),
                c => exec.push(c),
            }
        }
        exec + "\""
    }

    /// Через временный файл: запущенную программу нельзя перезаписать на месте.
    fn replace(from: &Path, to: &Path) -> io::Result<()> {
        fs::create_dir_all(to.parent().unwrap())?;
        let tmp = to.with_extension("new");
        fs::copy(from, &tmp)?;
        fs::rename(tmp, to)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    fn shortcut() -> Option<PathBuf> {
        Some(
            PathBuf::from(std::env::var_os("APPDATA")?)
                .join("Microsoft/Windows/Start Menu/Programs/WiFiCam.lnk"),
        )
    }

    pub fn available() -> bool {
        shortcut().is_some_and(|s| !s.exists())
    }

    pub fn add() -> io::Result<()> {
        let path = shortcut().ok_or(io::ErrorKind::NotFound)?;
        let exe = std::env::current_exe()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        // отдельный поток, чтобы не менять режим COM в потоке окна
        std::thread::spawn(move || -> windows::core::Result<()> {
            // SAFETY: COM инициализирован в этом потоке; строки живут до конца вызовов.
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
                let result = (|| {
                    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                    link.SetPath(&HSTRING::from(exe.as_path()))?;
                    link.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(&exe)))?;
                    link.cast::<IPersistFile>()?.Save(&HSTRING::from(path.as_path()), true)
                })();
                CoUninitialize();
                result
            }
        })
        .join()
        .map_err(|_| io::Error::other("shortcut"))?
        .map_err(io::Error::other)
    }
}

#[cfg(target_os = "linux")]
pub(super) use platform::exec_quoted;
pub use platform::{add, available};

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn installs_into_prefix() {
        let dir = std::env::temp_dir().join(format!("wificam menu {}", std::process::id()));
        // второй раз — поверх существующих файлов
        for _ in 0..2 {
            super::platform::install(&dir).unwrap();
        }
        let entry = std::fs::read_to_string(dir.join("share/applications/wificam.desktop")).unwrap();
        assert!(entry.contains(&format!("Exec=\"{}\"\n", dir.join("bin/wificam").display())), "{entry}");
        assert!(dir.join("bin/wificam").metadata().unwrap().len() > 1_000_000);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
