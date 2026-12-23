// SPDX-License-Identifier: GPL-3.0-only
//! Secrets (KeystoreCrypto.kt, DataKeyStore.kt, SealedFile.kt): the keyring (org.freedesktop.secrets
//! through oo7) stands in for Android's Keystore.
//!
//! - Account passwords are keyring items of their own.
//! - A random 256-bit **data key**, kept in the keyring, encrypts everything MailCtrl keeps in files
//!   (AES-256-GCM): the message lists' senders and subjects, copies of messages, drafts, waiting and snoozed
//!   messages, remembered addresses, OpenPGP keys and S/MIME certificates. Each file is bound to what it
//!   is (its label), so files can't be swapped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use rand::RngCore;


static DATA_KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);

pub fn attrs(kind: &str, id: &str) -> HashMap<&'static str, String> {
    let mut m = HashMap::from([("application", crate::app_id().to_string()), ("kind", kind.to_string())]);
    if !id.is_empty() {
        m.insert("id", id.to_string());
    }
    m
}

/// The keyring, unlocked; None when it can't be opened within 15 s (no Secret Service, an unlock
/// prompt nobody answers), so nothing waits on it for ever.
async fn keyring() -> Option<oo7::Keyring> {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let kr = oo7::Keyring::new().await.ok()?;
        let _ = kr.unlock().await;
        Some(kr)
    })
    .await
    .ok()
    .flatten()
}

pub async fn kr_get(kind: &str, id: &str) -> Option<Vec<u8>> {
    let kr = keyring().await?;
    let items = kr.search_items(&attrs(kind, id)).await.ok()?;
    Some(items.first()?.secret().await.ok()?.to_vec())
}

pub async fn kr_put(kind: &str, id: &str, label: &str, value: Vec<u8>) -> bool {
    let Some(kr) = keyring().await else { return false };
    kr.create_item(label, &attrs(kind, id), value, true).await.is_ok()
}

pub async fn kr_delete(kind: &str, id: &str) {
    if let Some(kr) = keyring().await {
        let _ = kr.delete(&attrs(kind, id)).await;
    }
}

/// Deletes every item of this [kind]. True when the keyring answered and has none left.
pub async fn kr_erase(kind: &str) -> bool {
    let Some(kr) = keyring().await else { return false };
    let _ = kr.delete(&attrs(kind, "")).await;
    kr.search_items(&attrs(kind, "")).await.is_ok_and(|l| l.is_empty())
}

enum Found {
    Key([u8; 32]),
    None,
    Error,
}

/// The data key as the keyring has it: Error when the keyring can't be reached, is locked, or the
/// item can't be read (then nothing may be replaced), None only when it answered and has none.
async fn fetch_data_key() -> Found {
    let Ok(kr) = oo7::Keyring::new().await else { return Found::Error };
    if kr.unlock().await.is_err() {
        return Found::Error;
    }
    let Ok(items) = kr.search_items(&attrs("data-key", "")).await else { return Found::Error };
    let Some(item) = items.first() else { return Found::None };
    match item.secret().await {
        Ok(s) => <[u8; 32]>::try_from(&s[..]).map(Found::Key).unwrap_or(Found::Error),
        Err(_) => Found::Error,
    }
}

/// Reads (or makes, the first time) the data key. Call once at start-up; until then nothing is written.
/// When the keyring can't be read, nothing is made or deleted: the sealed files are just unreadable for now.
pub async fn init() -> bool {
    if DATA_KEY.lock().unwrap().is_some() {
        return true;
    }
    match fetch_data_key().await {
        Found::Key(k) => {
            *DATA_KEY.lock().unwrap() = Some(k);
            return true;
        }
        Found::Error => return false,
        Found::None => {}
    }
    // No key yet: files made with an earlier one (if any) are unreadable, so they go.
    let mut k = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut k);
    if !kr_put("data-key", "", "MailCtrl data key", k.to_vec()).await {
        return false;
    }
    // Read back, so two processes starting at once agree on one key.
    let Found::Key(stored) = fetch_data_key().await else { return false };
    let _ = std::fs::remove_dir_all(crate::data::data_dir().join("sealed"));
    *DATA_KEY.lock().unwrap() = Some(stored);
    true
}

/// Tests against a real server never touch a keyring.
#[cfg(test)]
pub fn test_data_key() {
    *DATA_KEY.lock().unwrap() = Some([7; 32]);
}

pub fn data_key() -> Option<[u8; 32]> {
    *DATA_KEY.lock().unwrap()
}

/// AES-256-GCM with [label] as associated data: 12-byte nonce, then ciphertext and tag.
pub fn seal_with(key: &[u8; 32], label: &[u8], plain: &[u8]) -> Vec<u8> {
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).expect("key");
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    let nonce = aes_gcm::Nonce::from_slice(&iv);
    let mut out = iv.to_vec();
    out.extend(c.encrypt(nonce, Payload { msg: plain, aad: label }).expect("encrypt"));
    out
}

pub fn open_with(key: &[u8; 32], label: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 28 {
        return None;
    }
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).ok()?;
    let nonce = aes_gcm::Nonce::from_slice(&data[..12]);
    c.decrypt(nonce, Payload { msg: &data[12..], aad: label }).ok()
}

/// Seals with the data key; None when there is none.
pub fn seal(label: &str, plain: &[u8]) -> Option<Vec<u8>> {
    let k = data_key()?;
    Some(seal_with(&k, label.as_bytes(), plain))
}

pub fn open(label: &str, data: &[u8]) -> Option<Vec<u8>> {
    let k = data_key()?;
    open_with(&k, label.as_bytes(), data)
}

/// Writes [bytes] to [path] in one step (a temporary file, then renamed), readable by you only.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// A JSON value kept sealed in a file of its own (SealedJsonFile.kt).
pub struct SealedJson {
    pub path: PathBuf,
    pub label: String,
}

impl SealedJson {
    pub fn new(name: &str) -> Self {
        Self { path: crate::data::data_dir().join("sealed").join(format!("{name}.bin")), label: format!("mailctrl:{name}") }
    }

    /// The value, or the default when there's none. Err(()) when the file is there but can't be opened.
    pub fn read<T: serde::de::DeserializeOwned + Default>(&self) -> Result<T, ()> {
        let Ok(bytes) = std::fs::read(&self.path) else { return Ok(T::default()) };
        let plain = open(&self.label, &bytes).ok_or(())?;
        serde_json::from_slice(&plain).map_err(|_| ())
    }

    pub fn write<T: serde::Serialize>(&self, v: &T) -> bool {
        let Ok(json) = serde_json::to_vec(v) else { return false };
        let Some(sealed) = seal(&self.label, &json) else { return false };
        write_atomic(&self.path, &sealed).is_ok()
    }
}
