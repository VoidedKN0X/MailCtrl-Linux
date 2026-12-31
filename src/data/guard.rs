// SPDX-License-Identifier: GPL-3.0-only
//! Hardening shared by every Ctrl app for Linux, the same file byte for byte in each of them
//! (the canonical copy and its notes are kept with the series' tools as shared-lock/guard.rs).
//! The app's own lock module (data/lock.rs) calls into it; nothing here knows about one app.
//!
//! - [harden_process]: no core dumps.
//! - [wipe]: overwrites key bytes before they are dropped.
//! - [private_dir], [write_private], [make_private]: folders 0700, files 0600, written through a
//!   temporary file and a rename.
//! - [Mark]: that an app lock exists, and its wrong-PIN count and wait, kept in the keyring as
//!   well as in the app's files, so deleting a file neither turns the lock off nor resets the wait.
//! - [pepper]: 32 random bytes in the keyring that are mixed into the key made from the PIN.
//! - [on_screen_lock]: tells the app when the phone locks its screen or goes to sleep.
//! - [phone_password]: asks for the phone's own password (polkit) before "Forgot PIN?" may
//!   remove a lock.
//! - [private_host], [plain_http_ok]: plain HTTP only to the user's own network.
//! - [keyring]: the one way to the keyring; an app's own keys module calls it as well.
//!
//! Needs only what every Ctrl app already has: gtk (gio, glib), oo7, tokio, serde and serde_json.

// Each app uses the part it needs.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use gtk::gio;

// ---------- The process ----------

unsafe extern "C" {
    fn setrlimit(resource: std::ffi::c_int, rlim: *const [u64; 2]) -> std::ffi::c_int;
}

/// Call once, first thing in main: this process leaves no core dump, which would hold keys and
/// whatever is on screen (the core size limit is 0; systemd-coredump then logs a crash without
/// storing memory). The "not dumpable" flag (PR_SET_DUMPABLE 0) is left alone on purpose: with it
/// the desktop portal can't identify the app ("Unable to open /proc/<pid>/root") and refuses its
/// calls, so file choosers and the system's dark-mode setting stop working (measured on the phone).
pub fn harden_process() {
    const RLIMIT_CORE: std::ffi::c_int = 4;
    unsafe {
        setrlimit(RLIMIT_CORE, &[0u64, 0u64]);
    }
}

/// Overwrites `bytes` with zeros in a way the compiler may not skip.
pub fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

// ---------- Files ----------

/// Makes `dir` (and its parents) and keeps it for this user only (0700). The parents that were
/// already there keep their own permissions.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.is_dir() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Writes `data` to `path` readable by this user only (0600): into a temporary file next to it,
/// synced, then renamed over the old one, so a crash never leaves half a file.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        if !d.is_dir() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
        }
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    let r = write();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// A file or folder that is already there becomes this user's only (0600, folders 0700).
pub fn make_private(path: &Path) {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if m.file_type().is_symlink() {
            return;
        }
        let want = if m.is_dir() { 0o700 } else { 0o600 };
        if m.permissions().mode() & 0o777 != want {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(want));
        }
    }
}

// ---------- The keyring ----------

/// A keyring that doesn't answer (or shows an unlock prompt nobody sees) is given up on after this.
const KEYRING_WAIT: Duration = Duration::from_secs(4);

fn attrs(app_id: &str, kind: &str) -> HashMap<&'static str, String> {
    HashMap::from([("application", app_id.to_string()), ("kind", kind.to_string())])
}

/// Every item is written with this label. The keyring service oo7 gives it to all items it takes over
/// from gnome-keyring, and it replaces an item only when all labels are the same: written without it, a
/// changed value came to stand beside the old one. gnome-keyring has always added it by itself, so both
/// services now replace, and items that already stood side by side become one at the next change.
/// Searching stays without it, so items of every earlier version are found.
const SCHEMA: (&str, &str) = ("xdg:schema", "org.freedesktop.Secret.Generic");

/// What decides between several items that fit one search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Stamp {
    /// It has our labels and no others: not one of another account, say.
    exact: bool,
    /// It has [SCHEMA].
    schema: bool,
    /// Whole seconds.
    created: u64,
    modified: u64,
}

fn stamp_of(labels: &HashMap<String, String>, ours: &HashMap<&'static str, String>, created: u64, modified: u64) -> Stamp {
    let exact = labels.iter().filter(|(k, _)| !k.starts_with("xdg:")).count() == ours.len() && ours.iter().all(|(k, v)| labels.get(*k) == Some(v));
    Stamp { exact, schema: labels.contains_key(SCHEMA.0), created, modified }
}

/// The places of the items to look at, the one written last first. One without [SCHEMA] beside one that
/// has it was written later, by a version of the app from before this: the times can't tell, a takeover
/// sets them anew.
fn newest_first(items: &[Stamp]) -> Vec<usize> {
    let mut v = fitting(items);
    v.sort_by_key(|i| (items[*i].schema, std::cmp::Reverse(items[*i].modified)));
    v
}

