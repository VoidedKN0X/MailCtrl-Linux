// SPDX-License-Identifier: GPL-3.0-only
//! Data files that can't be read are not empty ones. Shared by the Ctrl apps for Linux: the same file in
//! each of them (~/ctrl-tools/linux-shared/intact.rs), so change it there.
//!
//! Data and settings: [load], [parse] (for files that are decrypted first) and [write].
//! - Only "not found" means there is no file. One that is there and can't be opened is left alone:
//!   [write] refuses it for as long as the app runs.
//! - A file that doesn't parse is copied as it is (sealed ones stay sealed) to
//!   `<name>.unreadable-<date>` first, private to you and never over an earlier copy. Then a row or
//!   field that can't be read costs only itself. Without the copy nothing is written over it either.
//! - [complete] is false while such a copy exists: what is missing may only be unread, so nothing is
//!   cleaned up, deleted or synced away because of it.
//! - [take_notice] is true once, for the window that tells you. [forget] removes the copies.
//! - Something that must never be replaced by a new one (an identity): [load_or_leave].
//!
//! The app lock's file: [load_lock], [save_lock], [save_lock_by_pin], [lock_off], and [Lock::start] for what
//! may show.
//! - It has a second copy, `<name>.copy`, written first. Both carry a number that goes up with every save:
//!   the newer one holds.
//! - A file that is damaged or gone never leaves the app open, and only the right PIN ([save_lock_by_pin])
//!   or [lock_off] writes it again. Until then the PIN is checked against the copy, and wrong ones are
//!   counted there; without a copy, in `<name>.tries`.
//! - One writer at a time, across processes; each save starts from what is there now. Reading never waits.
//! - "Off" is written down as well: a file that is gone is no proof that there was no lock.
//! - [Start::Open] is what the files say. The app still asks the keyring's mark afterwards, as before: a file
//!   that somebody replaced with an "off" one looks good.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

/// What was found in a file's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    Good,
    /// There, but not (all of it) understood. An empty file counts as this: the apps never write one, a
    /// power cut can leave one. Also when most of it was rescued.
    Damaged,
    /// There, but it couldn't be opened, or no copy could be made. Nothing is written over it.
    Untouchable,
}

impl State {
    /// The values may not be what was saved. Of a file that says whether a lock is on: never "off".
    pub fn suspect(self) -> bool {
        matches!(self, State::Damaged | State::Untouchable)
    }
}

/// Files that aren't written to any more in this run.
static KEPT_OFF: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
/// Something to tell that couldn't be written down.
static UNTOLD: AtomicBool = AtomicBool::new(false);
const NOTICE: &str = "unreadable.notice";
const MARK: &str = ".unreadable-";
const COPY: &str = ".copy";
const TRIES: &str = ".tries";
const WRITER: &str = ".writer";
/// How long a save waits for another process that is saving.
const PATIENCE: std::time::Duration = std::time::Duration::from_millis(1500);

fn kept_off() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
    KEPT_OFF.lock().unwrap_or_else(|e| e.into_inner())
}

/// Nothing is written to [path] any more in this run.
fn keep_off(path: &Path) -> State {
    if kept_off().insert(path.into()) {
        UNTOLD.store(true, Ordering::SeqCst);
    }
    State::Untouchable
}

/// A JSON file; the defaults for what isn't there.
pub fn load<T: DeserializeOwned + Serialize + Default>(path: &Path) -> T {
    load_checked(path).0
}

pub fn load_checked<T: DeserializeOwned + Serialize + Default>(path: &Path) -> (T, State) {
    match bytes(path) {
        Ok(Some(b)) => parse(path, &b),
        Ok(None) => (T::default(), State::Missing),
        Err(_) => (T::default(), State::Untouchable),
    }
}

/// Like [load_checked], for what may never be replaced by a new one: unless it is good or missing, nothing
/// is written over it in this run, though a copy is there.
pub fn load_or_leave<T: DeserializeOwned + Serialize + Default>(path: &Path) -> (T, State) {
    let (v, s) = load_checked(path);
    if s.suspect() {
        keep_off(path);
    }
    (v, s)
}

