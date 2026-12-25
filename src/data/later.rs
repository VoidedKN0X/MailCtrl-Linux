// SPDX-License-Identifier: GPL-3.0-only
//! Messages waiting to be sent (Send later, the Undo seconds) and snoozed messages (Later.kt).
//!
//! A waiting message is kept exactly as it will go out (already signed or encrypted, attachments
//! included), sealed with the data key in its own file; the list of them is a sealed JSON file. They're
//! not sealed with the app PIN, so they can be sent while MailCtrl is locked. Nothing here deletes what it
//! can't read: a message file that can't be opened stays and its entry gets an error, until you cancel it.

use std::collections::HashSet;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::drafts::Draft;
use super::intact::State;
use super::secret::{self, SealedJson};
use crate::i18n::t;
use crate::mail::MessageHeader;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutboxItem {
    /// The id of the draft it was written as.
    pub id: String,
    pub account_id: String,
    /// What was written, to show it in the list and to put it back as a draft when you cancel.
    pub draft: Draft,
    /// When it's sent (epoch millis).
    pub send_at: i64,
    pub created: i64,
    /// Held for the Undo seconds, rather than scheduled by you.
    #[serde(default)]
    pub undo: bool,
    /// Why it couldn't be sent (it then waits for "Send now" or "Cancel").
    #[serde(default)]
    pub error: Option<String>,
    /// It was being handed over to the mail server: if MailCtrl ends here, it may have been sent.
    #[serde(default)]
    pub handed: bool,
    /// It was sent; only the copy for the Sent folder still has to be saved. Not shown.
    #[serde(default)]
    pub copy: bool,
    #[serde(default)]
    pub tries: u32,
    /// How often the server couldn't be reached for it. More than 0: it waits for a connection.
    #[serde(default)]
    pub waits: u32,
}

/// So often it's tried again by itself while the phone is online, with ever longer pauses: about a day. Then you're
/// told.
const MAX_WAITS: u32 = 12;

static SENDING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static LOCK: Mutex<()> = Mutex::new(());

fn index() -> SealedJson {
    SealedJson::new("outbox")
}

/// Where the messages are, each in a file named after it.
pub fn dir() -> std::path::PathBuf {
    super::data_dir().join("sealed").join("outbox")
}

fn msg_file(id: &str) -> std::path::PathBuf {
    let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(80).collect();
    dir().join(format!("{safe}.msg"))
}

const MSG_LABEL: &str = "mailctrl:outbox-message";

/// The messages waiting to be sent, soonest first. Err when the saved list can't be read on this phone right now.
pub fn items() -> Result<Vec<OutboxItem>, ()> {
    all().map(|v| v.into_iter().filter(|i| !i.copy).collect())
}

/// [items], and the sent messages whose copy still has to be saved.
pub fn all() -> Result<Vec<OutboxItem>, ()> {
    let mut v = read()?;
    v.sort_by_key(|i| i.send_at);
    Ok(v)
}

/// The saved list. Of a damaged one nothing goes out by itself: that a message was being handed over, was sent already
/// or had failed may be just what got lost. So every message in it waits for "Send now" or "Cancel". (As long as the file
/// is the damaged one it's read like this each time, and what is written over it has them waiting.)
fn read() -> Result<Vec<OutboxItem>, ()> {
    let (mut v, state) = index().read_checked::<Vec<OutboxItem>>()?;
    if state == State::Damaged {
        hold(&mut v);
    }
    Ok(v)
}

/// (One that is only there for its copy in Sent was sent for certain, and nothing sends it again.)
fn hold(v: &mut [OutboxItem]) {
    for i in v.iter_mut().filter(|i| !i.copy) {
        i.error = Some(t("The list of waiting messages was damaged, so this one may have been sent already. MailCtrl can't tell, and doesn't send it by itself. If you do, it may arrive twice.").into());
        i.waits = 0;
        i.undo = false;
    }
}

/// [all], for sending what is due: that a damaged list waits is saved first. Err when it can't be, and nothing goes out.
pub fn settled() -> Result<Vec<OutboxItem>, ()> {
    let _g = LOCK.lock().unwrap();
    let (_, state) = index().read_checked::<Vec<OutboxItem>>()?;
    if state == State::Damaged && !update(|_| {}) {
        return Err(());
    }
    all()
}

fn update(f: impl FnOnce(&mut Vec<OutboxItem>)) -> bool {
    let Ok(mut v) = read() else { return false };
    f(&mut v);
    index().write(&v)
}

