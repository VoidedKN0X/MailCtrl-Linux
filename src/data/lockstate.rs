// SPDX-License-Identifier: GPL-3.0-only
//! Whether the app lock is on, and its wrong PINs and waits, in lock.json. Shared by the Ctrl apps for Linux:
//! the same file in each of them (~/ctrl-tools/linux-shared/lockstate.rs), so change it there. On top of
//! intact.rs (a second copy; never off because a file is damaged or gone) and guard.rs's [Mark].
//!
//! - An app says for its own record ([Record]) whether it is on and where the counters are.
//! - The switch may have been in the settings before ([LockFile::new]): it is taken over once from good
//!   settings. Until lock.json has it, the settings are what holds.
//! - A full phone: the right PIN opens all the same ([LockFile::by_pin] says it couldn't be saved), and a wrong
//!   one that couldn't be counted on the disk is counted in memory and waited out.
//!
//! All times are in milliseconds here, whatever the app's record has.

use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

use serde::{Serialize, de::DeserializeOwned};

use super::guard::Mark;
use super::intact::{self, Lock, Start, State};

/// The wrong PINs in a row, and the wait after them.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Counter {
    pub failed: u32,
    /// Left at [base], in the start of the phone that [boot] names.
    pub wait: i64,
    pub base: i64,
    pub boot: String,
}

/// What an app keeps in lock.json. The default is "off", with nothing counted.
pub trait Record: Serialize + DeserializeOwned + Default {
    /// None: written by a version that kept the switch in the settings.
    fn on(&self) -> Option<bool>;
    /// Where the switch is a field of its own. A record that is on because it holds the PIN's key stays as
    /// it is.
    fn turn_on(&mut self) {}
    /// The default, with "off" said when that is a field of its own.
    fn off() -> Self {
        Self::default()
    }
    fn counter(&self) -> Counter;
    fn set_counter(&mut self, c: Counter);
    /// The PIN was given now.
    fn pin_used(&mut self, now: i64, boot: String);
}

fn is_on<R: Record>(s: &R) -> bool {
    s.on() == Some(true)
}

/// What couldn't be written down (a full phone), for as long as the app runs.
#[derive(Default)]
struct Memory {
    failed: u32,
    until: i64,
    /// When a wait from before the phone's restart was first seen.
    seen: Option<i64>,
}

const UNKNOWN: u8 = 0;
const ON: u8 = 1;
const OFF: u8 = 2;
/// A wrong PIN that couldn't be counted on the disk is waited out for this long.
const UNCOUNTED_WAIT: i64 = 30_000;
/// While a wait counts down it is written again this often (and when it ends).
const CHECKPOINT: i64 = 30_000;

/// The switch in the settings, and how the settings were found. Settings without the switch don't say
/// anything: (false, [State::Missing]). While [LockFile::status] is [Start::AskKeyring] the app saves no
/// settings, or the switch's default would look like an "off" that somebody chose; otherwise it goes on
/// writing the switch as it is, for an older version that may be installed again.
pub type OldSwitch = fn() -> (bool, State);

pub struct LockFile<R> {
    path: PathBuf,
    settings: Option<OldSwitch>,
    used: bool,
    now: fn() -> i64,
    boot: fn() -> String,
    /// What the keyring said in this run, when the files can't say it.
    known: AtomicU8,
    memory: Mutex<Memory>,
    /// Taking the switch over never crosses with setting a PIN.
    one: Mutex<()>,
    record: PhantomData<fn() -> R>,
}

