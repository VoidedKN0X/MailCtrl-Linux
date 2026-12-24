// SPDX-License-Identifier: GPL-3.0-only
//! What you did to mail without a connection: kept sealed on the phone, and done on the server as soon as it can be
//! reached, before a list is brought up to date. Every one of these can be done twice without harm (message
//! numbers are never used again), so one whose answer never came is simply done again.

use std::collections::HashSet;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::secret::SealedJson;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum What {
    Flag { flag: String, on: bool },
    Move { target: String },
    /// To Trash, or for good when it's there already.
    Delete,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub account: String,
    pub folder: String,
    /// The folder's numbering the numbers belong to. Renumbered since: they mean other messages now.
    pub validity: u32,
    pub uids: Vec<u32>,
    pub what: What,
}

static LOCK: Mutex<()> = Mutex::new(());
/// Changes kept at most; without a connection for that long, the oldest are forgotten.
const MAX: usize = 1000;

fn file() -> SealedJson {
    SealedJson::new("pending")
}

pub fn all() -> Vec<Change> {
    file().read().unwrap_or_default()
}

pub fn of(account: &str) -> Vec<Change> {
    // Most of the time there is no file at all.
    all().into_iter().filter(|c| c.account == account).collect()
}

/// Keeps [c] for later. False when that isn't possible on this phone right now.
pub fn add(c: Change) -> bool {
    let _g = LOCK.lock().unwrap();
    let Ok(mut v) = file().read::<Vec<Change>>() else { return false };
    if c.validity == 0 {
        return false;
    }
    if !v.contains(&c) {
        v.push(c);
    }
    let n = v.len().saturating_sub(MAX);
    v.drain(..n);
    file().write(&v)
}

pub fn done(c: &Change) {
    let _g = LOCK.lock().unwrap();
    let mut v = all();
    if let Some(i) = v.iter().position(|x| x == c) {
        v.remove(i);
        file().write(&v);
    }
}

pub fn forget_account(account: &str) {
    let _g = LOCK.lock().unwrap();
    let mut v = all();
    let n = v.len();
    v.retain(|c| c.account != account);
    if v.len() != n {
        file().write(&v);
    }
}

/// The messages of a folder that are gone from it once the changes are done.
pub fn leaving(account: &str, folder: &str) -> HashSet<u32> {
    of(account).into_iter().filter(|c| c.folder == folder && !matches!(c.what, What::Flag { .. })).flat_map(|c| c.uids).collect()
}