/// What is in [path] (None: no such file), for files that are decrypted before [parse].
pub fn bytes(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    read(path).inspect_err(|_| _ = keep_off(path))
}

fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut looks = 0;
    loop {
        looks += 1;
        match std::fs::read(path) {
            Ok(b) => return Ok(Some(b)),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            Err(_) if path.symlink_metadata().is_err() => return Ok(None),
            // It came between the two looks, saved for the first time by somebody else: read again. Or it is a link
            // that leads nowhere: there, but can't be read.
            Err(e) if looks == 3 => return Err(e),
            Err(_) => {}
        }
    }
}

/// Reads [json], the (decrypted) content of [path].
pub fn parse<T: DeserializeOwned + Serialize + Default>(path: &Path, json: &[u8]) -> (T, State) {
    if let Ok(v) = serde_json::from_slice(json) {
        return (v, State::Good);
    }
    let state = damaged(path);
    let v = serde_json::from_slice::<Value>(json).ok().and_then(|v| readable(&v)).unwrap_or_default();
    (v, state)
}

/// [path] can't be read (also: can't be decrypted though the key is there): keeps a copy of it.
pub fn damaged(path: &Path) -> State {
    match std::fs::read(path).and_then(|b| copy_aside(path, &b)) {
        Ok(()) => State::Damaged,
        Err(_) => keep_off(path),
    }
}

fn copy_aside(path: &Path, content: &[u8]) -> std::io::Result<()> {
    // The same damage as before, not written over since: kept and told already.
    if copies(path)?.iter().any(|c| std::fs::read(c).is_ok_and(|b| b == content)) {
        return Ok(());
    }
    let first = sibling(path, &format!("{MARK}{}", stamp()));
    let mut to = first.clone();
    for n in 2.. {
        if !to.try_exists()? {
            break;
        }
        to = sibling(&first, &format!("-{n}"));
    }
    replace(&to, content)?;
    if replace(&path.with_file_name(NOTICE), b"1").is_err() {
        UNTOLD.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// The copies kept of [path].
fn copies(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Ok(vec![]) };
    let start = format!("{}{MARK}", name.to_string_lossy());
    let mut v = vec![];
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let n = e.file_name().to_string_lossy().into_owned();
        // (A copy that was cut off is no copy.)
        if n.starts_with(&start) && !n.ends_with(".tmp") {
            v.push(e.path());
        }
    }
    Ok(v)
}

/// Whether everything that was ever in [path] is known. False: something may only be unread, so nothing is
/// to be deleted or synced away because it isn't in the list. It stays false until the copy goes ([forget]),
/// so it is for holding back what deletes, not for stopping a sync as a whole.
pub fn complete(path: &Path) -> bool {
    !kept_off().contains(path) && copies(path).map_or_else(|e| e.kind() == ErrorKind::NotFound, |c| c.is_empty())
}

/// Replaces [path] in one step, readable only by you: a temporary file, on the disk, then renamed. Refused
/// for a file that is there but couldn't be read. A link stays a link: what it leads to is replaced.
pub fn write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if kept_off().contains(path) {
        return Err(std::io::Error::new(ErrorKind::PermissionDenied, "couldn't be read, so it isn't written over"));
    }
    replace(path, content)
}

