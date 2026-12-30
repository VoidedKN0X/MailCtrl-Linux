// SPDX-License-Identifier: GPL-3.0-only
//! Drafts (Drafts.kt): messages you started writing, kept on the phone until you send or delete them.
//! Each is encrypted with the data key; with the app lock on it's also sealed with the app PIN inside
//! that, so it can't be read while MailCtrl is locked.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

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

pub(super) const LABEL: &str = "mailctrl:draft";

/// Drafts that couldn't be written (no key from the keyring, no room, or MailCtrl is locked): they stay here, listed
/// like the others, and it's tried again until it works. Held during every change, so that a draft that is thrown
/// away isn't written again after that.
static UNSAVED: LazyLock<Mutex<HashMap<String, Draft>>> = LazyLock::new(Default::default);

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
    super::intact::write(&file(id), &sealed).is_ok()
}

/// The drafts that can be read now (all of them while unlocked), newest first.
pub fn all() -> Vec<Draft> {
    let unsaved = UNSAVED.lock().unwrap();
    let stored = std::fs::read_dir(dir()).into_iter().flatten().flatten().filter_map(|e| inner(&e.path())).filter_map(|s| decode(&s));
    let mut v: Vec<Draft> = stored.filter(|d| !unsaved.contains_key(&d.id)).chain(unsaved.values().cloned()).collect();
    v.sort_by(|a, b| b.updated.cmp(&a.updated));
    v
}

pub fn get(id: &str) -> Option<Draft> {
    if let Some(d) = UNSAVED.lock().unwrap().get(id) {
        return Some(d.clone());
    }
    inner(&file(id)).and_then(|s| decode(&s))
}

/// Saves [d] (an empty one is deleted). False when it couldn't be written: it's then only there as long as MailCtrl
/// stays open, and it's tried again.
#[must_use]
pub fn save(d: &Draft) -> bool {
    if d.is_empty() {
        delete(&d.id);
        return true;
    }
    let mut d = d.clone();
    d.updated = crate::mail::now_ms();
    let mut unsaved = UNSAVED.lock().unwrap();
    if write(&d) {
        unsaved.remove(&d.id);
        return true;
    }
    let first = unsaved.is_empty();
    unsaved.insert(d.id.clone(), d);
    drop(unsaved);
    if first {
        keep_trying();
        crate::bg::hold_changed();
    }
    false
}

/// While locked with the app lock on it can't be sealed, and storing it plainly would break the promise: then
/// nothing is written.
fn write(d: &Draft) -> bool {
    let Ok(json) = serde_json::to_string(d) else { return false };
    let text = if !lock::seal_now() { Some(json) } else if lock::is_open() { lock::seal(&json) } else { None };
    text.is_some_and(|t| write_inner(&d.id, &t))
}

/// This draft is only there as long as MailCtrl stays open.
pub fn is_unsaved(id: &str) -> bool {
    UNSAVED.lock().unwrap().contains_key(id)
}

pub fn unsaved_ids() -> Vec<String> {
    UNSAVED.lock().unwrap().keys().cloned().collect()
}

/// Tries again to write what couldn't be written before. True when nothing is left.
pub fn retry() -> bool {
    let mut unsaved = UNSAVED.lock().unwrap();
    let before = unsaved.len();
    unsaved.retain(|_, d| !write(d));
    let left = unsaved.len();
    drop(unsaved);
    if left != before {
        crate::events::emit(crate::events::Event::Later);
        crate::bg::hold_changed();
    }
    left == 0
}

fn keep_trying() {
    std::thread::spawn(|| {
        let mut pause = 2;
        loop {
            std::thread::sleep(Duration::from_secs(pause));
            if retry() {
                break;
            }
            pause = (pause * 2).min(15);
        }
    });
}

pub fn delete(id: &str) {
    let mut unsaved = UNSAVED.lock().unwrap();
    unsaved.remove(id);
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

/// Drafts that can't be opened now though MailCtrl isn't locked.
pub fn unopened() -> usize {
    if lock::enabled() && !lock::is_open() {
        return 0;
    }
    let unsaved = unsaved_ids();
    let stored = std::fs::read_dir(dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "bin"));
    stored.filter(|p| !unsaved.iter().any(|id| file(id) == *p) && inner(p).and_then(|s| decode(&s)).is_none()).count()
}

/// False when one couldn't be written, or read for want of the data key.
fn rewrite(f: impl Fn(&str) -> Option<String>) -> bool {
    let _g = UNSAVED.lock().unwrap();
    let rd = match std::fs::read_dir(dir()) {
        Ok(rd) => rd,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut ok = secret::data_key().is_some();
    for e in rd.flatten() {
        let path = e.path();
        let Some(stored) = inner(&path) else {
            // It can't be read just now: what it is sealed with isn't known.
            ok &= std::fs::read(&path).is_ok();
            continue;
        };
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

/// Test hook: CTRL_TEST_GAP=30 goes on saving a draft for that many seconds from the PIN on that turns the lock off, and says
/// each time whether it is sealed.
#[cfg(feature = "testhooks")]
pub fn test_gap() {
    let Some(n) = std::env::var("CTRL_TEST_GAP").ok().and_then(|v| v.parse::<u32>().ok()) else { return };
    std::thread::spawn(move || {
        for i in 0..n * 2 {
            let d = Draft { id: "gap".into(), subject: format!("kept in the gap {i}"), ..Default::default() };
            let saved = save(&d);
            println!("TEST gap {i}: lock on {}, open {}, saved {saved}, draft sealed {:?}", lock::enabled(), lock::is_open(), inner(&file("gap")).map(|s| lock::is_sealed(&s)));
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A draft that can't be written is still there, and isn't written again once it's thrown away.
    #[test]
    fn a_draft_that_cannot_be_written_stays() {
        // (No data key in this test: nothing can be sealed.)
        if secret::data_key().is_some() {
            return;
        }
        let d = Draft { subject: "plan".into(), ..Default::default() };
        assert!(!save(&d));
        assert!(is_unsaved(&d.id) && all().iter().any(|x| x.id == d.id) && !retry());
        assert_eq!(get(&d.id).map(|x| x.subject).as_deref(), Some("plan"));
        assert!(!save(&Draft { subject: "plan 2".into(), ..d.clone() }));
        assert_eq!(all().iter().filter(|x| x.id == d.id).map(|x| x.subject.as_str()).collect::<Vec<_>>(), ["plan 2"]);
        delete(&d.id);
        assert!(!is_unsaved(&d.id) && get(&d.id).is_none());
        assert!(save(&Draft::default()), "an empty one needs nothing");
    }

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