/// The same, the one made first at the front.
fn oldest_first(items: &[Stamp]) -> Vec<usize> {
    let mut v = fitting(items);
    v.sort_by_key(|i| (!items[*i].schema, items[*i].created));
    v
}

/// Those with exactly our labels; when there are none, all that fit.
fn fitting(items: &[Stamp]) -> Vec<usize> {
    let exact: Vec<usize> = (0..items.len()).filter(|i| items[*i].exact).collect();
    if exact.is_empty() { (0..items.len()).collect() } else { exact }
}

/// One keyring request. Every keyring call of an app goes through [keyring] with one of these, so
/// the keyring client is compiled into the app once (the app's own keys module calls it too).
pub enum Secret {
    /// With several items (left by an earlier version, see [SCHEMA]): the value written last.
    Get,
    /// The same for a key that is only made when there is none: the one made first. (Before saying that
    /// it doesn't fit, try each of [keyring_all].)
    GetKey,
    Put { label: String, value: Vec<u8> },
    /// Like Put, but writes nothing when there is an item already: it stays. Read again after this and
    /// only use the value if it reads back the same.
    PutNew { label: String, value: Vec<u8> },
    /// Every item that fits, and looks again. Never only one of several: oo7 takes all that fit it out
    /// of its file with it, which shows only after its next start.
    Delete,
}

/// One keyring request at a time: the start of the app asks for several things at once (the data
/// key, the sign-in, the lock's state), each with an unlock of its own.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The keyring's password prompt was closed, or nobody answered it: it isn't brought up again until
/// the keyring was unlocked some other way or [ask_again].
static DECLINED: AtomicBool = AtomicBool::new(false);
/// How long one request may take, and how long the keyring's password prompt may stay up.
const ANSWER_WAIT: Duration = Duration::from_secs(15);
const PROMPT_WAIT: Duration = Duration::from_secs(120);

/// You did something that needs the keyring (signing in, "Try again"): it may show its password
/// prompt once more.
pub fn ask_again() {
    DECLINED.store(false, SeqCst);
}

/// The keyring item (application=`app_id`, kind=`kind`) read, written or deleted; one request
/// after another.
/// Get: Ok(Some(bytes)), or Ok(None) when the keyring answered and has no such item. Put and
/// Delete: Ok(None) when done. Err: the keyring didn't answer or refused.
pub async fn keyring(app_id: &str, kind: &str, what: Secret) -> Result<Option<Vec<u8>>, ()> {
    keyring_of(app_id, kind, None, what).await
}

/// [keyring] for an app that keeps several items of one kind: `of` says which one, as in
/// ("account", "alice@example.org").
pub async fn keyring_of(app_id: &str, kind: &str, of: Option<(&'static str, &str)>, what: Secret) -> Result<Option<Vec<u8>>, ()> {
    let _one = ONE.lock().await;
    let mut a = attrs(app_id, kind);
    if let Some((name, value)) = of {
        a.insert(name, value.to_string());
    }
    let kr = opened().await?;
    let ask = async {
        match what {
            Secret::Get => Ok(values(&kr, &a, newest_first).await?.into_iter().next()),
            Secret::GetKey => Ok(values(&kr, &a, oldest_first).await?.into_iter().next()),
            Secret::Put { label, value } => store(&kr, &a, &label, value, &AtomicBool::new(false)).await.map(|_| None),
            Secret::PutNew { label, value } => {
                if found(&kr, &a).await?.iter().any(|(_, s)| s.exact) {
                    return Ok(None);
                }
                room()?;
                kr.create_item(&label, &written(&a), value, false).await.map(|_| None).map_err(|_| ())
            }
            Secret::Delete => remove(&kr, &a).await.map(|_| None),
        }
    };
    tokio::time::timeout(ANSWER_WAIT, ask).await.map_err(|_| ())?
}

/// Every value that fits, the one made first at the front: for a key that is only made when there is
/// none. The first that opens the data is the right one. Empty: the keyring answered and has none.
pub async fn keyring_all(app_id: &str, kind: &str, of: Option<(&'static str, &str)>) -> Result<Vec<Vec<u8>>, ()> {
    let _one = ONE.lock().await;
    let mut a = attrs(app_id, kind);
    if let Some((name, value)) = of {
        a.insert(name, value.to_string());
    }
    let kr = opened().await?;
    tokio::time::timeout(ANSWER_WAIT, values(&kr, &a, oldest_first)).await.map_err(|_| ())?
}

/// Deletes everything of the app except the kinds in `keep` ("Forgot PIN?"). Err: not all of it is gone,
/// or the keyring didn't answer.
pub async fn keyring_erase(app_id: &str, keep: &[&str]) -> Result<(), ()> {
    let _one = ONE.lock().await;
    let kr = opened().await?;
    let work = async {
        let a = HashMap::from([("application", app_id.to_string())]);
        for last in [false, false, true] {
            let mut left = vec![];
            for i in kr.search_items(&a).await.map_err(|_| ())? {
                // (One that is gone meanwhile has no labels.)
                let Ok(labels) = i.attributes().await else { continue };
                if !keep.contains(&labels.get("kind").map_or("", |k| k.as_str())) {
                    left.push(i);
                }
            }
            if left.is_empty() {
                return Ok(());
            }
            if last {
                break;
            }
            room()?;
            for i in left {
                let _ = i.delete().await;
            }
        }
        Err(())
    };
    tokio::time::timeout(ANSWER_WAIT, work).await.map_err(|_| ())?
}

/// The keyring, unlocked; its password prompt comes up when it has to.
async fn opened() -> Result<oo7::Keyring, ()> {
    // Unit tests have no keyring: the one on this computer is the user's. Only a test with a bus of its own, named
    // in CTRL_TEST_BUS, gets there.
    #[cfg(test)]
    if std::env::var("CTRL_TEST_BUS").map_or(true, |b| b.is_empty() || std::env::var("DBUS_SESSION_BUS_ADDRESS") != Ok(b)) {
        return Err(());
    }
    let open = async {
        let kr = oo7::Keyring::new().await.map_err(|_| ())?;
        let locked = kr.is_locked().await.map_err(|_| ())?;
        Ok::<_, ()>((kr, locked))
    };
    let (kr, locked) = tokio::time::timeout(ANSWER_WAIT, open).await.map_err(|_| ())??;
    if locked {
        // Set before the prompt, so it also counts when the caller stops waiting for it.
        if DECLINED.swap(true, SeqCst) {
            return Err(());
        }
        // It may also be unlocked by another app's prompt (or the login) while this one is up.
        let elsewhere = async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if matches!(kr.is_locked().await, Ok(false)) {
                    break;
                }
            }
        };
        tokio::select! {
            r = tokio::time::timeout(PROMPT_WAIT, kr.unlock()) => r.map_err(|_| ())?.map_err(|_| ())?,
            _ = elsewhere => {}
        }
    }
    DECLINED.store(false, SeqCst);
    Ok(kr)
}

