//! Шифрование соединения: AES-256-GCM, как в версиях 1.6–1.7.
//!
//! Ключи даёт либо сопряжение (`pairing`), либо пароль — у версий 1.6–1.7, которые сопряжения не знают.
//! Шифруется содержимое каждого сообщения: nonce — номер сообщения, у каждого направления свой ключ;
//! тип сообщения открыт, но подделать его нельзя.

use crate::proto::{read_message, write_message};
use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use base64::prelude::{Engine, BASE64_STANDARD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::io::{self, Read, Write};

pub type Key = [u8; 32];

const TAG_LEN: usize = 16;
const NONCE_LEN: usize = 16;
const ITERATIONS: u32 = 150_000;
/// Сколько итераций телефон согласен посчитать.
const ITERATIONS_RANGE: std::ops::RangeInclusive<u32> = 10_000..=1_000_000;
/// Короче не даёт задать версия 1.6–1.7 для ПК.
pub const MIN_PASSWORD: usize = 4;

/// Одно направление соединения.
pub struct Cipher {
    aead: Aes256Gcm,
    number: u64,
}

impl Cipher {
    pub fn new(key: &Key) -> Self {
        Self { aead: Aes256Gcm::new(key.into()), number: 0 }
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&self.number.to_be_bytes());
        self.number += 1;
        nonce
    }

    fn seal(&mut self, kind: u8, parts: &[&[u8]]) -> io::Result<(Vec<u8>, [u8; TAG_LEN])> {
        let mut data = parts.concat();
        let nonce = self.nonce();
        let tag = self
            .aead
            .encrypt_inout_detached(&Nonce::from(nonce), &[kind], data.as_mut_slice().into())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok((data, tag.into()))
    }

    pub fn open(&mut self, kind: u8, mut data: Vec<u8>) -> io::Result<Vec<u8>> {
        let nonce = self.nonce();
        let split = data.len().checked_sub(TAG_LEN).ok_or_else(forged)?;
        let tag: [u8; TAG_LEN] = data[split..].try_into().unwrap();
        data.truncate(split);
        self.aead
            .decrypt_inout_detached(&Nonce::from(nonce), &[kind], data.as_mut_slice().into(), &Tag::from(tag))
            .map_err(|_| forged())?;
        Ok(data)
    }
}

/// Сообщение подделано, повреждено или зашифровано другим ключом.
fn forged() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "message authentication failed")
}

/// Шифры обоих направлений глазами одной из сторон.
pub struct Ciphers {
    pub send: Cipher,
    pub receive: Cipher,
}

/// Записывает сообщение, зашифровав его, если есть чем.
pub fn write(w: &mut impl Write, cipher: Option<&mut Cipher>, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let Some(cipher) = cipher else { return write_message(w, kind, parts) };
    let (data, tag) = cipher.seal(kind, parts)?;
    write_message(w, kind, &[&data, &tag])
}

/// Читает сообщение; при наличии шифра незашифрованное — ошибка.
pub fn read(r: &mut impl Read, cipher: Option<&mut Cipher>, max_len: usize) -> io::Result<(u8, Vec<u8>)> {
    let (kind, payload) = read_message(r, max_len)?;
    match cipher {
        Some(c) => Ok((kind, c.open(kind, payload)?)),
        None => Ok((kind, payload)),
    }
}

// ---------------------------------------------------------------- пароль версий 1.6–1.7

#[derive(Serialize, Deserialize)]
struct Init {
    v: u32,
    kdf: String,
    iter: u32,
    salt: String,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
struct Challenge {
    nonce: String,
    proof: String,
}

#[derive(Serialize, Deserialize)]
struct Finish {
    proof: String,
}

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("plain data")
}

fn mac(key: &Key, parts: &[&[u8]]) -> Hmac<Sha256> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length is valid");
    parts.iter().for_each(|p| mac.update(p));
    mac
}

