// SPDX-License-Identifier: GPL-3.0-only
use std::cell::Cell;
use std::path::Path;

use serde::Deserialize;

use super::*;

thread_local! {
    static NOW: Cell<i64> = const { Cell::new(1_000_000) };
    static BOOT: Cell<u8> = const { Cell::new(1) };
    static USED: Cell<bool> = const { Cell::new(true) };
    static SETTINGS: Cell<(bool, State)> = const { Cell::new((false, State::Good)) };
}

/// The switch was in the settings, and the times are in seconds (as in MemoCtrl).
#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(default)]
struct Moved {
    on: Option<bool>,
    failed: u32,
    wait_s: i64,
    base_s: i64,
    boot: String,
    used_s: i64,
}

impl Record for Moved {
    fn on(&self) -> Option<bool> {
        self.on
    }
    fn turn_on(&mut self) {
        self.on = Some(true);
    }
    fn off() -> Self {
        Moved { on: Some(false), ..Default::default() }
    }
    fn counter(&self) -> Counter {
        Counter { failed: self.failed, wait: self.wait_s * 1000, base: self.base_s * 1000, boot: self.boot.clone() }
    }
    fn set_counter(&mut self, c: Counter) {
        (self.failed, self.wait_s, self.base_s, self.boot) = (c.failed, (c.wait + 999) / 1000, c.base / 1000, c.boot);
    }
    fn pin_used(&mut self, now: i64, _: String) {
        self.used_s = now / 1000;
    }
}

/// The PIN's key is in the file, and the times are in milliseconds (as in LijnCtrl).
#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(default)]
struct Keyed {
    pin: String,
    failed: u32,
    wait: i64,
    base: i64,
    boot: String,
}

impl Record for Keyed {
    fn on(&self) -> Option<bool> {
        Some(!self.pin.is_empty())
    }
    fn counter(&self) -> Counter {
        Counter { failed: self.failed, wait: self.wait, base: self.base, boot: self.boot.clone() }
    }
    fn set_counter(&mut self, c: Counter) {
        (self.failed, self.wait, self.base, self.boot) = (c.failed, c.wait, c.base, c.boot);
    }
    fn pin_used(&mut self, _: i64, _: String) {}
}

/// The build machine runs the tests as root, whom a folder without write permission doesn't stop: this test's
/// thread (only that one) opens files as somebody else. Without root nothing changes.
fn not_as_root() {
    unsafe extern "C" {
        fn setfsuid(uid: u32) -> i32;
    }
    unsafe { setfsuid(65534) };
}

