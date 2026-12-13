// SPDX-License-Identifier: GPL-3.0-only
//! Drafts (Drafts.kt): messages you started writing, kept on the phone until you send or delete them.
//! Each is encrypted with the data key; with the app lock on it's also sealed with the app PIN inside
//! that, so it can't be read while MailCtrl is locked.

use serde::{Deserialize, Serialize};

use crate::mail::Address;

use super::{lock, secret};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub id: String,
    pub account_id: String,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    /// The message this answers, so a reply sent later still threads.
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// The message answered, to mark it answered when this is sent.
    pub reply_folder: Option<String>,
    pub reply_uid: Option<u32>,
    pub encrypt: bool,
    pub sign: bool,
    /// Encrypt and sign with S/MIME instead of OpenPGP.
    pub smime: bool,
    /// The address it's sent from, when it isn't the account's own (one of its identities).
    pub from: Option<String>,
    pub updated: i64,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            id: crate::mail::mime::uuid_v4(),
            account_id: String::new(),
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: String::new(),
            body: String::new(),
            in_reply_to: None,
            references: None,
            reply_folder: None,
            reply_uid: None,
            encrypt: false,
            sign: false,
            smime: false,
            from: None,
            updated: crate::mail::now_ms(),
        }
    }
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.to.is_empty() && self.cc.is_empty() && self.bcc.is_empty() && self.subject.trim().is_empty() && self.body.trim().is_empty()
    }
}

fn dir() -> std::path::PathBuf {
    super::data_dir().join("sealed").join("drafts")
}

fn file(id: &str) -> std::path::PathBuf {
    let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(80).collect();
    dir().join(format!("{safe}.bin"))
}

const LABEL: &str = "mailctrl:draft";

/// The stored text of a draft: its JSON, or the JSON sealed with the vault ("vault1:...").
fn inner(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    String::from_utf8(secret::open(LABEL, &bytes)?).ok()
}

fn decode(stored: &str) -> Option<Draft> {
    let text = if lock::is_sealed(stored) { lock::open(stored)? } else { stored.to_string() };
    serde_json::from_str(&text).ok()
}

fn write_inner(id: &str, text: &str) -> bool {
    let Some(sealed) = secret::seal(LABEL, text.as_bytes()) else { return false };
    secret::write_atomic(&file(id), &sealed).is_ok()
}

/// The drafts that can be read now (all of them while unlocked), newest first.
pub fn all() -> Vec<Draft> {
    let Ok(rd) = std::fs::read_dir(dir()) else { return vec![] };
    let mut v: Vec<Draft> = rd.flatten().filter_map(|e| inner(&e.path())).filter_map(|s| decode(&s)).collect();
    v.sort_by(|a, b| b.updated.cmp(&a.updated));
    v
}

pub fn get(id: &str) -> Option<Draft> {
    inner(&file(id)).and_then(|s| decode(&s))
}

/// Saves [d] (an empty one is deleted). While locked with the app lock on it can't be sealed, and storing
/// it plainly would break the promise: then nothing is written.
pub fn save(d: &Draft) {
    if d.is_empty() {
        delete(&d.id);
        return;
    }
    let mut d = d.clone();
    d.updated = crate::mail::now_ms();
    let Ok(json) = serde_json::to_string(&d) else { return };
    let text = if !lock::enabled() {
        json
    } else if lock::is_open() {
        match lock::seal(&json) {
            Some(s) => s,
            None => return,
        }
    } else {
        return;
    };
    write_inner(&d.id, &text);
}

pub fn delete(id: &str) {
    let _ = std::fs::remove_file(file(id));
}

pub fn delete_for_account(account_id: &str) {
    for d in all() {
        if d.account_id == account_id {
            delete(&d.id);
        }
    }
}

pub fn count() -> usize {
    all().len()
}

fn rewrite(f: impl Fn(&str) -> Option<String>) {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        let path = e.path();
        let Some(stored) = inner(&path) else { continue };
        let Some(id) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
        if let Some(new) = f(&stored) {
            write_inner(&id, &new);
        }
    }
}

/// The app lock was turned on: seal every draft with the PIN.
pub fn reseal_all() {
    rewrite(|s| if lock::is_sealed(s) { None } else { lock::seal(s) });
}

/// The app lock is being turned off (the vault is still open): drafts keep only the data key.
pub fn unseal_all() {
    rewrite(|s| if lock::is_sealed(s) { lock::open(s) } else { None });
}

/// "Forgot PIN?": drafts sealed with the old PIN can't be opened any more.
pub fn drop_sealed() {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        match inner(&e.path()) {
            Some(s) if !lock::is_sealed(&s) => {}
            _ => {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}
