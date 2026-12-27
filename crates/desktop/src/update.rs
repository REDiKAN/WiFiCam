//! Проверка новых версий на GitHub. Ничего не скачивает: показывает ссылку.

use std::process::Command;
use std::sync::{Arc, Mutex};

pub const PROJECT: &str = "https://github.com/REDiKAN/WiFiCam";
const LATEST: &str = "https://api.github.com/repos/REDiKAN/WiFiCam/releases/latest";

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Unknown,
    Checking,
    UpToDate,
    Available {
        version: String,
        url: String,
    },
    Failed,
}

#[derive(Default)]
pub struct Updates(Arc<Mutex<State>>);

impl Updates {
    pub fn state(&self) -> State {
        self.0.lock().unwrap().clone()
    }

    pub fn check(&self, done: Arc<dyn Fn() + Send + Sync>) {
        let state = self.0.clone();
        if std::mem::replace(&mut *state.lock().unwrap(), State::Checking) == State::Checking {
            return;
        }
        std::thread::spawn(move || {
            let result = fetch().and_then(|json| parse(&json, env!("CARGO_PKG_VERSION")));
            crate::log!("update check: {result:?}");
            *state.lock().unwrap() = result.unwrap_or(State::Failed);
            done();
        });
    }
}

/// curl есть в Windows 10+ и почти в любом Linux; свой HTTPS ради одного запроса не нужен.
fn fetch() -> Result<Vec<u8>, String> {
    let agent = concat!("WiFiCam/", env!("CARGO_PKG_VERSION"));
    let mut c = Command::new("curl");
    c.args([
        "-fsSL",
        "--proto",
        "=https",
        "--max-time",
        "8",
        "--max-filesize",
        "1000000",
        "-A",
        agent,
        LATEST,
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let out = c.output().map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.trim().trim_start_matches(['v', 'V']).split(['.', '-', '+']).map(str::parse);
    let major = parts.next()?.ok()?;
    let mut rest = || parts.next().and_then(Result::ok).unwrap_or(0);
    Some([major, rest(), rest()])
}

fn parse(json: &[u8], current: &str) -> Result<State, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().ok_or("no tag_name")?;
    let latest = version(tag).ok_or_else(|| format!("bad version: {tag}"))?;
    if Some(latest) <= version(current) {
        return Ok(State::UpToDate);
    }
    // ссылка из ответа открывается в браузере, поэтому только на страницу проекта
    let url = v["html_url"].as_str().filter(|u| u.starts_with(&format!("{PROJECT}/")));
    let [a, b, c] = latest;
    Ok(State::Available {
        version: format!("{a}.{b}.{c}"),
        url: url.map_or_else(|| format!("{PROJECT}/releases"), str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        let check = |tag: &str, url: &str| {
            parse(format!(r#"{{"tag_name":"{tag}","html_url":"{url}"}}"#).as_bytes(), "2.0.0")
        };
        for old in ["v1.4.0", "2.0.0", "v2", "1.99"] {
            assert_eq!(check(old, ""), Ok(State::UpToDate), "{old}");
        }
        let url = format!("{PROJECT}/releases/tag/v2.0.10");
        assert_eq!(check("v2.0.10", &url), Ok(State::Available { version: "2.0.10".into(), url }));
        let Ok(State::Available { url, .. }) = check("3.0", "https://example.com/x") else { panic!() };
        assert_eq!(url, format!("{PROJECT}/releases"));
        assert!(check("latest", "").is_err() && parse(b"<html>", "2.0.0").is_err());
    }
}
