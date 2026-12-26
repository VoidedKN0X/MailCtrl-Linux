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
    /// To Trash, and never anything else.
    Delete,
    /// For good: it was in Trash, or you were asked.
    DeleteForGood,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub account: String,
    pub folder: String,
    /// The folder's numbering the numbers belong to. Renumbered since: they mean other messages now.
    pub validity: u32,
    pub uids: Vec<u32>,
    pub what: What,
    /// How often the server's answer wasn't whole enough to do it ([half_answered]), and when that was last counted.
    #[serde(default)]
    pub tries: u8,
    #[serde(default)]
    pub tried: i64,
}

/// Tries of one moment (every list that is refreshed) count as one.
const APART_MS: i64 = 15 * 60_000;
const MAX_TRIES: u8 = 3;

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
    after(&mut v, c);
    let n = v.len().saturating_sub(MAX);
    v.drain(..n);
    file().write(&v)
}

/// [c] is done after what is in [v]. Of what undoes or repeats each other (flagged and not, read and unread, moved
/// and deleted) only the last counts, for each message.
fn after(v: &mut Vec<Change>, c: Change) {
    let now: HashSet<u32> = c.uids.iter().copied().collect();
    for x in v.iter_mut().filter(|x| x.account == c.account && x.folder == c.folder && x.validity == c.validity) {
        let same = match (&x.what, &c.what) {
            (What::Flag { flag: a, .. }, What::Flag { flag: b, .. }) => a == b,
            (What::Flag { .. }, _) | (_, What::Flag { .. }) => false,
            _ => true,
        };
        if same {
            x.uids.retain(|u| !now.contains(u));
        }
    }
    v.retain(|x| !x.uids.is_empty());
    v.push(c);
}

/// The server's answer wasn't whole enough to do [c]. True when that was so on three occasions: then it isn't tried any
/// longer, or what you took out of a list would stay out of sight for ever.
pub fn half_answered(c: &Change, now: i64) -> bool {
    let _g = LOCK.lock().unwrap();
    let mut v = all();
    let Some(x) = v.iter_mut().find(|x| *x == c) else { return false };
    if !count(x, now) {
        return false;
    }
    let enough = x.tries >= MAX_TRIES;
    file().write(&v);
    enough
}

/// Counts a try at [now]; false when it belongs to the last one. (A clock that was set back counts as another moment.)
fn count(x: &mut Change, now: i64) -> bool {
    if x.tries > 0 && (0..APART_MS).contains(&(now - x.tried)) {
        return false;
    }
    x.tries = x.tries.saturating_add(1);
    x.tried = now;
    true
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn change(uids: &[u32], what: What) -> Change {
        Change { account: "a".into(), folder: "INBOX".into(), validity: 1, uids: uids.to_vec(), what, tries: 0, tried: 0 }
    }

    fn flag(uids: &[u32], name: &str, on: bool) -> Change {
        change(uids, What::Flag { flag: name.into(), on })
    }

    fn listed(all: impl IntoIterator<Item = Change>) -> Vec<Change> {
        let mut v = vec![];
        all.into_iter().for_each(|c| after(&mut v, c));
        v
    }

    /// The flags on the server once all of [v] is done, one after the other.
    fn flags(v: &[Change]) -> BTreeMap<u32, BTreeSet<String>> {
        let mut m: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
        for c in v {
            let What::Flag { flag, on } = &c.what else { continue };
            for u in &c.uids {
                let f = m.entry(*u).or_default();
                if *on { f.insert(flag.clone()) } else { f.remove(flag) };
            }
        }
        m
    }

    #[test]
    fn three_occasions_not_three_tries() {
        let mut c = change(&[5], What::Delete);
        let min = 60_000;
        let at = [0, 1, 14, 15, 16, 29, 30, 31].map(|m| count(&mut c, 1_000 + m * min));
        assert_eq!(at, [true, false, false, true, false, false, true, false]);
        assert_eq!((c.tries, count(&mut c, 0)), (3, true));
        // What an older version kept has no count yet.
        let old: Change = serde_json::from_str(r#"{"account":"a","folder":"INBOX","validity":1,"uids":[5],"what":"Delete"}"#).unwrap();
        assert_eq!(old, change(&[5], What::Delete));
    }

    #[test]
    fn the_last_of_opposite_changes_counts() {
        for name in ["\\Flagged", "\\Seen"] {
            for n in 1..7 {
                for first in [true, false] {
                    let last = if n % 2 == 1 { first } else { !first };
                    let v = listed((0..n).map(|i| flag(&[5], name, (i % 2 == 0) == first)));
                    assert_eq!(flags(&v)[&5].contains(name), last, "{name}, {n} times, {first} first");
                }
            }
        }
    }

    #[test]
    fn only_for_the_messages_it_is_about() {
        let v = listed([flag(&[1, 2, 3], "\\Seen", true), flag(&[2], "\\Seen", false), flag(&[2], "\\Flagged", true), flag(&[1, 2], "\\Seen", true), flag(&[3], "\\Seen", false)]);
        let f = flags(&v);
        assert!(f[&1].contains("\\Seen") && f[&2].contains("\\Seen") && f[&2].contains("\\Flagged") && !f[&3].contains("\\Seen"));
        // The same number in another folder, account or numbering is another message.
        for other in [Change { folder: "Work".into(), ..flag(&[5], "\\Seen", false) }, Change { account: "b".into(), ..flag(&[5], "\\Seen", false) }, Change { validity: 2, ..flag(&[5], "\\Seen", false) }] {
            let one = flag(&[5], "\\Seen", true);
            assert_eq!(listed([one.clone(), other.clone()]), [one, other]);
        }
    }

    /// A message moved twice before the server heard of it goes where it was moved last, whatever was marked before.
    #[test]
    fn the_last_move_counts() {
        let to = |t: &str| change(&[5], What::Move { target: t.into() });
        let (read, unread, delete) = (flag(&[5], "\\Seen", true), flag(&[5], "\\Seen", false), change(&[5], What::Delete));
        assert_eq!(listed([read.clone(), to("Work")]), [read.clone(), to("Work")]);
        assert_eq!(listed([read, unread.clone(), to("Work"), to("Archive"), to("Work")]), [unread, to("Work")]);
        assert_eq!(listed([to("Work"), delete.clone()]), [delete.clone()]);
        assert_eq!(listed([delete, to("Work")]), [to("Work")]);
        assert_eq!(listed([change(&[5, 6], What::Move { target: "Work".into() }), to("Archive")]), [change(&[6], What::Move { target: "Work".into() }), to("Archive")]);
    }
}
