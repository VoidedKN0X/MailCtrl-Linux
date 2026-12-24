// SPDX-License-Identifier: GPL-3.0-only
//! Your S/MIME certificates (with their private keys) and your contacts' certificates (SmimeStore.kt),
//! kept on the phone encrypted with the data key. Your private key is kept without the .p12 file's
//! password, so it can sign and decrypt without asking each time.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::crypto::smime_engine::{self as se, CertInfo, Identity};

use super::secret::SealedJson;

#[derive(Clone)]
pub struct StoredCert {
    pub info: CertInfo,
    pub cert: Vec<u8>,
    pub identity: Option<Identity>,
}

impl StoredCert {
    pub fn own(&self) -> bool {
        self.identity.is_some()
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Entry {
    /// PKCS#8 key (base64), for your own.
    #[serde(default)]
    key: Option<String>,
    /// DER certificates (base64), the certificate first.
    chain: Vec<String>,
}

static CERTS: Mutex<Option<Vec<StoredCert>>> = Mutex::new(None);

fn file() -> SealedJson {
    SealedJson::new("smime_certs")
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// None when the list is there but can't be read now: that's never taken for "no keys yet".
fn load_all() -> Option<Vec<StoredCert>> {
    use base64::Engine;
    let raw: Vec<Entry> = file().read().ok()?;
    let mut v: Vec<StoredCert> = raw
        .into_iter()
        .filter_map(|e| {
            let chain: Vec<Vec<u8>> = e.chain.iter().filter_map(|c| b64().decode(c).ok()).collect();
            let cert = chain.first()?.clone();
            let info = se::info(&cert).ok()?;
            let identity = e.key.and_then(|k| b64().decode(k).ok()).map(|key_der| Identity { key_der, chain: chain.clone() });
            Some(StoredCert { info, cert, identity })
        })
        .collect();
    v.sort_by(|a, b| (!a.own(), a.info.name.to_lowercase()).cmp(&(!b.own(), b.info.name.to_lowercase())));
    Some(v)
}

/// No certificates, for a test, without anything read from the disk.
#[cfg(test)]
pub fn none_for_test() {
    *CERTS.lock().unwrap() = Some(vec![]);
}

fn save_all(list: &[StoredCert]) -> bool {
    use base64::Engine;
    let raw: Vec<Entry> = list
        .iter()
        .map(|c| match &c.identity {
            Some(id) => Entry { key: Some(b64().encode(&id.key_der)), chain: id.chain.iter().map(|x| b64().encode(x)).collect() },
            None => Entry { key: None, chain: vec![b64().encode(&c.cert)] },
        })
        .collect();
    file().write(&raw)
}

pub fn certs() -> Vec<StoredCert> {
    let mut g = CERTS.lock().unwrap();
    if g.is_none() {
        *g = load_all();
    }
    g.clone().unwrap_or_default()
}

/// False when nothing was changed.
fn set(list: Vec<StoredCert>) -> bool {
    // (What can't be read now isn't replaced, also not when the key comes back this very moment.)
    let ok = load_all().is_some() && save_all(&list);
    if !ok {
        crate::events::emit(crate::events::Event::NotKept);
    }
    *CERTS.lock().unwrap() = None;
    crate::events::emit(crate::events::Event::Keys);
    ok
}

pub fn get(fp: &str) -> Option<StoredCert> {
    certs().into_iter().find(|c| c.info.fingerprint.eq_ignore_ascii_case(fp))
}

pub fn identities() -> Vec<Identity> {
    certs().into_iter().filter_map(|c| c.identity).collect()
}

/// Certificates for [email] that can be encrypted to right now, the one that lasts longest first.
pub fn for_email(email: &str) -> Vec<StoredCert> {
    let e = email.trim().to_lowercase();
    let now = crate::mail::now_ms();
    let mut v: Vec<StoredCert> = certs().into_iter().filter(|c| c.info.emails.contains(&e) && c.info.can_encrypt && !c.info.expired(now)).collect();
    v.sort_by(|a, b| b.info.not_after.cmp(&a.info.not_after));
    v
}

/// Adds (or replaces) your certificate with its private key.
pub fn import_own(id: Identity) -> Option<CertInfo> {
    let info = se::info(id.cert()).ok()?;
    let mut list = certs();
    list.retain(|c| c.info.fingerprint != info.fingerprint);
    list.push(StoredCert { info: info.clone(), cert: id.cert().to_vec(), identity: Some(id) });
    set(list).then_some(info)
}

/// Adds contacts' certificates. One that's already on the phone (yours included) is left as it is.
pub fn import_contacts(new: &[Vec<u8>]) -> Vec<CertInfo> {
    let mut list = certs();
    let mut added = vec![];
    for c in new {
        let Ok(info) = se::info(c) else { continue };
        if list.iter().any(|x| x.info.fingerprint == info.fingerprint) {
            continue;
        }
        list.push(StoredCert { info: info.clone(), cert: c.clone(), identity: None });
        added.push(info);
    }
    if set(list) { added } else { vec![] }
}

pub fn delete(fp: &str) {
    let mut list = certs();
    list.retain(|c| !c.info.fingerprint.eq_ignore_ascii_case(fp));
    set(list);
}
