//! Настройка с правами root. Сначала спрашивает системное окно (polkit); если в системе
//! его нет, как в минимальных оконных менеджерах, пароль вводится в окне WiFiCam (sudo).

use super::{Outcome, Task};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use wificam_core::lang::Lang;

const SCRIPT: &str = include_str!("linux.sh");

pub fn run(task: Task, password: Option<String>, lang: Lang) -> Outcome {
    let verb = match task {
        Task::Camera => "camera",
        Task::RemoveCamera => "remove",
        Task::Decoder => "decoder",
    };
    let with_sudo = password.is_some();
    let result = match password {
        Some(p) => sudo(verb, p),
        None => Command::new("pkexec")
            .args(["--disable-internal-agent", "/bin/sh", "-c", SCRIPT, "wificam", verb])
            .stdin(Stdio::null())
            .output(),
    };
    let out = match result {
        Ok(out) => out,
        Err(_) if !with_sudo => return Outcome::NeedPassword { wrong: false },
        Err(e) => return Outcome::Failed(format!("sudo: {e}")),
    };
    let text = [&out.stdout[..], &out.stderr[..]].map(String::from_utf8_lossy).join("\n");
    crate::log!("setup {verb}: {}\n{}", out.status, text.trim());
    classify(&out, with_sudo, &text, lang)
}

/// Пароль передаётся только через stdin: в аргументах его увидели бы другие программы.
fn sudo(verb: &str, password: String) -> std::io::Result<Output> {
    let mut child = Command::new("sudo")
        .args(["-S", "-k", "-p", "", "/bin/sh", "-c", SCRIPT, "wificam", verb])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut line = password.into_bytes();
    line.push(b'\n');
    // sudo может не читать пароль (NOPASSWD) — тогда ошибка записи не важна
    let _ = child.stdin.take().expect("stdin is piped").write_all(&line);
    line.fill(0);
    child.wait_with_output()
}

fn classify(out: &Output, with_sudo: bool, text: &str, lang: Lang) -> Outcome {
    let message = match out.status.code() {
        Some(0) => return Outcome::Done,
        Some(126) if !with_sudo => return Outcome::Cancelled,
        Some(127) if !with_sudo => return Outcome::NeedPassword { wrong: false },
        Some(1) if with_sudo && (text.contains("incorrect password") || text.contains("no password was")) => {
            return Outcome::NeedPassword { wrong: true }
        }
        Some(1) if with_sudo && text.contains("sudoers") => lang.pick(
            "У этого пользователя нет прав администратора.",
            "This user is not allowed to act as administrator.",
        ),
        Some(10) => lang.pick(
            "Виртуальная камера v4l2loopback уже настроена другой программой (файл в /etc/modprobe.d). \
             WiFiCam не меняет чужие настройки.",
            "Another program has already configured the v4l2loopback camera (a file in /etc/modprobe.d). \
             WiFiCam does not change other programs' settings.",
        ),
        Some(11) => lang.pick(
            "Виртуальную камеру использует другая программа. Закройте её (Discord, браузер, OBS) и повторите.",
            "Another program is using the virtual camera. Close it (Discord, browser, OBS) and try again.",
        ),
        Some(12) => lang.pick(
            "Не удалось установить системный пакет. Проверьте интернет и обновления системы, затем повторите.",
            "Could not install a system package. Check the internet connection and system updates, then try again.",
        ),
        Some(13) => lang.pick(
            "Система не загрузила модуль камеры. Возможно, его блокирует Secure Boot.",
            "The system refused to load the camera module. Secure Boot may be blocking it.",
        ),
        Some(14) => lang.pick(
            "Автоматическая установка пакетов в этом дистрибутиве не поддерживается: нужен пакет v4l2loopback \
             (для камеры) или ffmpeg (для видео).",
            "Automatic package installation is not supported on this distribution: it needs the v4l2loopback \
             package (camera) or ffmpeg (video).",
        ),
        Some(15) => lang.pick(
            "Модуль камеры не подходит к запущенному ядру. Перезагрузите компьютер и повторите.",
            "The camera module does not match the running kernel. Restart the computer and try again.",
        ),
        _ => {
            let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
            return Outcome::Failed(format!("{}: {last}", lang.pick("Не удалось", "Failed")));
        }
    };
    Outcome::Failed(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn exit_codes() {
        let check = |code: i32, sudo: bool, text: &str| {
            let out = Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: vec![],
                stderr: vec![],
            };
            classify(&out, sudo, text, Lang::En)
        };
        assert_eq!(check(0, false, ""), Outcome::Done);
        assert_eq!(check(126, false, ""), Outcome::Cancelled);
        assert_eq!(check(127, false, "No authentication agent"), Outcome::NeedPassword { wrong: false });
        assert_eq!(
            check(1, true, "sudo: 1 incorrect password attempt"),
            Outcome::NeedPassword { wrong: true }
        );
        assert!(
            matches!(check(1, true, "ser is not in the sudoers file."), Outcome::Failed(m) if m.contains("admin"))
        );
        assert!(matches!(check(11, true, ""), Outcome::Failed(m) if m.contains("Discord")));
        assert!(matches!(check(99, true, "a\nlast\n"), Outcome::Failed(m) if m.ends_with("last")));
    }

    /// Настоящий sudo и настоящий скрипт, только в одноразовой виртуальной машине.
    fn password() -> Option<String> {
        Some(std::env::var("WIFICAM_TEST_PASSWORD").expect("только в виртуальной машине"))
    }

    #[test]
    #[ignore = "меняет систему: только в виртуальной машине"]
    fn live_vm_setup() {
        assert_eq!(run(Task::Camera, Some("wrong".into()), Lang::En), Outcome::NeedPassword { wrong: true });
        for _ in 0..2 {
            assert_eq!(run(Task::Camera, password(), Lang::En), Outcome::Done);
        }
    }

    #[test]
    #[ignore = "меняет систему: только в виртуальной машине"]
    fn live_vm_remove() {
        assert_eq!(run(Task::RemoveCamera, password(), Lang::En), Outcome::Done);
    }
}
