//! Второй запуск программы передаёт команду уже работающей и завершается.
//! Команды принимаются только с этого же компьютера.

use crate::engine::Action;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const REPLY: &str = "wificam";
const TIMEOUT: Duration = Duration::from_millis(500);

fn file() -> Option<PathBuf> {
    Some(crate::settings::state_dir()?.join("instance"))
}

fn encode(action: &Action) -> Option<String> {
    Some(match action {
        Action::Open => "open".into(),
        Action::Shutter => "shutter".into(),
        Action::Switch => "switch".into(),
        Action::Camera => "camera".into(),
        Action::Connect(address) => format!("connect {address}"),
        _ => return None,
    })
}

fn decode(line: &str) -> Option<Action> {
    Some(match line.trim().split_once(' ').unwrap_or((line.trim(), "")) {
        ("open", _) => Action::Open,
        ("shutter", _) => Action::Shutter,
        ("switch", _) => Action::Switch,
        ("camera", _) => Action::Camera,
        ("connect", a) => Action::Connect(a.into()),
        // только проверка, что программа работает
        ("ping", _) => return None,
        _ => return None,
    })
}

/// Передаёт команду работающей программе; `None` вместо команды — только проверить.
/// `false` — программа не запущена.
pub fn send(action: Option<&Action>) -> bool {
    file().is_some_and(|f| send_to(&f, action))
}

fn send_to(file: &Path, action: Option<&Action>) -> bool {
    let exchange = || -> Option<String> {
        let port: u16 = fs::read_to_string(file).ok()?.trim().parse().ok()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut s = TcpStream::connect_timeout(&addr, TIMEOUT).ok()?;
        s.set_read_timeout(Some(TIMEOUT)).ok()?;
        let line = action.map_or(Some("ping".into()), encode)?;
        s.write_all(format!("{line}\n").as_bytes()).ok()?;
        let mut reply = String::new();
        s.take(16).read_to_string(&mut reply).ok()?;
        Some(reply)
    };
    // порт мог достаться другой программе
    exchange().as_deref() == Some(REPLY)
}

pub fn listen(act: Arc<dyn Fn(Action) + Send + Sync>) {
    let result = file().ok_or(std::io::ErrorKind::NotFound.into()).and_then(|f| listen_at(&f, act));
    if let Err(e) = result {
        crate::log!("instance: {e}");
    }
}

fn listen_at(file: &Path, act: Arc<dyn Fn(Action) + Send + Sync>) -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(file, listener.local_addr()?.port().to_string())?;
    std::thread::Builder::new().name("instance".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(TIMEOUT));
            let mut line = String::new();
            if BufReader::new((&stream).take(100)).read_line(&mut line).is_ok() {
                let _ = (&stream).write_all(REPLY.as_bytes());
                if let Some(action) = decode(&line) {
                    act(action);
                }
            }
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn second_launch() {
        let file = std::env::temp_dir().join(format!("wificam-instance-{}", std::process::id()));
        assert!(!send_to(&file, None));
        let (tx, rx) = mpsc::channel();
        listen_at(&file, Arc::new(move |a| tx.send(a).unwrap())).unwrap();
        assert!(send_to(&file, None));
        for a in [
            Action::Open,
            Action::Shutter,
            Action::Switch,
            Action::Camera,
            Action::Connect("10.0.0.2:5".into()),
        ] {
            assert!(send_to(&file, Some(&a)));
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), a);
        }
        // чужая программа на том же порту
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        fs::write(&file, other.local_addr().unwrap().port().to_string()).unwrap();
        assert!(!send_to(&file, Some(&Action::Open)));
        fs::remove_file(file).unwrap();
    }
}