/// Всё, из чего складываются доказательства и ключи.
struct Secret {
    master: Key,
    salt: Vec<u8>,
    client: Vec<u8>,
    server: Vec<u8>,
}

impl Secret {
    fn proof(&self, role: &str) -> Hmac<Sha256> {
        mac(&self.master, &[role.as_bytes(), &self.salt, &self.client, &self.server])
    }

    fn proof_text(&self, role: &str) -> String {
        BASE64_STANDARD.encode(self.proof(role).finalize().into_bytes())
    }

    fn verify(&self, role: &str, proof: &str) -> bool {
        BASE64_STANDARD.decode(proof).is_ok_and(|p| self.proof(role).verify_slice(&p).is_ok())
    }

    fn cipher(&self, direction: &str) -> Cipher {
        Cipher::new(&mac(&self.master, &[direction.as_bytes()]).finalize().into_bytes().into())
    }
}

fn master(password: &str, salt: &[u8], iterations: u32) -> Key {
    pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password.trim().as_bytes(), salt, iterations)
}

fn random() -> [u8; NONCE_LEN] {
    let mut out = [0; NONCE_LEN];
    getrandom::fill(&mut out).expect("system random generator");
    out
}

/// Сторона ПК.
pub struct PasswordClient {
    password: String,
    salt: [u8; NONCE_LEN],
    nonce: [u8; NONCE_LEN],
}

impl PasswordClient {
    pub fn new(password: &str) -> Self {
        Self { password: password.into(), salt: random(), nonce: random() }
    }

    /// Содержимое AUTH_INIT.
    pub fn init(&self) -> Vec<u8> {
        json(&Init {
            v: 1,
            kdf: "pbkdf2-sha256".into(),
            iter: ITERATIONS,
            salt: BASE64_STANDARD.encode(self.salt),
            nonce: BASE64_STANDARD.encode(self.nonce),
        })
    }

    /// По AUTH_CHALLENGE — содержимое AUTH_FINISH и шифры; `None` — у телефона другой пароль.
    pub fn finish(self, challenge: &[u8]) -> io::Result<Option<(Vec<u8>, Ciphers)>> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "bad AUTH_CHALLENGE");
        let c: Challenge = serde_json::from_slice(challenge)?;
        let server = BASE64_STANDARD.decode(&c.nonce).map_err(|_| invalid())?;
        if server.len() != NONCE_LEN {
            return Err(invalid());
        }
        let master = master(&self.password, &self.salt, ITERATIONS);
        let s = Secret { master, salt: self.salt.into(), client: self.nonce.into(), server };
        if !s.verify("server", &c.proof) {
            return Ok(None);
        }
        let ciphers = Ciphers { send: s.cipher("client-to-server"), receive: s.cipher("server-to-client") };
        Ok(Some((json(&Finish { proof: s.proof_text("client") }), ciphers)))
    }
}

/// Сторона телефона.
pub struct PasswordServer(Secret);

impl PasswordServer {
    /// По AUTH_INIT; `None` — параметры не годятся.
    pub fn new(password: &str, init: &[u8]) -> Option<Self> {
        let i: Init = serde_json::from_slice(init).ok()?;
        let (salt, client) = (BASE64_STANDARD.decode(&i.salt).ok()?, BASE64_STANDARD.decode(&i.nonce).ok()?);
        if !ITERATIONS_RANGE.contains(&i.iter) || salt.len() < 8 || client.len() < 8 {
            return None;
        }
        Some(Self(Secret { master: master(password, &salt, i.iter), salt, client, server: random().into() }))
    }

    /// Содержимое AUTH_CHALLENGE.
    pub fn challenge(&self) -> Vec<u8> {
        json(&Challenge { nonce: BASE64_STANDARD.encode(&self.0.server), proof: self.0.proof_text("server") })
    }