/// Keeps [raw] and lists [item]. False when it can't be kept encrypted on the phone: then nothing was written.
pub fn add(item: OutboxItem, raw: &[u8]) -> bool {
    let _g = LOCK.lock().unwrap();
    if read().is_err() {
        return false;
    }
    let Some(sealed) = secret::seal(MSG_LABEL, raw) else { return false };
    if super::intact::write(&msg_file(&item.id), &sealed).is_err() {
        return false;
    }
    let id = item.id.clone();
    update(|v| {
        v.retain(|x| x.id != id);
        v.push(item);
    }) && items().is_ok_and(|v| v.iter().any(|x| x.id == id))
}

/// [add], for a message that is sent right now: claimed before anything else can take it ([begin]).
pub fn add_claimed(item: OutboxItem, raw: &[u8]) -> bool {
    let id = item.id.clone();
    if !SENDING.lock().unwrap().get_or_insert_with(HashSet::new).insert(id.clone()) {
        return false;
    }
    let ok = add(item, raw);
    if !ok {
        SENDING.lock().unwrap().as_mut().map(|s| s.remove(&id));
    }
    ok
}

/// Right before the end of the message goes to the server. From here on, only the server's answer says whether
/// it was sent. False when that couldn't be noted: then it must not go out, as after a restart it would be sent again.
#[must_use]
pub fn handing_over(id: &str) -> bool {
    let _g = LOCK.lock().unwrap();
    let mut there = false;
    update(|v| {
        v.iter_mut().filter(|x| x.id == id).for_each(|x| {
            x.handed = true;
            there = true;
        })
    }) && there
}

/// After [begin]: the server couldn't be reached, so it certainly wasn't sent and goes out by itself later. [online]:
/// the phone had a network, so it counts as a try. False when it was tried often enough: nothing was done then.
pub fn wait(id: &str, online: bool) -> bool {
    let _g = LOCK.lock().unwrap();
    let mut on = true;
    update(|v| {
        if let Some(x) = v.iter_mut().find(|x| x.id == id) {
            if online && x.waits >= MAX_WAITS {
                on = false;
                return;
            }
            x.waits = if online { x.waits + 1 } else { x.waits.max(1) };
            x.send_at = crate::mail::now_ms() + pause(x.waits);
            x.error = None;
            x.handed = false;
        }
    });
    if on {
        if let Some(s) = SENDING.lock().unwrap().as_mut() {
            s.remove(id);
        }
    }
    on
}

/// 1, 2, 4… minutes, five hours at most.
fn pause(waits: u32) -> i64 {
    60_000 * (1i64 << (waits.max(1) - 1).min(9)).min(300)
}

/// The network changed: what waits for a connection is tried now.
pub fn try_now() {
    let _g = LOCK.lock().unwrap();
    let now = crate::mail::now_ms();
    let due = |x: &OutboxItem| x.waits > 0 && x.error.is_none() && x.send_at > now;
    if all().is_ok_and(|v| v.iter().any(due)) {
        update(|v| v.iter_mut().filter(|x| due(x)).for_each(|x| x.send_at = now));
    }
}

/// It was sent, but the copy for Sent wasn't saved: that is tried again later, with [raw] as it went out.
pub fn keep_for_copy(id: &str, raw: &[u8]) -> bool {
    let _g = LOCK.lock().unwrap();
    if let Some(s) = SENDING.lock().unwrap().as_mut() {
        s.remove(id);
    }
    let kept = secret::seal(MSG_LABEL, raw).is_some_and(|b| super::intact::write(&msg_file(id), &b).is_ok());
    let mut more = false;
    update(|v| {
        if let Some(x) = v.iter_mut().find(|x| x.id == id) {
            x.tries += 1;
            // After about two days of trying it's given up.
            more = kept && x.tries < 60;
            x.copy = true;
            x.error = None;
            x.send_at = crate::mail::now_ms() + 60_000 * (1i64 << x.tries.min(6));
        }
        v.retain(|x| x.id != id || more);
    });
    if !more {
        let _ = std::fs::remove_file(msg_file(id));
    }
    more
}

