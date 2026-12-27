//! Установка на телефон без кабеля: приложение раздаёт APK по Wi-Fi, адрес — в QR-коде.
//! Сервер работает, пока открыто окно с кодом, и отдаёт только этот файл.

use std::borrow::Cow;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const APK: &str = "WiFiCam-android.apk";

/// Файл встроен в готовые сборки.
#[cfg(embed_apk)]
pub fn load_apk() -> Option<Cow<'static, [u8]>> {
    Some(Cow::Borrowed(include_bytes!(env!("WIFICAM_APK_FILE"))))
}

/// При обычном `cargo build` — рядом с программой или в dist.
#[cfg(not(embed_apk))]
pub fn load_apk() -> Option<Cow<'static, [u8]>> {
    let exe = std::env::current_exe().ok()?;
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist");
    [exe.parent()?.join(APK), dist.join(APK)].iter().find_map(|p| std::fs::read(p).ok()).map(Cow::Owned)
}

pub struct Share {
    pub url: String,
    stop: Arc<AtomicBool>,
}

impl Share {
    pub fn start(apk: Cow<'static, [u8]>) -> io::Result<Self> {
        let ip = local_ip().ok_or_else(|| io::Error::from(io::ErrorKind::NetworkUnreachable))?;
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/WiFiCam.apk", SocketAddr::new(ip, listener.local_addr()?.port()));
        let stop = Arc::new(AtomicBool::new(false));
        let apk = Arc::new(apk);
        let stopped = stop.clone();
        std::thread::Builder::new().name("apk".into()).spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, from)) => {
                        let apk = apk.clone();
                        std::thread::spawn(move || match serve(stream, &apk) {
                            Ok(sent) => crate::log!("apk: {sent} bytes to {}", from.ip()),
                            Err(e) => crate::log!("apk: {}: {e}", from.ip()),
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        })?;
        Ok(Self { url, stop })
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve(stream: TcpStream, apk: &[u8]) -> io::Result<usize> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut request = BufReader::new((&stream).take(16 * 1024));
    let mut first = String::new();
    request.read_line(&mut first)?;
    let mut line = String::new();
    while request.read_line(&mut line)? > 2 {
        line.clear();
    }
    let mut words = first.split_whitespace();
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let mut out = &stream;
    if !matches!(method, "GET" | "HEAD") || path != "/WiFiCam.apk" {
        out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(0);
    }
    write!(
        out,
        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.android.package-archive\r\n\
         Content-Disposition: attachment; filename=\"WiFiCam.apk\"\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        apk.len()
    )?;
    if method == "HEAD" {
        return Ok(0);
    }
    out.write_all(apk)?;
    Ok(apk.len())
}

/// Адрес компьютера в домашней сети. Адреса VPN телефону недоступны.
fn local_ip() -> Option<IpAddr> {
    let private = |ip: &IpAddr| matches!(ip, IpAddr::V4(v4) if v4.is_private());
    // connect для UDP ничего не отправляет, только выбирает маршрут
    let routed = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| s.connect(("192.0.2.1", 9)).and_then(|()| s.local_addr()))
        .map(|a| a.ip())
        .ok()
        .filter(private);
    routed.or_else(|| if_addrs::get_if_addrs().ok()?.iter().map(|i| i.ip()).find(private))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_the_apk() {
        let body: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ask = |request: &str| {
            let mut c = TcpStream::connect(addr).unwrap();
            c.write_all(request.as_bytes()).unwrap();
            let (server, _) = listener.accept().unwrap();
            let apk = body.clone();
            let t = std::thread::spawn(move || serve(server, &apk));
            let mut answer = Vec::new();
            c.read_to_end(&mut answer).unwrap();
            t.join().unwrap().unwrap();
            answer
        };
        let got = ask("GET /WiFiCam.apk HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(got.starts_with(b"HTTP/1.1 200") && got.ends_with(&body));
        assert!(ask("HEAD /WiFiCam.apk HTTP/1.1\r\n\r\n").len() < 300);
        for bad in ["GET / HTTP/1.1\r\n\r\n", "GET /../../etc/passwd HTTP/1.1\r\n\r\n", "\r\n\r\n"] {
            assert!(ask(bad).starts_with(b"HTTP/1.1 404"), "{bad:?}");
        }
    }
}