/// The labels an item is written with.
fn written(a: &HashMap<&'static str, String>) -> HashMap<&'static str, String> {
    let mut a = a.clone();
    a.insert(SCHEMA.0, SCHEMA.1.to_string());
    a
}

/// The items that fit, with what decides between them.
async fn found(kr: &oo7::Keyring, a: &HashMap<&'static str, String>) -> Result<Vec<(oo7::Item, Stamp)>, ()> {
    let mut all = vec![];
    for i in kr.search_items(a).await.map_err(|_| ())? {
        let labels = i.attributes().await.map_err(|_| ())?;
        let (created, modified) = (i.created().await.map_err(|_| ())?.as_secs(), i.modified().await.map_err(|_| ())?.as_secs());
        all.push((i, stamp_of(&labels, a, created, modified)));
    }
    Ok(all)
}

/// The values in the given order. (With one item, the usual case, nothing more is asked than its value.)
async fn values(kr: &oo7::Keyring, a: &HashMap<&'static str, String>, order: fn(&[Stamp]) -> Vec<usize>) -> Result<Vec<Vec<u8>>, ()> {
    let mut items = kr.search_items(a).await.map_err(|_| ())?;
    let mut places: Vec<usize> = (0..items.len()).collect();
    if items.len() > 1 {
        let (i, stamps): (Vec<_>, Vec<_>) = found(kr, a).await?.into_iter().unzip();
        places = order(&stamps);
        items = i;
    }
    let mut v = vec![];
    for i in places {
        v.push(items[i].secret().await.map_err(|_| ())?.to_vec());
    }
    Ok(v)
}

/// Less than this free, and the keyring isn't asked to change anything.
const ROOM: u64 = 5 * 1024 * 1024;

/// Is there room to write the keyring's file? Asked before every change: on a full storage the service
/// oo7 (0.7.3) says that it worked and leaves an empty file, and at its next start every password of
/// every app is gone.
fn room() -> Result<(), ()> {
    if enough(free_at(&keyring_folder(&gtk::glib::user_data_dir()))) { Ok(()) } else { Err(()) }
}

/// For the message after a change that failed: it was for want of room.
pub fn full() -> bool {
    room().is_err()
}

/// `free`: None when it can't be told; the folder is there, so then something is wrong with it.
fn enough(free: Option<u64>) -> bool {
    free.is_some_and(|f| f >= ROOM)
}

/// Where the service keeps its file, or the nearest folder above it that is there.
fn keyring_folder(data: &Path) -> std::path::PathBuf {
    let k = data.join("keyrings");
    k.ancestors().find(|p| p.is_dir()).unwrap_or(Path::new("/")).to_path_buf()
}

/// Bytes that a program of the user may still write there.
fn free_at(folder: &Path) -> Option<u64> {
    use gio::prelude::*;
    let i = gio::File::for_path(folder).query_filesystem_info(gio::FILE_ATTRIBUTE_FILESYSTEM_FREE, gio::Cancellable::NONE).ok()?;
    i.has_attribute(gio::FILE_ATTRIBUTE_FILESYSTEM_FREE).then(|| i.attribute_uint64(gio::FILE_ATTRIBUTE_FILESYSTEM_FREE))
}

/// The kind of the item that [store] tries with; nothing of ours searches for it.
const TRIAL: &str = "save-trial";

/// Writes the value in the place of every item with the same labels. oo7 does that in one step.
/// gnome-keyring replaces one: should it hold another, that gets the new value too, so no old one can
/// come back and nothing is deleted. `sent`: set just before the service is asked for the real change.
///
/// When oo7 can't write in its folder, it has dropped the item it was replacing, without
/// saying so: the next save of anything makes that final. So an item that is there is only replaced
/// after a save of the same size has worked.
async fn store(kr: &oo7::Keyring, a: &HashMap<&'static str, String>, label: &str, value: Vec<u8>, sent: &AtomicBool) -> Result<(), ()> {
    room()?;
    if found(kr, a).await?.iter().any(|(_, s)| s.exact) {
        let t = written(&attrs(&a["application"], TRIAL));
        kr.create_item(label, &t, vec![0u8; value.len()], true).await.map_err(|_| ())?;
        // (One that stays behind is overwritten the next time.)
        if room().is_ok() {
            let _ = kr.delete(&t).await;
        }
    }
    room()?;
    sent.store(true, SeqCst);
    kr.create_item(label, &written(a), value.clone(), true).await.map_err(|_| ())?;
    if kr.search_items(a).await.map_err(|_| ())?.len() > 1 {
        for (i, s) in found(kr, a).await? {
            if s.exact && i.secret().await.map_err(|_| ())?.to_vec() != value {
                i.set_secret(value.clone()).await.map_err(|_| ())?;
            }
        }
    }
    Ok(())
}

/// What became of a change that must not be reported wrongly, such as a new PIN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    Yes,
    /// What was there before still holds.
    No,
    /// The keyring was asked, but didn't say what came of it: the old one or the new one may hold.
    Unclear,
}