/// Claims [id] for sending: its entry and the message itself (None when the file can't be read), or None
/// when it's gone or already being sent. Follow with [finish].
pub fn begin(id: &str) -> Option<(OutboxItem, Option<Vec<u8>>)> {
    let _g = LOCK.lock().unwrap();
    let item = all().ok()?.into_iter().find(|i| i.id == id)?;
    let mut s = SENDING.lock().unwrap();
    if !s.get_or_insert_with(HashSet::new).insert(id.to_string()) {
        return None;
    }
    let raw = std::fs::read(msg_file(id)).ok().and_then(|b| secret::open(MSG_LABEL, &b));
    Some((item, raw))
}

/// After [begin]: [sent] removes the message; otherwise it stays, with [error] when there is one. False when that
/// couldn't be written: then the message is still there, as it was.
pub fn finish(id: &str, sent: bool, error: Option<String>) -> bool {
    let _g = LOCK.lock().unwrap();
    if let Some(s) = SENDING.lock().unwrap().as_mut() {
        s.remove(id);
    }
    if sent {
        let ok = update(|v| v.retain(|x| x.id != id));
        if ok {
            let _ = std::fs::remove_file(msg_file(id));
        }
        ok
    } else {
        update(|v| {
            if let Some(x) = v.iter_mut().find(|x| x.id == id) {
                x.error = error;
                x.handed = false;
            }
        })
    }
}

/// A new time for a waiting message ("Send now"); its error is cleared.
pub fn reschedule(id: &str, send_at: i64) {
    let _g = LOCK.lock().unwrap();
    update(|v| {
        if let Some(x) = v.iter_mut().find(|x| x.id == id) {
            x.send_at = send_at;
            x.waits = 0;
            x.error = None;
            x.handed = false;
        }
    });
}

/// Takes [id] back (Undo, or Cancel): its entry, or None when it's already being sent or gone.
pub fn cancel(id: &str) -> Option<OutboxItem> {
    let _g = LOCK.lock().unwrap();
    if SENDING.lock().unwrap().as_ref().is_some_and(|s| s.contains(id)) {
        return None;
    }
    let item = items().ok()?.into_iter().find(|i| i.id == id)?;
    update(|v| v.retain(|x| x.id != id));
    if items().ok()?.iter().any(|x| x.id == id) {
        return None;
    }
    let _ = std::fs::remove_file(msg_file(id));
    Some(item)
}

pub fn forget_account(account_id: &str) {
    let ids: Vec<String> = all().unwrap_or_default().into_iter().filter(|i| i.account_id == account_id).map(|i| i.id).collect();
    for id in ids {
        if cancel(&id).is_none() {
            finish(&id, true, None);
        }
    }
}

// ------------------------------------------------------------------ snooze

/// A message hidden from the lists on this phone until [until].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snoozed {
    pub account_id: String,
    pub folder: String,
    pub uid: u32,
    pub until: i64,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub subject: String,
}

impl Snoozed {
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.account_id, self.folder, self.uid)
    }
}

fn snoozed_file() -> SealedJson {
    SealedJson::new("snoozed")
}

pub fn snoozed() -> Vec<Snoozed> {
    read_snoozed().unwrap_or_default()
}

/// Err when the list can't be read now: then it isn't changed either.
pub fn read_snoozed() -> Result<Vec<Snoozed>, ()> {
    let mut v: Vec<Snoozed> = snoozed_file().read()?;
    v.sort_by_key(|s| s.until);
    Ok(v)
}

/// The keys ([MessageHeader::key]) of messages the lists leave out right now.
pub fn hidden() -> HashSet<String> {
    snoozed().into_iter().map(|s| s.key()).collect()
}

/// False when that can't be kept now.
#[must_use]
pub fn snooze(headers: &[MessageHeader], until: i64) -> bool {
    let keys: HashSet<String> = headers.iter().map(|h| h.key()).collect();
    let Ok(mut v) = read_snoozed() else { return false };
    v.retain(|s| !keys.contains(&s.key()));
    v.extend(headers.iter().map(|h| Snoozed {
        account_id: h.account_id.clone(),
        folder: h.folder.clone(),
        uid: h.uid,
        until,
        from: h.from.as_ref().map(|a| a.display()).unwrap_or_default(),
        subject: h.subject.clone(),
    }));
    let n = v.len();
    if n > 500 {
        v.drain(..n - 500);
    }
    snoozed_file().write(&v)
}

/// Shows messages again now.
pub fn wake(keys: &[String]) {
    let Ok(mut v) = read_snoozed() else { return };
    v.retain(|s| !keys.contains(&s.key()));
    snoozed_file().write(&v);
}