impl<R: Record> LockFile<R> {
    /// Made once, at the start, before the app writes anything.
    /// [settings]: where the switch was before (None: always in lock.json). [used]: the app has data from
    /// before, going by files that every earlier version made, not by lock.json. [now]: milliseconds since the
    /// phone started; [boot]: which start that was.
    pub fn new(path: PathBuf, settings: Option<OldSwitch>, used: bool, now: fn() -> i64, boot: fn() -> String) -> Self {
        LockFile { path, settings, used, now, boot, known: AtomicU8::new(UNKNOWN), memory: Mutex::default(), one: Mutex::new(()), record: PhantomData }
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn load(&self) -> Lock<R> {
        intact::load_lock(&self.path)
    }

    /// The switch as lock.json (or its copy) has it. None: it isn't there yet, or can't be read.
    fn written(l: &Lock<R>) -> Option<bool> {
        l.value.on().filter(|_| l.state == State::Good || l.from_copy)
    }

    pub fn status(&self) -> Start {
        if self.known.load(SeqCst) == ON {
            return Start::Locked;
        }
        let l = self.load();
        let s = match Self::written(&l) {
            Some(on) => l.start(on, true),
            // What could be rescued of a damaged file says "on".
            None if is_on(&l.value) => Start::Locked,
            None => match self.settings.map_or_else(|| (false, l.state), |f| f()) {
                (true, _) => Start::Locked,
                // A damaged lock.json: there was a lock at some time.
                _ if l.state.suspect() || l.tries.is_some() => Start::AskKeyring,
                (false, State::Good) => Start::Open,
                (false, State::Missing) if l.state == State::Missing && !self.used => Start::Open,
                _ => Start::AskKeyring,
            },
        };
        if s == Start::AskKeyring && self.known.load(SeqCst) == OFF { Start::Open } else { s }
    }

    /// The record, with the larger count and wait of what was counted while the file couldn't be read.
    pub fn state(&self) -> R {
        let l = self.load();
        let mut s = l.value;
        if let Some(t) = l.tries {
            let (mut c, t) = (s.counter(), t.counter());
            let failed = c.failed.max(t.failed);
            if t.wait > c.wait {
                c = t;
            }
            s.set_counter(Counter { failed, ..c });
        }
        s
    }

    /// Changes something without a PIN. False: it couldn't be written, or the lock is off (this never turns
    /// it on).
    pub fn change(&self, f: impl FnOnce(&mut R)) -> bool {
        if self.status() == Start::Open {
            return false;
        }
        intact::save_lock(&self.path, is_on, |s: &mut R| {
            s.turn_on();
            f(s);
        })
        .is_ok()
    }

    fn set_counter(&self, f: impl FnOnce(&mut Counter)) -> bool {
        self.change(|s| {
            let mut c = s.counter();
            f(&mut c);
            s.set_counter(c);
        })
    }

    /// The right PIN was given, or a new one set ([set] puts what belongs to it in the record): the wrong ones
    /// are over. False: it couldn't be written.
    pub fn by_pin(&self, set: impl FnOnce(&mut R)) -> bool {
        let _one = self.one.lock();
        let (now, boot) = ((self.now)(), (self.boot)());
        let saved = intact::save_lock_by_pin(&self.path, is_on, |s: &mut R| {
            s.set_counter(Counter::default());
            s.pin_used(now, boot);
            s.turn_on();
            set(s);
        })
        .is_ok();
        *self.memory() = Memory::default();
        if saved {
            self.known.store(UNKNOWN, SeqCst);
            self.drop_kept();
        }
        saved
    }

    /// "Off" is written down. The keyring's mark goes before this. False: the lock is still on, so the mark
    /// has to come back ([LockFile::mark]).
    #[must_use]
    pub fn turn_off(&self) -> bool {
        let _one = self.one.lock();
        self.write_off()
    }

    fn write_off(&self) -> bool {
        let off = intact::lock_off(&self.path, &R::off()).is_ok() || {
            // (Only a copy that couldn't be removed: it is older, so it doesn't count.)
            let l = self.load();
            l.state == State::Good && l.value.on() == Some(false)
        };
        if off {
            self.known.store(OFF, SeqCst);
            *self.memory() = Memory::default();
        }
        off
    }

    /// "Forgot PIN?", after everything else.
    pub fn forget(&self) -> bool {
        self.drop_kept() & intact::forget_lock(&self.path)
    }

    /// Before "off" replaces them: a damaged lock.json and a damaged second copy may each still have a key in
    /// them, so what is there of them is kept ([LockFile::lost]). False: that couldn't be done.
    fn keep_damaged(&self) -> bool {
        let l = self.load();
        // (Next to a good file the second copy is older and doesn't count; it can be read when [l] is from it.)
        let copy = l.state != State::Good && !l.from_copy && self.copy().exists();
        let file = !l.state.suspect() || intact::damaged(&self.path) == State::Damaged;
        file & (!copy || intact::damaged(&self.copy()) == State::Damaged)
    }

    /// lock.json was damaged and the keyring knew of no lock, so the lock is off now. The window says so
    /// after [intact::take_notice], and that a PIN has to be set again; what the lock sealed can't be opened
    /// (that isn't the same as empty). Until then, or "Forgot PIN?", a copy of the file is kept.
    pub fn lost(&self) -> bool {
        !intact::complete(&self.path) || !intact::complete(&self.copy())
    }

    /// What was kept of a damaged lock.json goes. False: some of it is left.
    fn drop_kept(&self) -> bool {
        let (Some(dir), Some(name)) = (self.path.parent(), self.path.file_name()) else { return true };
        let start = [".unreadable-", ".copy.unreadable-"].map(|e| format!("{}{e}", name.to_string_lossy()));
        let Ok(list) = std::fs::read_dir(dir) else { return !dir.exists() };
        let mut all = true;
        for e in list.flatten().filter(|e| start.iter().any(|s| e.file_name().to_string_lossy().starts_with(s))) {
            all &= std::fs::remove_file(e.path()).is_ok();
        }
        all
    }

    /// The keyring answered: [mark] is what it knows about the lock, [pin_kept] whether it still keeps what
    /// a PIN is checked with (a lock from before there was a mark). True when the lock is on because of it.
    pub fn settle(&self, mark: Option<&Mark>, pin_kept: bool) -> bool {
        let one = self.one.lock();
        let before = self.status();
        let mut turned_on = false;
        match mark.filter(|m| m.on) {
            Some(m) => {
                turned_on = before != Start::Locked;
                if turned_on {
                    self.known.store(ON, SeqCst);
                }
                let (now, boot) = ((self.now)(), (self.boot)());
                let c = self.state().counter();
                if m.failed > c.failed || m.wait_ms > c.wait.max(0) {
                    self.set_counter(|c| {
                        c.failed = c.failed.max(m.failed);
                        if m.wait_ms > c.wait.max(0) {
                            (c.wait, c.base, c.boot) = (m.wait_ms, now, boot);
                        }
                    });
                }
            }
            None => match before {
                Start::Locked => {}
                Start::AskKeyring if pin_kept => {
                    self.known.store(ON, SeqCst);
                    turned_on = true;
                }
                // (When it can't be written down, the answer holds for this run.)
                Start::AskKeyring => {
                    self.known.store(OFF, SeqCst);
                    if self.keep_damaged() {
                        self.write_off();
                    }
                }
                Start::Open => {
                    let again = Self::written(&self.load()).is_none() || !self.has_number() || self.copy().exists();
                    if again && self.keep_damaged() {
                        self.write_off();
                    }
                }
            },
        }
        drop(one);
        self.take_over();
        turned_on
    }

    /// Call at the start, also without an answer from the keyring: when the lock is on, lock.json says so,
    /// and has its copy (also when a version that doesn't know the copy wrote it since).
    pub fn take_over(&self) {
        if self.status() == Start::Locked && (Self::written(&self.load()) != Some(true) || !self.has_number() || !self.copy().exists()) {
            self.change(|_| {});
        }
    }

    fn copy(&self) -> PathBuf {
        self.path.with_file_name(format!("{}.copy", self.path.file_name().unwrap_or_default().to_string_lossy()))
    }

    /// Whether lock.json was written by a version that knows the copy.
    fn has_number(&self) -> bool {
        std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|v| v.get("saved_no").is_some())
    }

