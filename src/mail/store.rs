// SPDX-License-Identifier: GPL-3.0-only
//! Copies of messages kept on the phone (MessageStore.kt), so they open without asking the server, as
//! Thunderbird does. Kept whole, exactly as received, and encrypted (AES-256-GCM) with the data key; each
//! copy is bound to its account, folder and message number, so copies can't be swapped. Up to 300 MB in
//! all; the copies opened least recently go first. Only while "Keep messages on this phone" is on.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use sha2::Digest;

use crate::data::secret;

const LIMIT: i64 = 300 * 1024 * 1024;

static ENABLED: AtomicBool = AtomicBool::new(false);
static USED: AtomicI64 = AtomicI64::new(-1);

pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// At the start. Copies from before "Keep messages" was turned off go, unless it may only be off because the settings
/// couldn't be read.
pub fn start(on: bool) {
    if on || crate::intact::complete(&crate::data::prefs::path()) {
        set_enabled(on);
    }
}

/// "Keep messages on this phone": turning it off removes every copy at once.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
    if !on {
        let _ = std::fs::remove_dir_all(root());
        USED.store(0, Ordering::SeqCst);
    }
}

fn root() -> PathBuf {
    crate::data::data_dir().join("sealed").join("messages")
}

fn hash(s: &str) -> String {
    hex::encode(&sha2::Sha256::digest(s.as_bytes())[..12])
}

fn folder_dir(account: &str, folder: &str) -> PathBuf {
    root().join(hash(account)).join(hash(folder))
}

fn file(account: &str, folder: &str, uid: u32) -> PathBuf {
    folder_dir(account, folder).join(uid.to_string())
}

fn label(account: &str, folder: &str, uid: u32) -> String {
    format!("{account}\0{folder}\0{uid}")
}

pub fn has(account: &str, folder: &str, uid: u32) -> bool {
    file(account, folder, uid).exists()
}

/// The message as received, or None (a copy that can't be read is removed).
pub fn get(account: &str, folder: &str, uid: u32) -> Option<Vec<u8>> {
    let f = file(account, folder, uid);
    let bytes = std::fs::read(&f).ok()?;
    match secret::open(&label(account, folder, uid), &bytes) {
        Some(p) => {
            // Opened now: the last to go when room is needed.
            let _ = std::fs::File::options().append(true).open(&f).and_then(|h| h.set_modified(std::time::SystemTime::now()));
            Some(p)
        }
        None => {
            // (Without the key nothing is known about it.)
            if secret::data_key().is_some() {
                let _ = std::fs::remove_file(&f);
            }
            None
        }
    }
}

/// The message as received if it's on the phone and at most `max` bytes, to look something up in it:
/// that isn't opening it, so it stays as old as it was.
pub fn peek(account: &str, folder: &str, uid: u32, max: usize) -> Option<Vec<u8>> {
    let f = file(account, folder, uid);
    if std::fs::metadata(&f).ok()?.len() > max as u64 {
        return None;
    }
    secret::open(&label(account, folder, uid), &std::fs::read(&f).ok()?)
}

pub fn put(account: &str, folder: &str, uid: u32, raw: &[u8]) {
    if !enabled() {
        return;
    }
    let Some(sealed) = secret::seal(&label(account, folder, uid), raw) else { return };
    let f = file(account, folder, uid);
    crate::data::cache::unless_gone(account, || {
        if secret::write_atomic(&f, &sealed).is_ok() {
            let used = used() + sealed.len() as i64;
            USED.store(used, Ordering::SeqCst);
            if used > LIMIT {
                trim();
            }
        }
    });
}

pub fn remove(account: &str, folder: &str, uids: &[u32]) {
    for u in uids {
        let _ = std::fs::remove_file(file(account, folder, *u));
    }
    USED.store(-1, Ordering::SeqCst);
}

pub fn clear_folder(account: &str, folder: &str) {
    let _ = std::fs::remove_dir_all(folder_dir(account, folder));
    USED.store(-1, Ordering::SeqCst);
}

/// After [crate::data::cache::clear_account], which keeps copies from being added again.
pub fn clear_account(account: &str) {
    let _ = std::fs::remove_dir_all(root().join(hash(account)));
    USED.store(-1, Ordering::SeqCst);
}

fn all_files() -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut out = vec![];
    let Ok(accounts) = std::fs::read_dir(root()) else { return out };
    for a in accounts.flatten() {
        let Ok(folders) = std::fs::read_dir(a.path()) else { continue };
        for f in folders.flatten() {
            let Ok(files) = std::fs::read_dir(f.path()) else { continue };
            for m in files.flatten() {
                if let Ok(md) = m.metadata() {
                    out.push((m.path(), md.len(), md.modified().unwrap_or(std::time::UNIX_EPOCH)));
                }
            }
        }
    }
    out
}

fn used() -> i64 {
    let u = USED.load(Ordering::SeqCst);
    if u >= 0 {
        return u;
    }
    let total: i64 = all_files().iter().map(|(_, l, _)| *l as i64).sum();
    USED.store(total, Ordering::SeqCst);
    total
}

/// Removes the copies opened least recently until the total is well under the limit.
fn trim() {
    let mut files = all_files();
    files.sort_by_key(|(_, _, t)| *t);
    let mut total: i64 = files.iter().map(|(_, l, _)| *l as i64).sum();
    for (p, l, _) in files {
        if total <= LIMIT * 9 / 10 {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= l as i64;
        }
    }
    USED.store(total, Ordering::SeqCst);
}

// ------------------------------------------------------------------ attachment files

/// The folder for attachment files written to open or save them.
/// Attachment files opened in the last few minutes are kept when MailCtrl locks.
pub const KEEP_ATTACHMENTS_MS: u64 = 5 * 60_000;

pub fn attachments_root() -> PathBuf {
    crate::data::cache_dir().join("attachments")
}

/// Deletes attachment folders whose newest file is older than [keep_ms] (0: all of them).
pub fn prune_attachments(keep_ms: u64) {
    let Ok(rd) = std::fs::read_dir(attachments_root()) else { return };
    let now = std::time::SystemTime::now();
    for d in rd.flatten() {
        let newest = std::fs::read_dir(d.path())
            .ok()
            .map(|it| it.flatten().filter_map(|f| f.metadata().ok()?.modified().ok()).max())
            .flatten()
            .or_else(|| d.metadata().ok()?.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        let age = now.duration_since(newest).map(|x| x.as_millis() as u64).unwrap_or(0);
        if age >= keep_ms {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
}