fn replace(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut path = path.to_path_buf();
    for _ in 0..8 {
        let Ok(to) = std::fs::read_link(&path) else { break };
        path = path.parent().map_or_else(|| to.clone(), |d| d.join(&to));
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
    if !dir.is_dir() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    }
    // Two threads writing the same file each have their own.
    static N: AtomicU32 = AtomicU32::new(0);
    let tmp = sibling(&path, &format!(".{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let done = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(content)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if done.is_ok() {
        // The new name survives a power cut as well.
        sync(&dir);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

fn sync(dir: &Path) {
    let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
}

/// Removes [path]; also fine when it isn't there.
fn remove(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => {
            path.parent().inspect(|d| sync(d));
            true
        }
        Err(e) => e.kind() == ErrorKind::NotFound,
    }
}

/// True once after something in [dir] couldn't be read, whoever found it (the window or a background
/// process): the window then says so.
pub fn take_notice(dir: &Path) -> bool {
    let noted = std::fs::remove_file(dir.join(NOTICE)).is_ok();
    UNTOLD.swap(false, Ordering::SeqCst) || noted
}

/// Signing out and "Forgot PIN?", after the files themselves are gone: the copies of unreadable ones in [dir]
/// go too, and what a cut-off [write] left there. What couldn't be read before and is gone now may be written
/// again. False: something is left.
pub fn forget(dir: &Path) -> bool {
    let list = match std::fs::read_dir(dir) {
        Ok(l) => l,
        Err(e) => return e.kind() == ErrorKind::NotFound,
    };
    let mut all = true;
    for e in list {
        let Ok(e) = e else {
            all = false;
            continue;
        };
        let n = e.file_name().to_string_lossy().into_owned();
        if n.contains(MARK) || n == NOTICE || unfinished(&n) {
            all &= remove(&e.path());
        }
    }
    kept_off().retain(|p| p.parent() != Some(dir) || p.symlink_metadata().is_ok());
    all
}

/// "name.<process>-<number>.tmp", as [replace] makes them.
fn unfinished(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_suffix(".tmp").and_then(|n| n.rsplit_once('.')).and_then(|(_, x)| x.split_once('-')).is_some_and(|(a, b)| digits(a) && digits(b))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut n = path.file_name().unwrap_or_default().to_os_string();
    n.push(suffix);
    path.with_file_name(n)
}

/// "20261225-043501" (UTC).
fn stamp() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let z = s.div_euclid(86_400) + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    let t = s.rem_euclid(86_400);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", t / 3600, t / 60 % 60, t % 60)
}

// ---------- The app lock's file ----------

/// The lock as it was saved.
pub struct Lock<T> {
    /// The newer of the file and its copy; when the file isn't good, the copy; else what could be read.
    pub value: T,
    /// How the file itself was found ([State::Damaged] also when it can't be opened).
    pub state: State,
    /// The file isn't good, and [Lock::value] is the copy's: the PIN can be checked.
    pub from_copy: bool,
    /// Wrong PINs that were counted while there was neither a good file nor a copy: the larger count and the
    /// longer wait of this and [Lock::value] are the ones that hold.
    pub tries: Option<T>,
}

/// What may show at the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Open,
    /// The lock page, with the PIN.
    Locked,
    /// Nothing of the app until the keyring has answered: "a lock is on record" is the lock page, "none"
    /// opens (and [lock_off] writes that down). No answer: a page that says so, with "Try again".
    AskKeyring,
}

impl<T> Lock<T> {
    /// [on]: what [Lock::value] says. [used]: the app has data from before, so this isn't its first start.
    pub fn start(&self, on: bool, used: bool) -> Start {
        match self.state {
            _ if on && (self.from_copy || self.state == State::Good) => Start::Locked,
            State::Good => Start::Open,
            State::Missing if !used && !self.from_copy && self.tries.is_none() => Start::Open,
            _ => Start::AskKeyring,
        }
    }
}

/// The key of the number that goes up.
const NUMBER: &str = "saved_no";

/// A whole, good record, and its number. None as the number: written by a version before this.
fn record<T: DeserializeOwned>(json: &[u8]) -> Option<(T, Option<u64>)> {
    let n = serde_json::from_slice::<Value>(json).ok()?.get(NUMBER).and_then(Value::as_u64);
    Some((serde_json::from_slice(json).ok()?, n))
}