/// [Secret::Put] that looks what the keyring has when no good answer came within `wait` (a keyring that
/// is slow may carry the change out after all).
pub async fn keyring_save(app_id: &str, kind: &str, of: Option<(&'static str, &str)>, label: &str, value: Vec<u8>, wait: Duration) -> Saved {
    let sent = AtomicBool::new(false);
    let put = async {
        let _one = ONE.lock().await;
        let mut a = attrs(app_id, kind);
        if let Some((name, v)) = of {
            a.insert(name, v.to_string());
        }
        store(&opened().await?, &a, label, value.clone(), &sent).await
    };
    let answer = tokio::time::timeout(wait, put).await;
    if matches!(answer, Ok(Ok(()))) {
        return Saved::Yes;
    }
    if !sent.load(SeqCst) {
        return Saved::No;
    }
    let now = tokio::time::timeout(READ_BACK_WAIT, keyring_of(app_id, kind, of, Secret::Get)).await.unwrap_or(Err(()));
    what_came_of(now, &value, answer.is_ok())
}

const READ_BACK_WAIT: Duration = Duration::from_secs(5);

/// `now`: what the keyring has. `answered`: it said no. If not, it may still do it.
fn what_came_of(now: Result<Option<Vec<u8>>, ()>, value: &[u8], answered: bool) -> Saved {
    match now {
        Ok(Some(v)) if v == value => Saved::Yes,
        Ok(_) if answered => Saved::No,
        _ => Saved::Unclear,
    }
}

/// Deletes every item that fits. Err: one is still there. (That one of them is gone already is no
/// fault: what counts is what the keyring has afterwards.)
async fn remove(kr: &oo7::Keyring, a: &HashMap<&'static str, String>) -> Result<(), ()> {
    for _ in 0..2 {
        let items = kr.search_items(a).await.map_err(|_| ())?;
        if items.is_empty() {
            return Ok(());
        }
        room()?;
        for i in items {
            let _ = i.delete().await;
        }
    }
    if kr.search_items(a).await.map_err(|_| ())?.is_empty() { Ok(()) } else { Err(()) }
}

/// Runs a keyring call on a thread and a small runtime of its own, so it works from any thread
/// (also the main one) and can't wait for ever. Err: no answer in time.
fn block(app_id: &str, kind: &str, what: Secret) -> Result<Option<Vec<u8>>, ()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let (app_id, kind) = (app_id.to_string(), kind.to_string());
    std::thread::Builder::new()
        .name("ctrl-guard".into())
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                let _ = tx.send(rt.block_on(keyring(&app_id, &kind, what)));
            }
        })
        .map_err(|_| ())?;
    rx.recv_timeout(KEYRING_WAIT).map_err(|_| ())?
}

