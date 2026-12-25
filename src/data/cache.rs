// SPDX-License-Identifier: GPL-3.0-only
//! The message lists and folders last seen on your servers (MailCache.kt), kept on the phone so MailCtrl
//! opens instantly and shows something without a connection. Only headers (sender, subject, date, flags):
//! the messages themselves come from the server (or the copies in [crate::mail::store]).
//!
//! Each folder's list is one file sealed with the data key (AES-256-GCM), bound to its account and folder.
//! Unlike on Android, where only senders and subjects are sealed in an SQLite database, the whole list is
//! sealed here: there's no database to query, so nothing has to stay readable. Without a data key the lists
//! are kept in memory only. This is only a cache: a file that can't be opened is dropped, and the next
//! refresh brings the list back from the server.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, RwLock};

use serde::{Deserialize, Serialize};
use sha2::Digest;

use super::secret;
use crate::mail::{FolderInfo, MessageHeader};

/// What the phone already has of a folder: the server's numbering of it, and the newest message numbers.
#[derive(Clone, Debug)]
pub struct KnownRange {
    pub uid_validity: u32,
    pub uids: Vec<u32>,
    /// The numbers of the older messages in the list, and how many messages the folder had in all when it
    /// was last brought up to date: together they tell whether older ones were removed.
    pub older: Vec<u32>,
    pub exists: u32,
}

/// A message's flags as the server has them now, and its size in bytes (-1 when not asked).
#[derive(Clone, Copy, Debug)]
pub struct FlagState {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub size: i64,
}

/// What changed in a folder since its list on the phone was last brought up to date.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct FolderSync {
    pub uid_validity: u32,
    /// Start the list over with [fresh] (the first time, or after the server renumbered its messages).
    pub reset: bool,
    pub fresh: Vec<MessageHeader>,
    pub flags: HashMap<u32, FlagState>,
    pub removed: Vec<u32>,
    pub has_more: bool,
    /// Messages in the folder now.
    pub exists: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct FolderList {
    validity: u32,
    #[serde(default)]
    exists: u32,
    /// Newest first (by uid).
    headers: Vec<MessageHeader>,
    /// The server refused a change that is in the list already: it's read again from the start, as what was taken out
    /// of its older part wouldn't come back otherwise.
    #[serde(default)]
    again: bool,
}

/// Lists that are there but couldn't be opened, and weren't read from the server since.
static CLOSED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn set_closed(k: &str, on: bool) {
    let mut g = CLOSED.lock().unwrap();
    let set = g.get_or_insert_with(HashSet::new);
    if on {
        set.insert(k.to_string());
    } else {
        set.remove(k);
    }
}

/// The list of this folder can't be opened right now.
pub fn is_closed(account: &str, folder: &str) -> bool {
    with_list(account, folder, |_| ());
    CLOSED.lock().unwrap().as_ref().is_some_and(|s| s.contains(&key(account, folder)))
}

static LISTS: Mutex<Option<HashMap<String, FolderList>>> = Mutex::new(None);
/// Lists that were looked for while the keyring hadn't given the key: what is on the phone still counts, and is read
/// as soon as the key is there.
static NO_KEY: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static FOLDERS: Mutex<Option<HashMap<String, Vec<FolderInfo>>>> = Mutex::new(None);

fn key(account: &str, folder: &str) -> String {
    format!("{account}\n{folder}")
}

fn hash(s: &str) -> String {
    hex::encode(&sha2::Sha256::digest(s.as_bytes())[..12])
}

#[cfg(test)]
pub fn account_dir(account: &str) -> String {
    hash(account)
}

fn list_path(account: &str, folder: &str) -> std::path::PathBuf {
    super::data_dir().join("sealed").join("lists").join(hash(account)).join(format!("{}.bin", hash(folder)))
}

/// What was kept can be read now (the keyring answered late): it's read again.
pub fn reload() {
    *LISTS.lock().unwrap() = None;
    *FOLDERS.lock().unwrap() = None;
}

fn label(account: &str, folder: &str) -> String {
    format!("mailctrl:list\0{account}\0{folder}")
}

fn with_list<T>(account: &str, folder: &str, f: impl FnOnce(&mut FolderList) -> T) -> T {
    let mut g = LISTS.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    let k = key(account, folder);
    let has_key = secret::data_key().is_some();
    if has_key && NO_KEY.lock().unwrap().as_mut().is_some_and(|s| s.remove(&k)) {
        map.remove(&k);
    }
    if !map.contains_key(&k) {
        let stored = std::fs::read(list_path(account, folder)).ok();
        let there = stored.is_some();
        let loaded = stored.and_then(|b| secret::open(&label(account, folder), &b)).and_then(|p| serde_json::from_slice::<FolderList>(&p).ok());
        set_closed(&k, there && loaded.is_none());
        if there && !has_key {
            NO_KEY.lock().unwrap().get_or_insert_with(HashSet::new).insert(k.clone());
        }
        map.insert(k.clone(), loaded.unwrap_or_default());
    }
    f(map.get_mut(&k).unwrap())
}