/// The lock, and the highest number so far. Doesn't change anything and doesn't wait.
fn look<T: DeserializeOwned + Serialize + Default>(path: &Path) -> (Lock<T>, u64) {
    let other = |suffix| std::fs::read(sibling(path, suffix)).ok().and_then(|b| record::<T>(&b));
    let (copy, tries) = (other(COPY), other(TRIES));
    let top = [&copy, &tries].into_iter().flatten().filter_map(|(_, n)| *n).max().unwrap_or(0);
    let (state, json) = match read(path) {
        Ok(Some(b)) => (State::Damaged, b),
        Ok(None) => (State::Missing, vec![]),
        Err(_) => (State::Damaged, vec![]),
    };
    if let Some((file, n)) = record::<T>(&json) {
        // Without a number it comes from an older version that doesn't know the copy: then it is the newer one.
        let value = match (copy, n) {
            (Some((c, Some(cn))), Some(n)) if cn > n => c,
            _ => file,
        };
        return (Lock { value, state: State::Good, from_copy: false, tries: None }, top.max(n.unwrap_or(0)));
    }
    let tries = tries.map(|(t, _)| t);
    if let Some((value, _)) = copy {
        return (Lock { value, state, from_copy: true, tries }, top);
    }
    let value = serde_json::from_slice::<Value>(&json).ok().and_then(|v| readable(&v)).unwrap_or_default();
    (Lock { value, state, from_copy: false, tries }, top)
}

pub fn load_lock<T: DeserializeOwned + Serialize + Default>(path: &Path) -> Lock<T> {
    look(path).0
}

fn numbered<T: Serialize>(v: &T, n: u64) -> std::io::Result<Vec<u8>> {
    let mut v = serde_json::to_value(v)?;
    v.as_object_mut().ok_or(ErrorKind::InvalidInput)?.insert(NUMBER.into(), n.into());
    Ok(serde_json::to_vec(&v)?)
}