/// Ok(None): the keyring answered and has no such item. Err: it didn't answer.
fn kr_get(app_id: &str, kind: &str) -> Result<Option<Vec<u8>>, ()> {
    block(app_id, kind, Secret::Get)
}

fn kr_put(app_id: &str, kind: &str, label: &str, value: Vec<u8>) -> bool {
    block(app_id, kind, Secret::Put { label: label.to_string(), value }).is_ok()
}

fn kr_delete(app_id: &str, kind: &str) -> bool {
    block(app_id, kind, Secret::Delete).is_ok()
}

/// What the keyring remembers about an app's lock, next to what the app keeps in its own files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Mark {
    /// An app lock is set.
    pub on: bool,
    /// Wrong PINs in a row.
    pub failed: u32,
    /// Milliseconds of wrong-PIN wait left now.
    pub wait_ms: i64,
}

/// [Mark] as it is in the keyring: with the moment it was written, so a wait goes on while the app is
/// closed and one that has run out doesn't begin again at the next start. (Releases from before this
/// wrote no moment, and skip it when they read this one.)
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct StoredMark {
    on: bool,
    failed: u32,
    /// Left at [at].
    wait_ms: i64,
    /// Milliseconds since the phone started, sleep included. Not the time of day: that can be changed.
    at: i64,
    /// Which start of the phone [at] counts from.
    boot: String,
}

/// Milliseconds since the phone started (sleep included), and which start that was. When either
/// can't be read there is no moment: (0, "").
fn boot_clock() -> (i64, String) {
    moment(std::fs::read_to_string("/proc/uptime").ok(), std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok())
}

fn moment(uptime: Option<String>, boot: Option<String>) -> (i64, String) {
    let at = uptime.and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok()).map(|s| (s * 1000.0) as i64).filter(|at| *at > 0);
    match (at, boot.map(|b| b.trim().to_string()).filter(|b| !b.is_empty())) {
        (Some(at), Some(boot)) => (at, boot),
        _ => (0, String::new()),
    }
}

/// What is left of the wait, and whether the mark has to be written again. How long the phone was off
/// can't be known, so after a restart of the phone (and for a mark without a moment) the wait is
/// served once more in full, from now on; written again, it isn't once more at every start of the app.
fn wait_left(s: &StoredMark, now: i64, boot: &str) -> (i64, bool) {
    if s.wait_ms <= 0 {
        return (0, false);
    }
    if boot.is_empty() || s.boot != boot || s.at <= 0 || now < s.at {
        return (s.wait_ms, true);
    }
    let left = (s.wait_ms - (now - s.at)).max(0);
    (left, left == 0)
}

/// For an app with its own way to the keyring: the bytes to store for `m`.
pub fn mark_bytes(m: &Mark) -> Vec<u8> {
    let (at, boot) = boot_clock();
    serde_json::to_vec(&StoredMark { on: m.on, failed: m.failed, wait_ms: m.wait_ms, at, boot }).unwrap_or_default()
}

/// And what they say now. True: store it again ([mark_bytes]).
pub fn mark_from(bytes: &[u8]) -> Option<(Mark, bool)> {
    let s: StoredMark = serde_json::from_slice(bytes).ok()?;
    let (now, boot) = boot_clock();
    let (wait_ms, rewrite) = wait_left(&s, now, &boot);
    Some((Mark { on: s.on, failed: s.failed, wait_ms }, rewrite))
}

const MARK: &str = "lock-mark";
const PEPPER: &str = "lock-pepper";

/// Ok(None): the keyring has no mark for this app (no lock was ever set with this version).
/// Err: the keyring didn't answer; go by the app's own files.
pub fn mark_load(app_id: &str) -> Result<Option<Mark>, ()> {
    let Some((m, rewrite)) = kr_get(app_id, MARK)?.and_then(|b| mark_from(&b)) else { return Ok(None) };
    if rewrite {
        mark_save(app_id, &m);
    }
    Ok(Some(m))
}

pub fn mark_save(app_id: &str, m: &Mark) -> bool {
    kr_put(app_id, MARK, "App lock state", mark_bytes(m))
}

/// The lock was turned off (with the PIN, or by "Forgot PIN?"). Call it before the app's own files
/// of the lock go. False: the keyring didn't answer, so the lock has to stay as it is; without its
/// files it would come back at the next start with no PIN that opens it.
#[must_use]
pub fn mark_clear(app_id: &str) -> bool {
    kr_delete(app_id, MARK)
}

