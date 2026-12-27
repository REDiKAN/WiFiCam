//! Запуск при входе в систему, сразу в трей.

use std::io;

#[cfg(target_os = "linux")]
pub fn set(on: bool) -> io::Result<()> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config")))
        .ok_or(io::ErrorKind::NotFound)?;
    set_in(&config.join("autostart"), on)
}

#[cfg(target_os = "linux")]
fn set_in(dir: &std::path::Path, on: bool) -> io::Result<()> {
    let file = dir.join("wificam.desktop");
    if on {
        std::fs::create_dir_all(dir)?;
        let exe = super::menu::exec_quoted(&std::env::current_exe()?);
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=WiFiCam\nExec={exe} --minimized\nIcon=camera-web\n"
        );
        return std::fs::write(file, entry);
    }
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(windows)]
pub fn set(on: bool) -> io::Result<()> {
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::*;
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    // SAFETY: буфер с командой живёт до конца вызова, его длина указана в байтах.
    let result = unsafe {
        if on {
            let command = format!("\"{}\" --minimized", std::env::current_exe()?.display());
            let command = HSTRING::from(command);
            let bytes = (command.len() + 1) * 2;
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                w!("WiFiCam"),
                REG_SZ.0,
                Some(command.as_ptr().cast()),
                bytes as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("WiFiCam"))
        }
    };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    result.ok().map_err(io::Error::other)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn writes_and_removes_entry() {
        let dir = std::env::temp_dir().join(format!("wificam autostart {}", std::process::id()));
        super::set_in(&dir, false).unwrap();
        super::set_in(&dir, true).unwrap();
        let text = std::fs::read_to_string(dir.join("wificam.desktop")).unwrap();
        assert!(text.contains("\" --minimized\n"), "{text}");
        super::set_in(&dir, false).unwrap();
        assert!(!dir.join("wificam.desktop").exists());
        std::fs::remove_dir(dir).unwrap();
    }
}