/// One writer at a time, across processes too. Never waits for long: a process that hangs would hold up all.
fn writer(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(d) = path.parent().filter(|d| !d.is_dir()) {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(sibling(path, WRITER))?;
    let until = std::time::Instant::now() + PATIENCE;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(std::fs::TryLockError::WouldBlock) => return Err(ErrorKind::TimedOut.into()),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// The copy first, then the file. The copy alone is enough: it is the newer one, so what the app says and what
/// holds are the same, and the next save brings the file up to date. An error: what was there before holds.
fn save_both<T: DeserializeOwned>(path: &Path, json: &[u8]) -> std::io::Result<()> {
    let copy = sibling(path, COPY);
    if replace(&copy, json).is_err() {
        replace(path, json)?;
        // (Older than the file now. Not before: it may be the only one that is good.)
        remove(&copy);
        return Ok(());
    }
    let Err(e) = replace(path, json) else { return Ok(()) };
    // A file without a number, by an older version, would go before the copy.
    let unnumbered = std::fs::read(path).is_ok_and(|b| record::<T>(&b).is_some_and(|(_, n)| n.is_none()));
    if unnumbered {
        remove(&copy);
        return Err(e);
    }
    Ok(())
}

/// Changes the lock without a PIN: a wrong one is counted, the fingerprint opened it, the keyring knows of
/// more wrong ones. [change] gets the lock as it is now. A file that isn't good is left as it is. Never turns
/// the lock off: a value that isn't [on] is refused.
///
/// An error while counting a wrong PIN: it isn't counted, so don't take another one before this works.
pub fn save_lock<T: DeserializeOwned + Serialize + Default>(path: &Path, on: impl Fn(&T) -> bool, change: impl FnOnce(&mut T)) -> std::io::Result<()> {
    let _one = writer(path)?;
    let (l, top) = look::<T>(path);
    let (state, from_copy) = (l.state, l.from_copy);
    // (Without a file and a copy, only the counting is of use: it goes on from the last one.)
    let mut v = match l.tries {
        Some(t) if !from_copy && state != State::Good => t,
        _ => l.value,
    };
    change(&mut v);
    let json = numbered(&v, top + 1)?;
    match state {
        State::Good if !on(&v) => Err(std::io::Error::new(ErrorKind::InvalidInput, "only lock_off turns the lock off")),
        State::Good => save_both::<T>(path, &json),
        _ if from_copy && on(&v) => replace(&sibling(path, COPY), &json),
        _ => replace(&sibling(path, TRIES), &json),
    }
}

/// Saves the lock after the right PIN, or with a new one: the file too, whatever was in its place.
pub fn save_lock_by_pin<T: DeserializeOwned + Serialize + Default>(path: &Path, on: impl Fn(&T) -> bool, change: impl FnOnce(&mut T)) -> std::io::Result<()> {
    let _one = writer(path)?;
    let (l, top) = look::<T>(path);
    let mut v = l.value;
    change(&mut v);
    if !on(&v) {
        return Err(std::io::Error::new(ErrorKind::InvalidInput, "only lock_off turns the lock off"));
    }
    save_both::<T>(path, &numbered(&v, top + 1)?)?;
    remove(&sibling(path, TRIES));
    Ok(())
}

/// The lock is turned off with the PIN, or the keyring says that there never was one: [off] says so. The
/// keyring's mark goes before this. Ended halfway, the lock is either still on, with its PIN, or off.
pub fn lock_off<T: DeserializeOwned + Serialize + Default>(path: &Path, off: &T) -> std::io::Result<()> {
    let _one = writer(path)?;
    let (_, top) = look::<T>(path);
    replace(path, &numbered(off, top + 1)?)?;
    // (Both together: what is left of them is older than the file, so it doesn't count.)
    if remove(&sibling(path, COPY)) & remove(&sibling(path, TRIES)) { Ok(()) } else { Err(std::io::Error::other("a copy is still there")) }
}

/// "Forgot PIN?", as the very last step: nothing of the lock stays. False: something is left.
pub fn forget_lock(path: &Path) -> bool {
    // (The file goes last: as long as it is there, it says whether there is a lock.)
    remove(&sibling(path, TRIES)) && remove(&sibling(path, COPY)) && remove(path) && remove(&sibling(path, WRITER))
}

// ---------- Row by row, field by field ----------

/// All of [v] that fits into a `T`.
fn readable<T: DeserializeOwned + Serialize + Default>(v: &Value) -> Option<T> {
    let base = serde_json::to_value(T::default()).unwrap_or_default();
    // Read from the text again: some types (a number as a map's key) only read back from text.
    let read = |x: &Value| serde_json::from_slice::<T>(&serde_json::to_vec(x).ok()?).ok();
    read(&fits(v, &base, &|x| read(x).is_some(), 6)?)
}

/// [v] without the parts that make [test] fail; None when nothing is left that passes. Each part is tried
/// on its own, with [base] for the others, so a long list stays quick.
fn fits(v: &Value, base: &Value, test: &dyn Fn(&Value) -> bool, deep: usize) -> Option<Value> {
    if test(v) {
        return Some(v.clone());
    }
    if deep == 0 {
        return None;
    }
    let out = match v {
        Value::Object(o) => {
            let start: Map<String, Value> = base.as_object().cloned().unwrap_or_default();
            let with = |m: &Map<String, Value>, k: &str, y: &Value| {
                let mut m = m.clone();
                m.insert(k.into(), y.clone());
                Value::Object(m)
            };
            if !test(&Value::Object(start.clone())) {
                // Some fields have to be there: one bad field is looked for among all the others.
                return o.iter().find_map(|(k, x)| {
                    let y = fits(x, &Value::Null, &|y| test(&with(o, k, y)), deep - 1);
                    let mut rest = o.clone();
                    match y {
                        Some(y) => rest.insert(k.clone(), y),
                        None => rest.remove(k),
                    };
                    Some(Value::Object(rest)).filter(test)
                });
            }
            let mut out = start.clone();
            for (k, x) in o {
                if let Some(y) = fits(x, start.get(k).unwrap_or(&Value::Null), &|y| test(&with(&start, k, y)), deep - 1) {
                    out.insert(k.clone(), y);
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().filter_map(|x| fits(x, &Value::Null, &|y| test(&Value::Array(vec![y.clone()])), deep - 1)).collect()),
        _ => return None,
    };
    test(&out).then_some(out)
}

#[cfg(test)]
#[path = "intact-test.rs"]
mod tests;