/// The 32 bytes mixed into the key made from the PIN. `create`: make them when there are none.
/// None: there are none (or the keyring didn't answer); a PIN stored with a pepper can't be
/// checked then.
pub fn pepper(app_id: &str, create: bool) -> Result<Option<[u8; 32]>, ()> {
    match block(app_id, PEPPER, Secret::GetKey)? {
        Some(v) => Ok(<[u8; 32]>::try_from(v.as_slice()).ok()),
        None if create => {
            let mut p = [0u8; 32];
            let mut random = std::fs::File::open("/dev/urandom").map_err(|_| ())?;
            std::io::Read::read_exact(&mut random, &mut p).map_err(|_| ())?;
            block(app_id, PEPPER, Secret::PutNew { label: "App lock pepper".into(), value: p.to_vec() })?;
            // What the keyring has now: should there have been one after all, it stayed.
            block(app_id, PEPPER, Secret::GetKey)?.and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()).map(Some).ok_or(())
        }
        None => Ok(None),
    }
}

pub fn pepper_clear(app_id: &str) {
    kr_delete(app_id, PEPPER);
}

// ---------- Plain HTTP only at home ----------

const LOCAL_SUFFIXES: [&str; 5] = [".lan", ".local", ".home.arpa", ".internal", ".ts.net"];

/// A host that can only be on the user's own network, VPN or tailnet, or this phone itself: a
/// private, link-local, carrier-grade NAT (Tailscale) or loopback address, a name without a dot,
/// or a name ending in .lan, .local, .home.arpa, .internal or .ts.net. Plain HTTP (no TLS) is only
/// acceptable to such a host: anywhere else a password or token would cross the internet readable.
pub fn private_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).trim_end_matches('.').to_lowercase();
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return private_ip(ip);
    }
    if !h.contains('.') {
        return !h.is_empty();
    }
    LOCAL_SUFFIXES.iter().any(|s| h.ends_with(s))
}

pub fn private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            a == 10 || a == 127 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 169 && b == 254) || (a == 100 && (64..=127).contains(&b))
        }
        std::net::IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return private_ip(std::net::IpAddr::V4(v4));
            }
            let s = v.segments();
            v.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `url` may be used: https always, http only to a [private_host].
pub fn plain_http_ok(url: &str) -> bool {
    let u = url.trim();
    let lower = u.to_lowercase();
    if lower.starts_with("https://") {
        return true;
    }
    let Some(rest) = lower.strip_prefix("http://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(end) = host_port.find(']') { &host_port[..=end] } else { host_port.split(':').next().unwrap_or("") };
    private_host(host)
}

// ---------- The phone locks or sleeps ----------

/// Calls `f` (on the main thread) when the phone's screen locks or the phone is about to sleep:
/// the login service's Lock and PrepareForSleep signals and the shell's screen saver. Call once,
/// from the main thread; the subscriptions last as long as the app.
pub fn on_screen_lock(f: impl Fn() + 'static) {
    let f = std::rc::Rc::new(f);
    let f2 = f.clone();
    gio::bus_get(gio::BusType::System, gio::Cancellable::NONE, move |conn| {
        let Ok(conn) = conn else { return };
        let g = f2.clone();
        #[allow(deprecated)]
        conn.signal_subscribe(Some("org.freedesktop.login1"), Some("org.freedesktop.login1.Manager"), Some("PrepareForSleep"), Some("/org/freedesktop/login1"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
            if p.get::<(bool,)>().is_some_and(|(going,)| going) {
                g();
            }
        });
        let g = f2.clone();
        #[allow(deprecated)]
        conn.signal_subscribe(Some("org.freedesktop.login1"), Some("org.freedesktop.login1.Session"), Some("Lock"), None, None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, _| g());
        // Kept for the life of the app.
        std::mem::forget(conn);
    });
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |conn| {
        let Ok(conn) = conn else { return };
        #[allow(deprecated)]
        conn.signal_subscribe(None, Some("org.gnome.ScreenSaver"), Some("ActiveChanged"), Some("/org/gnome/ScreenSaver"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
            if p.get::<(bool,)>().is_some_and(|(active,)| active) {
                f();
            }
        });
        std::mem::forget(conn);
    });
}

// ---------- "Forgot PIN?" ----------