    // ---------- Wrong PINs ----------

    /// Counts a try, before it is checked. How many in a row that makes, and whether it is on the disk.
    pub fn count(&self) -> (u32, bool) {
        let saved = self.set_counter(|c| c.failed += 1);
        let mut m = self.memory();
        if !saved {
            m.failed += 1;
        }
        (self.state().counter().failed + m.failed, saved)
    }

    /// The try couldn't be checked after all: [counted] is what [LockFile::count] said.
    pub fn uncount(&self, counted: bool) {
        if counted {
            self.set_counter(|c| c.failed = c.failed.saturating_sub(1));
        } else {
            let mut m = self.memory();
            m.failed = m.failed.saturating_sub(1);
        }
    }

    /// The try was wrong: waits [wait] (0: none is due). One that isn't on the disk is always waited out.
    pub fn wrong(&self, wait: i64, counted: bool) {
        let (now, boot) = ((self.now)(), (self.boot)());
        let saved = wait == 0 || self.set_counter(|c| (c.wait, c.base, c.boot) = (wait, now, boot));
        let mut m = self.memory();
        m.seen = None;
        if !saved || !counted {
            m.until = now + wait.max(UNCOUNTED_WAIT);
        }
    }

    /// What is left to wait. After a restart of the phone it goes on from the last time it was written.
    pub fn wait_left(&self) -> i64 {
        let (now, boot) = ((self.now)(), (self.boot)());
        let c = self.state().counter();
        let mut m = self.memory();
        let more = (m.until - now).max(0);
        if c.wait <= 0 {
            return more;
        }
        let restarted = c.boot != boot || now < c.base;
        let base = if restarted { *m.seen.get_or_insert(now) } else { c.base };
        let left = (c.wait - (now - base).max(0)).max(0);
        if (restarted || left == 0 || now - base >= CHECKPOINT) && self.set_counter(|c| (c.wait, c.base, c.boot) = (left, now, boot)) {
            m.seen = None;
        }
        left.max(more)
    }

    /// What the keyring is to remember.
    pub fn mark(&self) -> Mark {
        let failed = self.state().counter().failed + self.memory().failed;
        Mark { on: self.status() == Start::Locked, failed, wait_ms: self.wait_left() }
    }
}

#[cfg(test)]
#[path = "lockstate-test.rs"]
mod tests;