/// Accounts removed since the start (a number is never used again).
static GONE: RwLock<Vec<String>> = RwLock::new(vec![]);

/// Saves something of [account], unless it was removed: a refresh that was still running must not put its lists or
/// messages back on the phone. The removal waits for what is being saved now.
pub fn unless_gone(account: &str, save: impl FnOnce()) {
    let gone = GONE.read().unwrap();
    if !gone.iter().any(|a| a == account) {
        save();
    }
}

fn persist(account: &str, folder: &str, l: &FolderList) {
    let Ok(json) = serde_json::to_vec(l) else { return };
    if let Some(sealed) = secret::seal(&label(account, folder), &json) {
        unless_gone(account, || {
            let _ = secret::write_atomic(&list_path(account, folder), &sealed);
        });
    }
}

/// Changes a folder's list, saves it, and tells the screens.
fn change<T>(account: &str, folder: &str, f: impl FnOnce(&mut FolderList) -> T) -> T {
    let (out, copy) = with_list(account, folder, |l| {
        let out = f(l);
        l.headers.sort_by(|a, b| b.uid.cmp(&a.uid));
        l.headers.dedup_by(|a, b| a.uid == b.uid);
        (out, l.clone())
    });
    persist(account, folder, &copy);
    crate::events::emit(crate::events::Event::List { account: account.into(), folder: folder.into() });
    out
}

/// A folder's list, newest first.
pub fn messages(account: &str, folder: &str) -> Vec<MessageHeader> {
    with_list(account, folder, |l| l.headers.clone())
}

/// Unread messages, without what is snoozed on this phone: the number next to a list says what the list shows.
pub fn unread_shown(account: &str, folder: &str) -> usize {
    let hidden = super::later::hidden();
    with_list(account, folder, |l| l.headers.iter().filter(|h| !h.seen && !hidden.contains(&h.key())).count())
}

/// Every account's inbox together, newest first.
pub fn unified_inbox(accounts: &[String], limit: usize) -> Vec<MessageHeader> {
    let mut all: Vec<MessageHeader> = accounts.iter().flat_map(|a| messages(a, "INBOX")).collect();
    all.sort_by(|a, b| b.date.cmp(&a.date));
    all.truncate(limit);
    all
}

pub fn header(account: &str, folder: &str, uid: u32) -> Option<MessageHeader> {
    with_list(account, folder, |l| l.headers.iter().find(|h| h.uid == uid).cloned())
}

pub fn newest(account: &str, folder: &str, limit: usize, unread_only: bool) -> Vec<MessageHeader> {
    with_list(account, folder, |l| l.headers.iter().filter(|h| !unread_only || !h.seen).take(limit).cloned().collect())
}

pub fn oldest_uid(account: &str, folder: &str) -> Option<u32> {
    with_list(account, folder, |l| l.headers.last().map(|h| h.uid))
}

pub fn known(account: &str, folder: &str, limit: usize) -> Option<KnownRange> {
    with_list(account, folder, |l| {
        if l.headers.is_empty() || l.validity == 0 || l.again {
            None
        } else {
            Some(KnownRange { uid_validity: l.validity, uids: l.headers.iter().take(limit).map(|h| h.uid).collect(), older: l.headers.iter().skip(limit).map(|h| h.uid).collect(), exists: l.exists })
        }
    })
}

/// The server's numbering of a folder's messages (0: not known).
pub fn validity(account: &str, folder: &str) -> u32 {
    with_list(account, folder, |l| l.validity)
}

/// The next refresh reads this folder's list from the start.
pub fn start_over(account: &str, folder: &str) {
    change(account, folder, |l| l.again = true);
}

/// The folders of an account whose list has to be read from the start.
pub fn to_start_over(account: &str) -> Vec<String> {
    let start = format!("{account}\n");
    LISTS.lock().unwrap().iter().flatten().filter(|(_, l)| l.again).filter_map(|(k, _)| k.strip_prefix(&start).map(String::from)).collect()
}