struct Dir(PathBuf);
impl Dir {
    fn new() -> Dir {
        not_as_root();
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("ctrl-lockstate-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn p(&self) -> PathBuf {
        self.0.join("lock.json")
    }
    fn copy(&self) -> PathBuf {
        self.0.join("lock.json.copy")
    }
    /// The app, started anew.
    fn moved(&self) -> LockFile<Moved> {
        LockFile::new(self.p(), Some(|| SETTINGS.get()), USED.get(), || NOW.get(), || BOOT.get().to_string())
    }
    fn keyed(&self) -> LockFile<Keyed> {
        LockFile::new(self.p(), None, USED.get(), || NOW.get(), || BOOT.get().to_string())
    }
    /// Nothing can be written in the folder any more.
    fn full(&self, yes: bool) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(if yes { 0o500 } else { 0o700 })).unwrap();
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        self.full(false);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mark(on: bool, failed: u32, wait_ms: i64) -> Mark {
    Mark { on, failed, wait_ms }
}
fn write(p: &Path, s: &str) {
    std::fs::write(p, s).unwrap();
}
fn json(p: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}
/// lock.json of the version before: the counters only.
const BEFORE: &str = r#"{"failed":2,"wait_s":0,"base_s":0,"boot":"1","used_s":900}"#;

// ---------- The move out of the settings ----------

#[test]
fn a_lock_from_the_settings() {
    let d = Dir::new();
    write(&d.p(), BEFORE);
    SETTINGS.set((true, State::Good));
    // Before the keyring answers, and when it never does.
    let l = d.moved();
    assert_eq!(l.status(), Start::Locked);
    l.take_over();
    assert_eq!((json(&d.p())["on"].as_bool(), json(&d.p())["failed"].as_i64()), (Some(true), Some(2)));
    // From now on lock.json is what holds, whatever becomes of the settings.
    for s in [(false, State::Good), (false, State::Missing), (false, State::Damaged)] {
        SETTINGS.set(s);
        assert_eq!(d.moved().status(), Start::Locked);
    }
    write(&d.p(), "{");
    assert_eq!(d.moved().status(), Start::Locked);
    assert_eq!(d.moved().state().failed, 2);
}

#[test]
fn no_lock_in_the_settings() {
    let d = Dir::new();
    SETTINGS.set((false, State::Good));
    let l = d.moved();
    // Open at once, without asking anybody.
    assert_eq!(l.status(), Start::Open);
    assert!(!l.settle(None, false));
    assert_eq!(json(&d.p())["on"].as_bool(), Some(false));
    SETTINGS.set((false, State::Damaged));
    assert_eq!(d.moved().status(), Start::Open);
}

/// Damaged or gone before the new version was ever started: only the keyring knows.
#[test]
fn settings_that_say_nothing() {
    for (s, lock) in [
        ((false, State::Damaged), None),
        ((false, State::Damaged), Some(BEFORE)),
        ((false, State::Missing), None),
        ((false, State::Missing), Some(BEFORE)),
        ((false, State::Untouchable), None),
        ((false, State::Good), Some("{")),
    ] {
        let start = || {
            let d = Dir::new();
            if let Some(b) = lock {
                write(&d.p(), b);
            }
            d
        };
        SETTINGS.set(s);
        // No answer: nothing is decided, and nothing written.
        let d = start();
        assert_eq!(d.moved().status(), Start::AskKeyring, "{s:?} {lock:?}");
        d.moved().take_over();
        assert_eq!(std::fs::read_to_string(d.p()).ok().as_deref(), lock);
        // A lock.
        let l = d.moved();
        assert!(l.settle(Some(&mark(true, 4, 0)), false));
        assert_eq!((l.status(), l.state().failed), (Start::Locked, 4));
        assert_ne!(d.moved().status(), Start::Open);
        assert!(l.by_pin(|_| {}));
        assert_eq!((d.moved().status(), d.moved().state().failed), (Start::Locked, 0));
        // A lock from before there was a mark.
        let d = start();
        let l = d.moved();
        assert!(l.settle(None, true));
        assert_eq!(l.status(), Start::Locked);
        // None.
        let d = start();
        let l = d.moved();
        assert!(!l.settle(None, false));
        assert_eq!((l.status(), d.moved().status()), (Start::Open, Start::Open));
    }
}

#[test]
fn the_very_first_start() {
    let d = Dir::new();
    SETTINGS.set((false, State::Missing));
    USED.set(false);
    let (m, k) = (d.moved(), d.keyed());
    assert_eq!((m.status(), k.status()), (Start::Open, Start::Open));
    // Used since, in the same run, while the keyring doesn't answer: nothing covers the app.
    USED.set(true);
    assert_eq!((m.status(), k.status()), (Start::Open, Start::Open));
    assert_eq!((d.moved().status(), d.keyed().status()), (Start::AskKeyring, Start::AskKeyring));
}

/// Back to the version before, which knows only the settings, and forward again.
#[test]
fn a_version_back_and_forth() {
    let d = Dir::new();
    SETTINGS.set((false, State::Good));
    assert!(d.moved().by_pin(|_| {}));
    // It turned the lock off: the PIN before that wrote its own lock.json.
    write(&d.p(), BEFORE);
    assert_eq!(d.moved().status(), Start::Open);
    // The old copy goes, or a damaged file would bring that lock back.
    assert!(!d.moved().settle(None, false));
    assert!(!d.copy().exists());
    write(&d.p(), BEFORE);
    SETTINGS.set((true, State::Good));
    assert_eq!(d.moved().status(), Start::Locked);
}

#[test]
fn a_new_pin_in_an_older_version() {
    let d = Dir::new();
    assert!(d.keyed().by_pin(|s| s.pin = "first".into()));
    write(&d.p(), r#"{"pin":"second"}"#);
    d.keyed().take_over();
    write(&d.p(), "{");
    assert_eq!(d.keyed().state().pin, "second");
}

// ---------- On and off ----------

#[test]
fn off_is_off_and_on_is_on() {
    let d = Dir::new();
    SETTINGS.set((false, State::Good));
    let l = d.moved();
    assert!(l.by_pin(|_| {}));
    assert_eq!((l.status(), d.moved().status()), (Start::Locked, Start::Locked));
    assert!(l.turn_off());
    assert_eq!((l.status(), d.moved().status()), (Start::Open, Start::Open));
    // On again in the same run, then damaged.
    assert!(l.by_pin(|_| {}));
    write(&d.p(), "{");
    assert_eq!((l.status(), d.moved().status()), (Start::Locked, Start::Locked));
    // The files replaced by "off": the mark brings it back.
    write(&d.p(), r#"{"on":false}"#);
    std::fs::remove_file(d.copy()).unwrap();
    let l = d.moved();
    assert_eq!(l.status(), Start::Open);
    assert!(l.settle(Some(&mark(true, 3, 0)), false));
    assert_eq!((d.moved().status(), d.moved().state().failed), (Start::Locked, 3));
    // Forgotten.
    assert!(l.turn_off() && l.forget());
    assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 0);
}

#[test]
fn nothing_turns_it_on_by_accident() {
    let d = Dir::new();
    SETTINGS.set((false, State::Good));
    let l = d.moved();
    for _ in 0..2 {
        assert!(!l.change(|s| s.used_s = 5));
        assert_eq!((l.count().1, l.wait_left()), (false, 0));
        l.take_over();
        assert_eq!((l.status(), d.moved().status(), l.mark().on), (Start::Open, Start::Open, false));
        assert!(!l.settle(None, false));
    }
}

#[test]
fn the_key_in_the_file() {
    let d = Dir::new();
    let l = d.keyed();
    // Without a key nothing turns it on.
    assert!(!l.by_pin(|_| {}));
    assert!(l.by_pin(|s| s.pin = "k1".into()));
    assert!(d.keyed().by_pin(|s| s.pin = "k2".into()));
    write(&d.p(), "{\"pin\":\"k1");
    let l = d.keyed();
    assert_eq!((l.status(), l.state().pin.as_str()), (Start::Locked, "k2"));
    // No copy yet, and one bad field: the key could be rescued, so the PIN still works, also when the
    // keyring knows of no lock (one from before there was a mark).
    write(&d.p(), r#"{"pin":"k3","failed":"x"}"#);
    std::fs::remove_file(d.copy()).unwrap();
    let l = d.keyed();
    assert_eq!((l.status(), l.state().pin.as_str()), (Start::Locked, "k3"));
    assert!(!l.settle(None, false));
    assert!(l.mark().on && l.by_pin(|_| {}));
    assert_eq!(json(&d.p())["pin"].as_str(), Some("k3"));
    // Both gone: the keyring knows of a lock; nothing opens it, and the tries still count.
    write(&d.p(), "{");
    write(&d.copy(), "{");
    let l = d.keyed();
    assert_eq!(l.status(), Start::AskKeyring);
    assert!(l.settle(Some(&mark(true, 1, 0)), false));
    assert_eq!((l.status(), l.count()), (Start::Locked, (2, true)));
    assert_eq!(d.keyed().status(), Start::AskKeyring);
    // Only "Forgot PIN?" is left.
    assert!(l.turn_off());
    assert_eq!(d.keyed().status(), Start::Open);
}

// ---------- Wrong PINs ----------

#[test]
fn waits() {
    let d = Dir::new();
    let l = d.keyed();
    NOW.set(10_000);
    assert!(l.by_pin(|s| s.pin = "k".into()));
    for n in 1..=5 {
        assert_eq!(l.count(), (n, true));
    }
    l.wrong(60_000, true);
    NOW.set(20_000);
    let written = std::fs::read(d.p()).unwrap();
    assert_eq!((l.wait_left(), l.mark().wait_ms), (50_000, 50_000));
    // Counting down isn't written every time, only now and then.
    assert_eq!(std::fs::read(d.p()).unwrap(), written);
    NOW.set(41_000);
    assert_eq!(l.wait_left(), 29_000);
    assert_ne!(std::fs::read(d.p()).unwrap(), written);
    // The phone starts again: from the last time it was written, and it does go on.
    BOOT.set(2);
    NOW.set(500);
    assert_eq!(d.keyed().wait_left(), 29_000);
    NOW.set(10_500);
    assert_eq!(d.keyed().wait_left(), 19_000);
    NOW.set(40_000);
    assert_eq!((d.keyed().wait_left(), d.keyed().state().wait), (0, 0));
    // The keyring's count and wait win when they are larger.
    let l = d.keyed();
    assert!(!l.settle(Some(&mark(true, 9, 30_000)), false));
    assert_eq!((l.state().failed, l.wait_left()), (9, 30_000));
    assert!(!l.settle(Some(&mark(true, 1, 10)), false));
    assert_eq!((l.state().failed, l.wait_left()), (9, 30_000));
}

#[test]
fn a_try_that_was_none() {
    let d = Dir::new();
    let l = d.keyed();
    assert!(l.by_pin(|s| s.pin = "k".into()));
    l.count();
    let (_, counted) = l.count();
    l.uncount(counted);
    assert_eq!(l.count(), (2, true));
    d.full(true);
    let (n, counted) = l.count();
    l.uncount(counted);
    assert_eq!((n, counted, l.count()), (3, false, (3, false)));
}

#[test]
fn a_full_phone() {
    let d = Dir::new();
    NOW.set(100_000);
    let l = d.moved();
    SETTINGS.set((false, State::Good));
    assert!(l.by_pin(|_| {}));
    assert_eq!(l.count(), (1, true));
    l.wrong(0, true);
    assert_eq!(l.wait_left(), 0);
    d.full(true);
    // Counted in memory, and waited out, but not for good.
    assert_eq!(l.count(), (2, false));
    l.wrong(0, false);
    assert_eq!(l.wait_left(), 30_000);
    NOW.set(131_000);
    assert_eq!(l.wait_left(), 0);
    assert_eq!(l.count(), (3, false));
    l.wrong(120_000, false);
    assert_eq!(l.wait_left(), 120_000);
    assert_eq!((l.mark().failed, l.mark().wait_ms), (3, 120_000));
    // The right PIN opens; that it couldn't be saved is said.
    assert!(!l.by_pin(|_| {}));
    assert_eq!((l.wait_left(), l.count()), (0, (2, false)));
    // It can't be turned off now, and stays on.
    assert!(!l.turn_off());
    assert_eq!((l.status(), d.moved().status()), (Start::Locked, Start::Locked));
    d.full(false);
    assert!(l.by_pin(|_| {}));
    assert_eq!(l.count(), (1, true));
}

/// A wait that was running when the phone was started again, and nothing can be written: it still ends.
#[test]
fn a_full_phone_that_was_restarted() {
    let d = Dir::new();
    let l = d.moved();
    assert!(l.by_pin(|_| {}));
    l.wrong(60_000, true);
    d.full(true);
    BOOT.set(2);
    NOW.set(5_000);
    let l = d.moved();
    assert_eq!(l.wait_left(), 60_000);
    NOW.set(35_000);
    assert_eq!(l.wait_left(), 30_000);
    NOW.set(66_000);
    assert_eq!(l.wait_left(), 0);
}

/// The keyring says there is none, and that can't be written down: it holds for this run, and is asked again
/// at the next start.
#[test]
fn an_answer_that_cannot_be_written() {
    let d = Dir::new();
    SETTINGS.set((false, State::Damaged));
    d.full(true);
    let l = d.moved();
    assert_eq!(l.status(), Start::AskKeyring);
    assert!(!l.settle(None, false));
    assert_eq!((l.status(), d.moved().status()), (Start::Open, Start::AskKeyring));
}

/// Damaged, and the keyring knows of no lock: open, with a copy of the file, told once.
#[test]
fn a_damaged_file_without_a_lock_is_kept() {
    let kept = |d: &Dir| -> Vec<String> {
        let list = std::fs::read_dir(&d.0).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("lock.json.unreadable-"));
        list.map(|e| std::fs::read_to_string(e.path()).unwrap()).collect()
    };
    const HALF: &str = "{\"pin\":\"wrapped-ke";
    let d = Dir::new();
    write(&d.p(), HALF);
    let l = d.keyed();
    assert!(!l.settle(None, false));
    assert_eq!((l.status(), d.keyed().status(), kept(&d)), (Start::Open, Start::Open, vec![HALF.to_string()]));
    assert!(intact::take_notice(&d.0) && l.lost());
    assert!(!d.0.join("unreadable.notice").exists());
    // Later starts neither lose it nor keep more.
    assert!(!d.keyed().settle(None, false));
    assert_eq!(kept(&d).len(), 1);
    // A new PIN: it goes.
    assert!(l.by_pin(|s| s.pin = "new".into()));
    assert!(kept(&d).is_empty() && !l.lost());
    // Or "Forgot PIN?".
    std::fs::remove_file(d.copy()).unwrap();
    write(&d.p(), HALF);
    let l = d.keyed();
    assert!(!l.settle(None, false) && kept(&d).len() == 1);
    assert!(l.turn_off() && l.forget() && kept(&d).is_empty());
    // A missing file leaves nothing to keep.
    let d = Dir::new();
    assert!(!d.keyed().settle(None, false));
    assert!(kept(&d).is_empty() && !d.keyed().lost());
}

/// No copy can be made: nothing is written, the answer holds for this run, and the next start is the same.
#[test]
fn a_damaged_file_that_cannot_be_kept() {
    let d = Dir::new();
    write(&d.p(), "{\"pin\":\"wr");
    d.full(true);
    for _ in 0..2 {
        let l = d.keyed();
        assert_eq!(l.status(), Start::AskKeyring);
        assert!(!l.settle(None, false));
        assert_eq!((l.status(), l.lost()), (Start::Open, true));
        assert_eq!(std::fs::read_to_string(d.p()).unwrap(), "{\"pin\":\"wr");
        assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 1);
    }
}

/// The second copy is damaged as well: what is there of the two is kept, and all of it goes with a new PIN.
#[test]
fn a_damaged_second_copy_is_kept_too() {
    const HALF: &str = "{\"pin\":\"wrapped-ke";
    for (file, used) in [(Some(""), true), (Some("{\"pin\":\"wr"), true), (None, true), (None, false)] {
        let d = Dir::new();
        USED.set(used);
        if let Some(f) = file {
            write(&d.p(), f);
        }
        write(&d.copy(), HALF);
        let texts = || -> Vec<String> {
            let mut v: Vec<_> = std::fs::read_dir(&d.0).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".unreadable-")).map(|e| std::fs::read_to_string(e.path()).unwrap()).collect();
            v.sort();
            v
        };
        // Nothing can be kept: nothing is written.
        d.full(true);
        assert!(!d.keyed().settle(None, false));
        assert_eq!((std::fs::read_to_string(d.copy()).unwrap().as_str(), d.p().exists()), (HALF, file.is_some()));
        d.full(false);
        let l = d.keyed();
        assert!(!l.settle(None, false));
        let mut want: Vec<&str> = file.into_iter().chain([HALF]).collect();
        want.sort();
        assert_eq!((l.status(), texts()), (Start::Open, want.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
        assert!(intact::take_notice(&d.0) && l.lost());
        assert_eq!(d.keyed().status(), Start::Open);
        assert!(l.by_pin(|s| s.pin = "new".into()));
        assert!(texts().is_empty());
        assert_eq!(d.keyed().status(), Start::Locked);
    }
    USED.set(true);
    // Next to a good "off", an older second copy isn't a lost lock.
    let d = Dir::new();
    assert!(d.keyed().turn_off());
    write(&d.copy(), HALF);
    let l = d.keyed();
    assert!(!l.settle(None, false) && !l.lost() && !d.copy().exists());
}
