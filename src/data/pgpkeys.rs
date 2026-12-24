// SPDX-License-Identifier: GPL-3.0-only
//! Your OpenPGP keys and your contacts' public keys (PgpKeyStore.kt), kept on the phone encrypted with the
//! data key; secret keys are also still protected by their own passphrase inside that.

use std::sync::Mutex;

use crate::crypto::pgp_engine::{self as pe, Key, KeyInfo};

use super::secret::SealedJson;

#[derive(Clone)]
pub struct StoredKey {
    pub info: KeyInfo,
    pub key: Key,
}

static KEYS: Mutex<Option<Vec<StoredKey>>> = Mutex::new(None);

fn file() -> SealedJson {
    SealedJson::new("pgp_keys")
}

/// None when the list is there but can't be read now: that's never taken for "no keys yet".
fn load_all() -> Option<Vec<StoredKey>> {
    use base64::Engine;
    let raw: Vec<String> = file().read().ok()?;
    let mut v: Vec<StoredKey> = raw
        .iter()
        .filter_map(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .filter_map(|b| Key::from_bytes(&b).ok())
        .map(|k| StoredKey { info: pe::info(&k), key: k })
        .collect();
    v.sort_by(|a, b| (!a.info.secret, a.info.primary_user_id().to_lowercase()).cmp(&(!b.info.secret, b.info.primary_user_id().to_lowercase())));
    Some(v)
}

/// Held by a test that uses [only_for_test]: tests run at the same time.
#[cfg(test)]
pub static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Keys for a test, without anything on the disk.
#[cfg(test)]
pub fn only_for_test(list: Vec<Key>) {
    *KEYS.lock().unwrap() = Some(list.into_iter().map(|k| StoredKey { info: pe::info(&k), key: k }).collect());
}

fn save_all(list: &[StoredKey]) -> bool {
    use base64::Engine;
    let raw: Vec<String> = list.iter().map(|k| base64::engine::general_purpose::STANDARD.encode(k.key.to_bytes())).collect();
    file().write(&raw)
}

/// Every key, your own first.
pub fn keys() -> Vec<StoredKey> {
    let mut g = KEYS.lock().unwrap();
    if g.is_none() {
        *g = load_all();
    }
    g.clone().unwrap_or_default()
}

/// False when nothing was changed.
fn set(list: Vec<StoredKey>) -> bool {
    // (What can't be read now isn't replaced, also not when the key comes back this very moment.)
    let ok = load_all().is_some() && save_all(&list);
    if !ok {
        crate::events::emit(crate::events::Event::NotKept);
    }
    *KEYS.lock().unwrap() = None;
    crate::events::emit(crate::events::Event::Keys);
    ok
}

pub fn get(fp: &str) -> Option<StoredKey> {
    keys().into_iter().find(|k| k.info.fingerprint.eq_ignore_ascii_case(fp))
}

/// The key (yours or a contact's) that has [id] as its primary key or one of its subkeys.
pub fn by_key_id(id: u64) -> Option<Key> {
    keys().into_iter().find(|k| k.key.has_key_id(id)).map(|k| pe::public_of(&k.key))
}

pub fn secret_keys() -> Vec<StoredKey> {
    keys().into_iter().filter(|k| k.info.secret).collect()
}

/// Keys for [email] that can be encrypted to right now, newest first.
pub fn for_email(email: &str) -> Vec<StoredKey> {
    let e = email.trim().to_lowercase();
    let mut v: Vec<StoredKey> = keys().into_iter().filter(|k| k.info.emails().contains(&e) && pe::encryption_key_usable(&k.key)).collect();
    v.sort_by(|a, b| b.info.created.cmp(&a.info.created));
    v
}

/// Keys for [email], usable or not.
pub fn any_for_email(email: &str) -> Vec<StoredKey> {
    let e = email.trim().to_lowercase();
    keys().into_iter().filter(|k| k.info.emails().contains(&e)).collect()
}

/// Adds keys. A secret key replaces the public copy of itself; a public key is merged into the copy that's
/// there, and leaves your own secret keys alone.
pub fn import(new: Vec<Key>) -> Vec<KeyInfo> {
    let mut list = keys();
    let mut done = vec![];
    for k in new {
        let fp = k.fingerprint();
        let existing = list.iter().position(|x| x.info.fingerprint.eq_ignore_ascii_case(&fp));
        let result = match existing {
            _ if k.is_secret() => k,
            Some(i) if list[i].key.is_secret() => list[i].key.clone(),
            Some(i) => pe::merge(&list[i].key, &k),
            None => k,
        };
        let info = pe::info(&result);
        if let Some(i) = existing {
            list.remove(i);
        }
        list.push(StoredKey { info: info.clone(), key: result });
        done.push(info);
    }
    if set(list) { done } else { vec![] }
}

pub fn delete(fp: &str) {
    let mut list = keys();
    list.retain(|k| !k.info.fingerprint.eq_ignore_ascii_case(fp));
    set(list);
}