/// The messages whose time has come, taken off the list (so they show again).
pub fn take_due(now: i64) -> Vec<Snoozed> {
    let Ok(v) = read_snoozed() else { return vec![] };
    let (due, rest): (Vec<Snoozed>, Vec<Snoozed>) = v.into_iter().partition(|s| s.until <= now);
    if !due.is_empty() {
        snoozed_file().write(&rest);
    }
    due
}

/// Shows these again without a notification (their account or their folder isn't what it was).
pub fn forget_snoozed(which: impl Fn(&Snoozed) -> bool) {
    let Ok(mut v) = read_snoozed() else { return };
    let n = v.len();
    v.retain(|s| !which(s));
    if v.len() != n {
        snoozed_file().write(&v);
    }
}

// ------------------------------------------------------------------ the ready-made times

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    LaterToday,
    ThisEvening,
    TomorrowMorning,
    NextWeek,
}

/// The presets that make sense now, with their times (epoch millis): in three hours (while that's still
/// today before 22:00), this evening at 18:00 (until 16:00), tomorrow at 8:00, and next Monday at 8:00.
pub fn presets() -> Vec<(Preset, i64)> {
    use gtk::glib::DateTime;
    let Ok(now) = DateTime::now_local() else { return vec![] };
    let at = |d: &DateTime, hour: i32| -> Option<i64> {
        DateTime::from_local(d.year(), d.month(), d.day_of_month(), hour, 0, 0.0).ok().map(|x| x.to_unix() * 1000)
    };
    let mut out = vec![];
    if let Ok(in_three) = now.add_hours(3) {
        if in_three.day_of_year() == now.day_of_year() && in_three.year() == now.year() && in_three.hour() < 22 {
            if let Ok(x) = DateTime::from_local(in_three.year(), in_three.month(), in_three.day_of_month(), in_three.hour(), in_three.minute(), 0.0) {
                out.push((Preset::LaterToday, x.to_unix() * 1000));
            }
        }
    }
    if now.hour() < 16 {
        if let Some(t) = at(&now, 18) {
            out.push((Preset::ThisEvening, t));
        }
    }
    if let Ok(tomorrow) = now.add_days(1) {
        if let Some(t) = at(&tomorrow, 8) {
            out.push((Preset::TomorrowMorning, t));
        }
    }
    // Next Monday (a week from today when today is Monday).
    let dow = now.day_of_week(); // 1 = Monday
    let ahead = if dow >= 1 { 8 - dow } else { 1 };
    if let Ok(monday) = now.add_days(ahead) {
        if let Some(t) = at(&monday, 8) {
            out.push((Preset::NextWeek, t));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn it_waits_longer_each_time() {
        let minutes: Vec<i64> = (1..=super::MAX_WAITS).map(|n| super::pause(n) / 60_000).collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
        assert_eq!(super::pause(0), 60_000);
    }

    /// What says that a message was sent, or may have been, is just what got lost: it isn't sent by itself.
    #[test]
    fn a_damaged_list_sends_nothing() {
        use super::*;
        use crate::data::intact;
        let d = std::env::temp_dir().join(format!("mailctrl-outbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("outbox.bin");
        let one = |id: &str| serde_json::json!({"id": id, "account_id": "a", "draft": Draft { id: id.into(), ..Default::default() }, "send_at": 5, "created": 1, "waits": 3});
        let read = |v: Vec<serde_json::Value>| {
            let (mut v, state) = intact::parse::<Vec<OutboxItem>>(&path, &serde_json::to_vec(&v).unwrap());
            if state == State::Damaged {
                hold(&mut v);
            }
            (v, state)
        };
        std::fs::write(&path, "as it was").unwrap();
        let (v, state) = read(vec![one("1"), one("2")]);
        assert!(state == State::Good && v.len() == 2 && v.iter().all(|i| i.error.is_none()));
        for (field, bad) in [("copy", "tru"), ("handed", "yes"), ("error", "")] {
            let mut row = one("1");
            row[field] = if field == "error" { serde_json::json!([1]) } else { bad.into() };
            let mut sent = one("3");
            sent["copy"] = true.into();
            let (v, state) = read(vec![row, one("2"), sent]);
            assert_eq!((state, v.len()), (State::Damaged, 3), "{field}");
            assert!(v[..2].iter().all(|i| i.error.is_some() && !i.copy && i.waits == 0), "{field}");
            assert!(v[2].copy && v[2].error.is_none(), "{field}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