    /// По AUTH_FINISH; `None` — ПК не знает пароля.
    pub fn finish(self, finish: &[u8]) -> Option<Ciphers> {
        let f: Finish = serde_json::from_slice(finish).ok()?;
        let s = &self.0;
        s.verify("client", &f.proof)
            .then(|| Ciphers { send: s.cipher("server-to-client"), receive: s.cipher("client-to-server") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let pair = || (Cipher::new(&[7; 32]), Cipher::new(&[7; 32]));
        let (mut a, mut b) = pair();
        let mut wire = Vec::new();
        for text in ["one", "", "three"] {
            write(
                &mut wire,
                Some(&mut a),
                0x10,
                &[&text.as_bytes()[..text.len() / 2], &text.as_bytes()[text.len() / 2..]],
            )
            .unwrap();
        }
        assert!(!wire.windows(3).any(|w| w == b"one"));
        let mut r = &wire[..];
        for text in ["one", "", "three"] {
            assert_eq!(read(&mut r, Some(&mut b), 100).unwrap(), (0x10, text.into()));
        }

        // повтор, пропуск, другой тип, изменённое и открытое содержимое
        let sealed = |kind, number| {
            let mut c = Cipher { number, ..pair().0 };
            let (mut data, tag) = c.seal(kind, &[b"data"]).unwrap();
            data.extend(tag);
            data
        };
        let open = |number, kind, data| Cipher { number, ..pair().1 }.open(kind, data).is_ok();
        assert!(open(1, 2, sealed(2, 1)));
        assert!(!open(2, 2, sealed(2, 1)) && !open(1, 2, sealed(2, 2)) && !open(1, 3, sealed(2, 1)));
        let mut bad = sealed(2, 1);
        bad[0] ^= 1;
        assert!(
            !open(1, 2, bad) && !open(1, 2, b"{\"cmd\":\"reset_focus\"}".to_vec()) && !open(1, 2, vec![1])
        );
    }

    #[test]
    fn password() {
        let talk = |pc: &str, phone: &str| {
            let client = PasswordClient::new(pc);
            let server = PasswordServer::new(phone, &client.init()).unwrap();
            let (finish, a) = client.finish(&server.challenge()).unwrap()?;
            Some((a, server.finish(&finish).unwrap()))
        };
        let (mut pc, mut phone) = talk("пароль ", "пароль").unwrap();
        let mut wire = Vec::new();
        write(&mut wire, Some(&mut pc.send), 1, &[b"hello"]).unwrap();
        assert_eq!(read(&mut &wire[..], Some(&mut phone.receive), 100).unwrap().1, b"hello");
        // своё сообщение, отражённое обратно, не проходит
        assert!(read(&mut &wire[..], Some(&mut pc.receive), 100).is_err());
        assert!(talk("one", "two").is_none());

        let server = PasswordServer::new("x", &PasswordClient::new("x").init()).unwrap();
        assert!(server.finish(br#"{"proof":"AAAA"}"#).is_none());
        let weak = br#"{"v":1,"kdf":"","iter":1,"salt":"AAAAAAAAAAAAAAAAAAAAAA==","nonce":"AAAAAAAAAAAAAAAAAAAAAA=="}"#;
        assert!(PasswordServer::new("x", weak).is_none() && PasswordServer::new("x", b"{}").is_none());
    }

    /// Значения посчитаны на Python (hashlib, hmac, cryptography) по формулам версий 1.6–1.7.
    #[test]
    fn matches_version_1_7() {
        let s = Secret {
            master: master("secret", &[1; 16], 10_000),
            salt: vec![1; 16],
            client: vec![2; 16],
            server: vec![3; 16],
        };
        let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(&s.proof("server").finalize().into_bytes()),
            "e68953a2a6abb39e643a335280bbbb0f07e13cfe85fad0d2b35e933cc1283bf1"
        );
        let mut c = s.cipher("client-to-server");
        c.number = 1;
        let (data, tag) = c.seal(0x02, &[b"{}"]).unwrap();
        assert_eq!(hex(&data) + &hex(&tag), "dca583d8e121ddd0add8a14008d7d3339d3e");
    }
}
