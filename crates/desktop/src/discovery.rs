//! Поиск телефонов: UDP-broadcast раз в 700 мс, устройства без ответа 4,5 с пропадают из списка.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use wificam_core::proto::{Offer, DISCOVERY_PORT, DISCOVER_REQUEST, VIDEO_PORT};

const QUERY_INTERVAL: Duration = Duration::from_millis(700);
const EXPIRY: Duration = Duration::from_millis(4500);

#[derive(Clone, Debug, PartialEq)]
pub struct Phone {
    pub id: String,
    pub name: String,
    pub addr: SocketAddr,
}

const MANUAL_PREFIX: &str = "manual:";

impl Phone {
    /// Телефон с адресом, заданным вручную.
    pub fn manual(addr: SocketAddr) -> Self {
        Self { id: format!("{MANUAL_PREFIX}{addr}"), name: addr.ip().to_string(), addr }
    }

    pub fn is_manual_id(id: &str) -> bool {
        id.starts_with(MANUAL_PREFIX)
    }
}

/// «192.168.1.50» или «192.168.1.50:45891».
pub fn parse_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    text.parse().ok().or_else(|| Some((text.parse::<IpAddr>().ok()?, VIDEO_PORT).into()))
}

type Seen = Arc<Mutex<HashMap<String, (Phone, Instant)>>>;

pub struct Discovery {
    seen: Seen,
    /// Телефон, заданный вручную, — всегда в списке.
    manual: Option<Phone>,
    stop: Arc<AtomicBool>,
}

impl Discovery {
    pub fn start(manual: Option<Phone>) -> Self {
        let seen = Seen::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (seen.clone(), stop.clone());
        thread::Builder::new()
            .name("discovery".into())
            .spawn(move || {
                while !st.load(Ordering::Relaxed) {
                    if let Err(e) = run(&s, &st) {
                        crate::log!("discovery: {e}");
                        thread::sleep(Duration::from_secs(1));
                    }
                }
            })
            .expect("spawn discovery thread");
        Self { seen, manual, stop }
    }

    pub fn set_manual(&mut self, phone: Phone) {
        self.manual = Some(phone);
    }

    /// Телефоны в сети, по алфавиту.
    pub fn phones(&self) -> Vec<Phone> {
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|_, (_, at)| at.elapsed() < EXPIRY);
        let mut list: Vec<Phone> = seen.values().map(|(p, _)| p.clone()).chain(self.manual.clone()).collect();
        list.sort_by_key(|p| (p.name.to_lowercase(), p.id.clone()));
        list
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run(seen: &Seen, stop: &AtomicBool) -> std::io::Result<()> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_broadcast(true)?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut buf = [0u8; 2048];
    let mut last_query: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        if last_query.is_none_or(|t| t.elapsed() >= QUERY_INTERVAL) {
            last_query = Some(Instant::now());
            for ip in broadcast_addresses() {
                // часть интерфейсов может не поддерживать broadcast
                let _ = sock.send_to(DISCOVER_REQUEST, (ip, DISCOVERY_PORT));
            }
        }
        // Таймаут и ICMP-ошибки от отдельных адресов не мешают продолжать поиск.
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let Some(phone) = parse_offer(&buf[..n], from.ip()) {
                seen.lock().unwrap().insert(phone.id.clone(), (phone, Instant::now()));
            }
        }
    }
    Ok(())
}

fn parse_offer(data: &[u8], from: IpAddr) -> Option<Phone> {
    let offer = Offer::parse(data)?;
    let or = |s: &str, fallback: String| if s.trim().is_empty() { fallback } else { s.trim().to_owned() };
    Some(Phone {
        id: or(&offer.id, from.to_string()),
        name: or(&offer.name, "Android".into()),
        addr: SocketAddr::new(from, offer.port),
    })
}

fn broadcast_addresses() -> Vec<Ipv4Addr> {
    let mut out = vec![Ipv4Addr::BROADCAST];
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        if iface.is_loopback() {
            continue;
        }
        if let if_addrs::IfAddr::V4(a) = iface.addr {
            let b = Ipv4Addr::from(u32::from(a.ip) | !u32::from(a.netmask));
            if b != a.ip && !out.contains(&b) {
                out.push(b);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_defaults() {
        let ip: IpAddr = "10.0.0.7".parse().unwrap();
        let p = parse_offer(br#"{"type":"offer","id":" ","name":""}"#, ip).unwrap();
        assert_eq!((p.id.as_str(), p.name.as_str(), p.addr.port()), ("10.0.0.7", "Android", 45891));
        assert!(parse_offer(b"junk", ip).is_none());
    }
}
