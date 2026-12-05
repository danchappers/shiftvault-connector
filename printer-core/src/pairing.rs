//! Pairing / sync wire format shared by ShiftVault Desktop and ShiftVault Connector.
//!
//! The desktop sends the printer list (including access codes) to the connector over the home LAN.
//! The payload is AES-256-GCM encrypted with a key derived from either the one-time pairing code
//! (first pairing) or the long-lived sync token (later syncs), so nothing sensitive crosses the LAN in clear text.

use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Characters for pairing codes: no 0/O/1/I/L lookalikes.
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[derive(Serialize, Deserialize)]
pub struct Envelope {
    pub v: u8,
    pub nonce: String,
    pub data: String,
}

/// Printer entry as it travels from the desktop to the connector (secret included).
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncPrinter {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub secret: String,
}

#[derive(Serialize, Deserialize)]
pub struct SyncPayload {
    pub printers: Vec<SyncPrinter>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairReply {
    pub sync_token: String,
}

/// Normalise what a person typed: upper-case, drop dashes/spaces.
pub fn normalise_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

pub fn random_code() -> String {
    let mut rng = rand::thread_rng();
    let raw: String = (0..8).map(|_| CODE_ALPHABET[(rng.next_u32() as usize) % CODE_ALPHABET.len()] as char).collect();
    raw
}

pub fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// Stretch a code/token into a 256-bit key.
pub fn kdf(secret: &str) -> [u8; 32] {
    let mut h: [u8; 32] = Sha256::digest(format!("shiftvault-connector-v1|{secret}").as_bytes()).into();
    for _ in 0..150_000 {
        h = Sha256::digest(h).into();
    }
    h
}

/// Identifier for a sync token that is safe to send in clear text (the token itself is never sent).
pub fn token_id(token: &str) -> String {
    hex::encode(Sha256::digest(format!("shiftvault-connector-id|{token}").as_bytes()))
}

pub fn seal(key: &[u8; 32], plaintext: &[u8]) -> Result<Envelope, String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ct = cipher.encrypt(Nonce::from_slice(&nonce), plaintext).map_err(|_| "encrypt failed".to_string())?;
    let b64 = base64::engine::general_purpose::STANDARD;
    Ok(Envelope { v: 1, nonce: b64.encode(nonce), data: b64.encode(ct) })
}

pub fn open(key: &[u8; 32], env: &Envelope) -> Result<Vec<u8>, String> {
    if env.v != 1 {
        return Err("unsupported version".into());
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let nonce = b64.decode(&env.nonce).map_err(|_| "bad nonce".to_string())?;
    if nonce.len() != 12 {
        return Err("bad nonce".into());
    }
    let ct = b64.decode(&env.data).map_err(|_| "bad data".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    cipher.decrypt(Nonce::from_slice(&nonce), ct.as_ref()).map_err(|_| "wrong code".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_wrong_key() {
        let key = kdf("ABCD2345");
        let env = seal(&key, b"hello").unwrap();
        assert_eq!(open(&key, &env).unwrap(), b"hello");
        assert!(open(&kdf("ABCD2346"), &env).is_err());
    }

    #[test]
    fn codes() {
        assert_eq!(normalise_code("abcd-2345 "), "ABCD2345");
        let c = random_code();
        assert_eq!(c.len(), 8);
        assert!(c.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert_ne!(token_id("a"), token_id("b"));
    }
}