/// Asks for the phone's own password with the system's prompt (polkit, `pkexec /bin/true`).
/// True only when it was given. Without this, "Forgot PIN?" would let anyone holding the
/// unlocked phone remove an app lock.
pub async fn phone_password() -> bool {
    // Test builds: CTRL_TEST_PHONE_PASSWORD=ok|no answers instead of the prompt.
    #[cfg(feature = "testhooks")]
    if let Ok(v) = std::env::var("CTRL_TEST_PHONE_PASSWORD") {
        return v == "ok";
    }
    match gio::Subprocess::newv(&[std::ffi::OsStr::new("pkexec"), std::ffi::OsStr::new("/bin/true")], gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE) {
        Ok(p) => p.wait_check_future().await.is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_private_and_whole() {
        let d = std::env::temp_dir().join(format!("ctrl-guard-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let f = d.join("sub").join("state.json");
        write_private(&f, b"one").unwrap();
        write_private(&f, b"two").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"two");
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(d.join("sub")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read_dir(d.join("sub")).unwrap().count(), 1, "no temporary file stays behind");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        make_private(&f);
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        private_dir(&d.join("other")).unwrap();
        assert_eq!(std::fs::metadata(d.join("other")).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plain_http_only_at_home() {
        // (The 192.168 addresses are written in two parts so that a search for real home addresses in the
        // series' repos stays empty.)
        for ok in ["https://example.org", concat!("http://192.", "168.1.10:8765"), "http://10.0.0.2/x", "http://172.16.4.1", "http://100.101.102.103", "http://nas", "http://nas.lan:8096", "http://box.local", "http://phone.tailnet-1234.ts.net", "http://[fd00::1]:8080/", "http://127.0.0.1:1", "http://[::1]", "HTTP://NAS.LAN", "http://user:pw@nas.lan/"] {
            assert!(plain_http_ok(ok), "{ok}");
        }
        for no in ["http://example.org", "http://8.8.8.8", "http://172.32.0.1", "http://100.128.0.1", "http://[2001:db8::1]/", "ftp://nas.lan", "http://", "http://nas.lan.example.org", concat!("http://192.", "168.1.10.example.org"), "http://nas.lan@example.org/"] {
            assert!(!plain_http_ok(no), "{no}");
        }
        assert!(private_ip(concat!("::ffff:192.", "168.1.1").parse().unwrap()));
        assert!(!private_ip("::ffff:8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn wipe_zeroes() {
        let mut k = [7u8; 32];
        wipe(&mut k);
        assert_eq!(k, [0u8; 32]);
    }

    fn labels(more: &[(&str, &str)]) -> HashMap<String, String> {
        [("application", "a"), ("kind", "token"), ("xdg:content-type", "text/plain")].iter().chain(more).map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn items_are_written_with_the_schema_and_searched_without() {
        let a = attrs("a", "token");
        assert!(!a.contains_key(SCHEMA.0));
        let w = written(&a);
        assert_eq!((w.len(), w[SCHEMA.0].as_str()), (3, "org.freedesktop.Secret.Generic"));
    }

    #[test]
    fn labels_of_another_account_are_not_ours() {
        let a = attrs("a", "token");
        assert_eq!(stamp_of(&labels(&[]), &a, 1, 2), Stamp { exact: true, schema: false, created: 1, modified: 2 });
        assert_eq!(stamp_of(&labels(&[SCHEMA]), &a, 1, 2), Stamp { exact: true, schema: true, created: 1, modified: 2 });
        assert!(!stamp_of(&labels(&[("account", "alice")]), &a, 1, 2).exact);
        let mut one = a.clone();
        one.insert("account", "alice".into());
        assert!(stamp_of(&labels(&[("account", "alice")]), &one, 1, 2).exact);
        assert!(!stamp_of(&labels(&[("account", "bob")]), &one, 1, 2).exact);
    }

    #[test]
    fn of_several_items_the_right_one_first() {
        let s = |schema, created, modified| Stamp { exact: true, schema, created, modified };
        // Taken over (the times are those of the takeover), then changed by an earlier version: also within
        // the same second, and with a clock that was set back.
        for new in [s(false, 9, 9), s(false, 5, 5), s(false, 2, 2)] {
            assert_eq!(newest_first(&[s(true, 5, 5), new]), [1, 0]);
            assert_eq!(newest_first(&[new, s(true, 5, 5)]), [0, 1]);
            // A key that is only made when there is none: the first one made.
            assert_eq!(oldest_first(&[new, s(true, 5, 5)]), [1, 0]);
        }
        // Two with the same labels.
        assert_eq!(newest_first(&[s(true, 5, 6), s(true, 5, 8)]), [1, 0]);
        assert_eq!(oldest_first(&[s(true, 7, 7), s(true, 5, 8)]), [1, 0]);
        // Another account's only when there is none with just our labels.
        let other = Stamp { exact: false, ..s(false, 1, 99) };
        assert_eq!(newest_first(&[other, s(true, 5, 5)]), [1]);
        assert_eq!(oldest_first(&[other, s(true, 5, 5)]), [1]);
        assert_eq!(newest_first(&[other]), [0]);
        assert!(newest_first(&[]).is_empty());
    }

    #[test]
    fn nothing_is_changed_without_room() {
        assert!(enough(Some(ROOM)) && enough(Some(u64::MAX)));
        assert!(!enough(Some(ROOM - 1)) && !enough(Some(0)) && !enough(None));
        let d = std::env::temp_dir().join(format!("ctrl-room-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(keyring_folder(&d), d);
        assert_eq!(keyring_folder(&d.join("not/there")), d);
        std::fs::create_dir(d.join("keyrings")).unwrap();
        assert_eq!(keyring_folder(&d), d.join("keyrings"));
        assert!(free_at(&d).is_some() && free_at(&d.join("not")).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_change_without_a_good_answer() {
        let (old, new) = (|| Ok(Some(b"old".to_vec())), || Ok(Some(b"new".to_vec())));
        for answered in [true, false] {
            assert_eq!(what_came_of(new(), b"new", answered), Saved::Yes);
            assert_eq!(what_came_of(Err(()), b"new", answered), Saved::Unclear);
        }
        // It said no, and the old one is there. Without an answer it may still come.
        assert_eq!(what_came_of(old(), b"new", true), Saved::No);
        assert_eq!(what_came_of(old(), b"new", false), Saved::Unclear);
        assert_eq!(what_came_of(Ok(None), b"new", true), Saved::No);
    }

    #[test]
    fn mark_round_trip() {
        let m = Mark { on: true, failed: 3, wait_ms: 30_000 };
        let j = serde_json::to_vec(&m).unwrap();
        assert_eq!(serde_json::from_slice::<Mark>(&j).unwrap(), m);
        assert_eq!(serde_json::from_slice::<Mark>(b"{}").unwrap(), Mark::default());
    }

    fn stored(wait_ms: i64, at: i64, boot: &str) -> StoredMark {
        StoredMark { on: true, failed: 5, wait_ms, at, boot: boot.into() }
    }

    #[test]
    fn a_wait_goes_on_while_the_app_is_closed() {
        let s = stored(30_000, 100_000, "a");
        assert_eq!(wait_left(&s, 100_000, "a"), (30_000, false));
        assert_eq!(wait_left(&s, 112_000, "a"), (18_000, false));
        // Closing and opening again and again makes it neither shorter nor longer.
        for t in (100_000..130_000).step_by(1_000) {
            assert_eq!(wait_left(&s, t, "a").0, 130_000 - t);
        }
    }

    #[test]
    fn a_wait_that_ran_out_does_not_begin_again() {
        let s = stored(30_000, 100_000, "a");
        assert_eq!(wait_left(&s, 130_000, "a"), (0, true));
        assert_eq!(wait_left(&s, 9_000_000, "a"), (0, true));
        // Written again as over: also not after a restart of the phone.
        assert_eq!(wait_left(&stored(0, 9_000_000, "a"), 5_000, "b"), (0, false));
    }

    #[test]
    fn a_restart_of_the_phone_does_not_shorten_a_wait() {
        let s = stored(30_000, 100_000, "a");
        // Another start of the phone, whatever its clock says: in full, once.
        for now in [0, 50_000, 100_000, 9_000_000] {
            assert_eq!(wait_left(&s, now, "b"), (30_000, true));
        }
        let again = stored(30_000, 4_000, "b");
        assert_eq!(wait_left(&again, 14_000, "b"), (20_000, false));
        assert_eq!(wait_left(&again, 34_000, "b"), (0, true));
        // A clock that ran back, or a start that can't be told apart.
        assert_eq!(wait_left(&s, 99_999, "a"), (30_000, true));
        assert_eq!(wait_left(&stored(30_000, 0, ""), 90_000, ""), (30_000, true));
    }

    #[test]
    fn a_moment_that_could_not_be_read_ends_no_wait() {
        let s = |t: &str| Some(t.to_string());
        assert_eq!(moment(s("1234.56 99.0\n"), s("a-b-c\n")), (1_234_560, "a-b-c".into()));
        for (up, boot) in [(None, s("a")), (s(""), s("a")), (s("x y"), s("a")), (s("0.00 0.00"), s("a")), (s("12.0 1.0"), None), (s("12.0 1.0"), s("\n"))] {
            assert_eq!(moment(up, boot), (0, String::new()));
        }
        // Written without a moment: in full at the next start, also next to a real start of the phone.
        assert_eq!(wait_left(&stored(30_000, 0, ""), 9_000_000, "a"), (30_000, true));
        assert_eq!(wait_left(&stored(30_000, 0, "a"), 9_000_000, "a"), (30_000, true));
        // Not readable now.
        assert_eq!(wait_left(&stored(30_000, 100_000, "a"), 0, ""), (30_000, true));
    }

    #[test]
    fn marks_of_other_releases() {
        // From before the moment was kept: the wait once in full.
        let (m, rewrite) = mark_from(br#"{"on":true,"failed":5,"wait_ms":30000}"#).unwrap();
        assert_eq!((m, rewrite), (Mark { on: true, failed: 5, wait_ms: 30_000 }, true));
        assert_eq!(mark_from(br#"{"on":true,"failed":2,"wait_ms":0}"#).unwrap(), (Mark { on: true, failed: 2, wait_ms: 0 }, false));
        // An older release reads what this one writes.
        let m = Mark { on: true, failed: 6, wait_ms: 60_000 };
        assert_eq!(serde_json::from_slice::<Mark>(&mark_bytes(&m)).unwrap(), m);
        let (back, rewrite) = mark_from(&mark_bytes(&m)).unwrap();
        assert!(back.on && back.failed == 6 && !rewrite && (55_000..=60_000).contains(&back.wait_ms), "{back:?}");
        assert!(mark_from(b"not json").is_none());
    }
}