/// Applies what changed on the server to a folder's list, all at once.
pub fn apply_sync(account: &str, folder: &str, s: &FolderSync) {
    // Another numbering: what was snoozed under the old numbers would hide other mail.
    let before = validity(account, folder);
    if before != 0 && before != s.uid_validity {
        super::later::forget_snoozed(|z| z.account_id == account && z.folder == folder);
    }
    change(account, folder, |l| {
        if s.reset {
            l.headers = s.fresh.clone();
        } else {
            let removed: std::collections::HashSet<u32> = s.removed.iter().copied().collect();
            l.headers.retain(|h| !removed.contains(&h.uid));
            for h in l.headers.iter_mut() {
                if let Some(f) = s.flags.get(&h.uid) {
                    h.seen = f.seen;
                    h.flagged = f.flagged;
                    h.answered = f.answered;
                    if f.size >= 0 {
                        h.size = f.size;
                    }
                }
            }
            for h in &s.fresh {
                l.headers.retain(|x| x.uid != h.uid);
                l.headers.push(h.clone());
            }
        }
        l.validity = s.uid_validity;
        l.exists = s.exists;
        l.again &= !s.reset;
    });
    set_closed(&key(account, folder), false);
}

/// Older messages ("Load more") or new ones a check found, added to what's cached.
pub fn put_older(headers: &[MessageHeader]) {
    let mut by: HashMap<(String, String), Vec<MessageHeader>> = HashMap::new();
    for h in headers {
        by.entry((h.account_id.clone(), h.folder.clone())).or_default().push(h.clone());
    }
    for ((a, f), hs) in by {
        change(&a, &f, |l| {
            for h in hs {
                l.headers.retain(|x| x.uid != h.uid);
                l.headers.push(h);
            }
        });
    }
}

/// Shows a change straight away, before the server has answered.
pub fn set_flags(account: &str, folder: &str, uids: &[u32], seen: Option<bool>, flagged: Option<bool>, answered: Option<bool>) {
    change(account, folder, |l| {
        for h in l.headers.iter_mut().filter(|h| uids.contains(&h.uid)) {
            if let Some(v) = seen {
                h.seen = v;
            }
            if let Some(v) = flagged {
                h.flagged = v;
            }
            if let Some(v) = answered {
                h.answered = v;
            }
        }
    });
}

pub fn mark_folder_read(account: &str, folder: &str) {
    change(account, folder, |l| l.headers.iter_mut().for_each(|h| h.seen = true));
}

pub fn remove(account: &str, folder: &str, uids: &[u32]) {
    change(account, folder, |l| l.headers.retain(|h| !uids.contains(&h.uid)));
}

pub fn clear_folder(account: &str, folder: &str) {
    change(account, folder, |l| {
        l.headers.clear();
        l.validity = 0;
    });
}

/// The real subject of an encrypted message, known once it was decrypted.
pub fn reveal_subject(account: &str, folder: &str, uid: u32, subject: &str) {
    change(account, folder, |l| {
        if let Some(h) = l.headers.iter_mut().find(|h| h.uid == uid) {
            h.subject = subject.to_string();
        }
    });
}

// ------------------------------------------------------------------ folders

fn folders_path(account: &str) -> std::path::PathBuf {
    super::data_dir().join("sealed").join("lists").join(hash(account)).join("folders.bin")
}

pub fn folders(account: &str) -> Vec<FolderInfo> {
    let mut g = FOLDERS.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    if let Some(v) = map.get(account) {
        return v.clone();
    }
    let v: Vec<FolderInfo> = std::fs::read(folders_path(account))
        .ok()
        .and_then(|b| secret::open(&format!("mailctrl:folders\0{account}"), &b))
        .and_then(|p| serde_json::from_slice(&p).ok())
        .unwrap_or_default();
    map.insert(account.to_string(), v.clone());
    v
}

pub fn put_folders(account: &str, list: &[FolderInfo]) {
    FOLDERS.lock().unwrap().get_or_insert_with(HashMap::new).insert(account.to_string(), list.to_vec());
    if let Ok(json) = serde_json::to_vec(list) {
        if let Some(s) = secret::seal(&format!("mailctrl:folders\0{account}"), &json) {
            unless_gone(account, || {
                let _ = secret::write_atomic(&folders_path(account), &s);
            });
        }
    }
    crate::events::emit(crate::events::Event::Folders { account: account.into() });
}

/// Unread messages in every account's inbox, as the lists show them.
pub fn inbox_unread_by_account() -> HashMap<String, usize> {
    crate::data::accounts::all().into_iter().map(|a| (a.id.clone(), unread_shown(&a.id, "INBOX"))).collect()
}

/// Removes what is kept of an account's lists, and keeps more of it from being saved, also of its messages.
pub fn clear_account(account: &str) {
    GONE.write().unwrap().push(account.to_string());
    if let Some(m) = LISTS.lock().unwrap().as_mut() {
        m.retain(|k, _| !k.starts_with(&format!("{account}\n")));
    }
    if let Some(m) = FOLDERS.lock().unwrap().as_mut() {
        m.remove(account);
    }
    let _ = std::fs::remove_dir_all(super::data_dir().join("sealed").join("lists").join(hash(account)));
    crate::events::emit(crate::events::Event::Folders { account: account.into() });
}
