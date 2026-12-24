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
    /// What was typed as recipients, for a field that isn't all addresses (yet).
    pub to_text: Option<String>,
    pub cc_text: Option<String>,
    pub bcc_text: Option<String>,
    /// Its attachments: files copied into [super::draft_files], and those of the message it forwards (still on
    /// the server).
    pub files: Vec<super::draft_files::DraftFile>,
    /// [files] says what it had; a message put away by an earlier version didn't keep that.
    pub files_kept: bool,
    pub forwarded: Vec<crate::mail::Attachment>,
    pub forward_folder: Option<String>,
    pub forward_uid: Option<u32>,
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
            to_text: None,
            cc_text: None,
            bcc_text: None,
            files: vec![],
            files_kept: false,
            forwarded: vec![],
            forward_folder: None,
            forward_uid: None,
        }
    }
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.to.is_empty() && self.cc.is_empty() && self.bcc.is_empty() && self.subject.trim().is_empty() && self.body.trim().is_empty()
            && [&self.to_text, &self.cc_text, &self.bcc_text].iter().all(|x| x.as_deref().unwrap_or_default().trim().is_empty())
            && self.files.is_empty() && self.forwarded.is_empty()
    }
}

pub fn dir() -> std::path::PathBuf {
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

/// Whether there is one, also when it can't be read now.
pub fn exists(id: &str) -> bool {
    file(id).is_file()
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
    if !write_inner(&d.id, &text) {
        crate::events::emit(crate::events::Event::NotKept);
    }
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

/// False when one couldn't be written, or read for want of the data key.
fn rewrite(f: impl Fn(&str) -> Option<String>) -> bool {
    let Ok(rd) = std::fs::read_dir(dir()) else { return true };
    let mut ok = secret::data_key().is_some();
    for e in rd.flatten() {
        let path = e.path();
        let Some(stored) = inner(&path) else { continue };
        let Some(id) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
        if let Some(new) = f(&stored) {
            ok &= write_inner(&id, &new);
        }
    }
    ok
}

/// The app lock was turned on: seal every draft with the PIN.
pub fn reseal_all() {
    rewrite(|s| if lock::is_sealed(s) { None } else { lock::seal(s) });
}

/// The app lock is being turned off (the vault is still open): drafts keep only the data key.
/// False when one may still be sealed.
pub fn unseal_all() -> bool {
    rewrite(|s| if lock::is_sealed(s) { lock::open(s) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_keeps_its_attachments_and_what_was_typed() {
        let file = super::super::draft_files::DraftFile { id: "d_1".into(), key: "k".into(), name: "plan.pdf".into(), size: 5 };
        assert!(!Draft { files: vec![file.clone()], ..Default::default() }.is_empty());
        assert!(!Draft { to_text: Some("alice@".into()), ..Default::default() }.is_empty());
        assert!(Draft { to_text: Some(" ".into()), ..Default::default() }.is_empty());
        let old = crate::mail::Attachment { path: "2".into(), name: "old.pdf".into(), mime_type: "application/pdf".into(), size: 5, content_id: None, is_inline: false };
        let d = Draft { files: vec![file], forwarded: vec![old], forward_folder: Some("INBOX".into()), forward_uid: Some(7), ..Default::default() };
        assert_eq!(d, serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap());
        // One of an earlier version has none.
        assert!(serde_json::from_str::<Draft>(r#"{"id":"d","subject":"x"}"#).unwrap().files.is_empty());
    }
}
