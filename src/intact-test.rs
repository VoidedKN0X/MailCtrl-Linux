// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Clone)]
#[serde(default)]
struct Prefs {
    app_lock: bool,
    theme: String,
    timeout: i64,
    accounts: Vec<Account>,
    look: Look,
}
/// A row whose own fields have to be there, but one.
#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
struct Account {
    name: String,
    port: u16,
    #[serde(default)]
    note: String,
}
#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
#[serde(default)]
struct Look {
    size: u32,
    dark: bool,
}
impl Default for Look {
    fn default() -> Self {
        Look { size: 10, dark: false }
    }
}
#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
struct Strict {
    a: u8,
    rows: HashMap<u32, Account>,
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
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("intact-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn f(&self) -> PathBuf {
        self.0.join("settings.json")
    }
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }
    fn mode(&self, m: u32) {
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(m)).unwrap();
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn missing_and_good() {
    let d = Dir::new();
    assert_eq!(load_checked::<Prefs>(&d.f()), (Prefs::default(), State::Missing));
    assert!(complete(&d.f()) && complete(&d.0.join("no/such/folder/x")));
    let p = Prefs { app_lock: true, theme: "dark".into(), ..Default::default() };
    write(&d.f(), &serde_json::to_vec(&p).unwrap()).unwrap();
    assert_eq!(load_checked::<Prefs>(&d.f()), (p, State::Good));
    assert_eq!(mode_of(&d.f()), 0o600);
    assert!(complete(&d.f()));
    assert_eq!(d.names(), ["settings.json"]);
}

#[test]
fn a_bad_part_costs_only_itself() {
    let d = Dir::new();
    let v = json!({"app_lock": true, "theme": 7, "timeout": 60, "unknown": {}, "look": {"size": 12, "dark": "yes"},
        "accounts": [{"name": "a", "port": 1}, {"name": "b", "port": 70000}, 5, {"name": "c", "port": 3, "note": 1}]});
    write(&d.f(), v.to_string().as_bytes()).unwrap();
    let (p, s) = load_checked::<Prefs>(&d.f());
    assert_eq!(s, State::Damaged);
    assert_eq!((p.app_lock, p.theme.as_str(), p.timeout), (true, "", 60));
    assert_eq!(p.look, Look { size: 12, dark: false });
    assert_eq!(p.accounts.iter().map(|a| (a.name.as_str(), a.port)).collect::<Vec<_>>(), [("a", 1), ("c", 3)]);
    assert!(!complete(&d.f()));

    // No defaults at all, and numbers as keys.
    let v = json!({"a": 9, "rows": {"1": {"name": "a", "port": 1}, "2": {"name": "b"}, "x": {"name": "c", "port": 1}}});
    let f = d.0.join("strict.json");
    write(&f, v.to_string().as_bytes()).unwrap();
    let (p, s) = load_checked::<Strict>(&f);
    assert_eq!((s, p.a, p.rows.keys().copied().collect::<Vec<_>>()), (State::Damaged, 9, vec![1]));
    // A list as the whole file.
    let (l, _) = parse::<Vec<Account>>(&f, br#"[{"name":"a","port":1},{"name":"b"}]"#);
    assert_eq!(l.len(), 1);
}

#[test]
fn cut_off_empty_or_not_json() {
    for text in ["{\"app_lock\":true,\"the", "", "\0\0\0\0", "null", "[]x"] {
        let d = Dir::new();
        std::fs::write(d.f(), text).unwrap();
        assert_eq!(load_checked::<Prefs>(&d.f()), (Prefs::default(), State::Damaged), "{text:?}");
        // Kept exactly as it was, private, and told once.
        let c = copies(&d.f()).unwrap();
        assert_eq!((c.len(), std::fs::read(&c[0]).unwrap(), mode_of(&c[0])), (1, text.as_bytes().to_vec(), 0o600));
        assert!(std::fs::remove_file(d.0.join(NOTICE)).is_ok());
        // The next start, nothing changed yet: no second copy, not told again.
        load::<Prefs>(&d.f());
        assert_eq!((copies(&d.f()).unwrap().len(), d.0.join(NOTICE).exists()), (1, false));
        // Saved since, and damaged once more: another copy, and the first one is still there.
        write(&d.f(), b"{}").unwrap();
        assert!(!complete(&d.f()));
        std::fs::write(d.f(), "{\"other").unwrap();
        load::<Prefs>(&d.f());
        let mut kept: Vec<Vec<u8>> = copies(&d.f()).unwrap().iter().map(|c| std::fs::read(c).unwrap()).collect();
        kept.sort();
        let mut want = vec![text.as_bytes().to_vec(), b"{\"other".to_vec()];
        want.sort();
        assert_eq!(kept, want);
        assert!(d.0.join(NOTICE).exists());
        // Signed out: nothing of it stays, the file itself isn't touched.
        assert!(forget(&d.0));
        assert_eq!(d.names(), ["settings.json"]);
        assert!(complete(&d.f()));
    }
}

#[test]
fn what_cannot_be_opened_is_not_written_over() {
    // (A folder in its place: a read error that isn't "not found", also for root.)
    let d = Dir::new();
    std::fs::create_dir(d.f()).unwrap();
    assert_eq!(load_checked::<Prefs>(&d.f()).1, State::Untouchable);
    std::fs::remove_dir(d.f()).unwrap();
    assert!(write(&d.f(), b"{}").is_err() && !complete(&d.f()));
    assert!(!d.f().exists());
}

#[test]
fn no_copy_no_writing() {
    // The copy's folder can't be written to.
    let d = Dir::new();
    std::fs::write(d.f(), "{\"half").unwrap();
    d.mode(0o500);
    // (Root may write anywhere: nothing to see then.)
    if std::fs::write(d.0.join("probe"), "").is_ok() {
        return;
    }
    assert_eq!(load_checked::<Prefs>(&d.f()).1, State::Untouchable);
    d.mode(0o700);
    assert!(write(&d.f(), b"{}").is_err());
    assert_eq!(std::fs::read(d.f()).unwrap(), b"{\"half");
}

#[test]
fn a_failed_write_leaves_the_old_file() {
    let d = Dir::new();
    write(&d.f(), b"{\"timeout\":5}").unwrap();
    d.mode(0o500);
    let r = write(&d.f(), b"{\"timeout\":6}");
    d.mode(0o700);
    if r.is_err() {
        assert_eq!(load::<Prefs>(&d.f()).timeout, 5);
    }
    assert_eq!(d.names(), ["settings.json"]);
}

/// Needs a tiny file system that is full: INTACT_FULL=<folder on it>, see intact-full.sh.
#[test]
#[ignore = "needs a full disk"]
fn a_full_disk() {
    let d = PathBuf::from(std::env::var_os("INTACT_FULL").expect("INTACT_FULL"));
    let f = d.join("settings.json");
    // Damaged, and there's no room for the copy: nothing changes, nothing is left behind.
    assert_eq!(load_checked::<Prefs>(&f).1, State::Untouchable);
    assert!(write(&f, &vec![b' '; 200_000]).is_err());
    assert!(std::fs::read(&f).unwrap().starts_with(b"{\"half"));
    let n: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(!n.iter().any(|n| n.to_string_lossy().ends_with(".tmp")), "{n:?}");
    // A lock on it: a new PIN is refused, the one that was there still holds, and no old copy is left that
    // could come back later.
    let l = d.join("lock.json");
    let long = "9".repeat(200_000);
    assert_eq!(load_lock::<Pin>(&l).value.pin, "1");
    assert!(save_lock_by_pin(&l, on, |p: &mut Pin| p.pin = long.clone()).is_err());
    assert_eq!((load_lock::<Pin>(&l).value.pin.as_str(), load_lock::<Pin>(&l).state), ("1", State::Good));
    // The file damaged and only the copy left: that one is never given up.
    let m = d.join("m.json");
    assert!(load_lock::<Pin>(&m).from_copy);
    assert!(save_lock(&m, on, |p: &mut Pin| p.pin = long.clone()).is_err());
    assert_eq!(load_lock::<Pin>(&m).value.pin, "1");
}

#[test]
fn a_link_stays_a_link() {
    let d = Dir::new();
    std::fs::create_dir(d.0.join("real")).unwrap();
    std::fs::write(d.0.join("real/s"), "{}").unwrap();
    std::os::unix::fs::symlink("real/s", d.f()).unwrap();
    write(&d.f(), b"{\"timeout\":5}").unwrap();
    assert!(d.f().symlink_metadata().unwrap().is_symlink());
    assert_eq!(std::fs::read(d.0.join("real/s")).unwrap(), b"{\"timeout\":5}");
    // One that leads nowhere isn't "no file".
    std::fs::remove_file(d.0.join("real/s")).unwrap();
    assert_eq!(load_checked::<Prefs>(&d.f()).1, State::Untouchable);
}

#[test]
fn an_identity_is_left_alone() {
    let d = Dir::new();
    std::fs::write(d.f(), "{\"key").unwrap();
    assert_eq!(load_or_leave::<Prefs>(&d.f()).1, State::Damaged);
    assert_eq!(copies(&d.f()).unwrap().len(), 1);
    assert!(write(&d.f(), b"{}").is_err());
    let e = Dir::new();
    assert_eq!(load_or_leave::<Prefs>(&e.f()).1, State::Missing);
    assert!(write(&e.f(), b"{}").is_ok());
}

#[test]
fn ten_thousand_rows_with_one_bad_one() {
    let rows: Map<String, Value> = (0..10_000).map(|i| (i.to_string(), json!({"name": "x", "port": if i == 77 { json!("no") } else { json!(1) }}))).collect();
    let t = std::time::Instant::now();
    let p: Strict = readable(&json!({"a": 1, "rows": rows})).unwrap();
    assert_eq!(p.rows.len(), 9_999);
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
}

#[test]
fn dates() {
    let s = stamp();
    assert!(s.len() == 15 && s.starts_with("20") && s.as_bytes()[8] == b'-', "{s}");
}

// ---------- The lock ----------

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Clone)]
#[serde(default)]
struct Pin {
    pin: String,
    failed: u32,
}
fn on(p: &Pin) -> bool {
    !p.pin.is_empty()
}
fn text(pin: &str, failed: u32) -> Vec<u8> {
    serde_json::to_vec(&Pin { pin: pin.into(), failed }).unwrap()
}
/// As an app does it.
struct App<'a>(&'a Dir);
impl App<'_> {
    fn p(&self) -> PathBuf {
        self.0.0.join("lock.json")
    }
    fn copy(&self) -> PathBuf {
        self.0.0.join("lock.json.copy")
    }
    fn load(&self) -> Lock<Pin> {
        load_lock(&self.p())
    }
    fn set(&self, pin: &str) {
        save_lock_by_pin(&self.p(), on, |p: &mut Pin| *p = Pin { pin: pin.into(), failed: 0 }).unwrap();
    }
    fn start(&self) -> Start {
        let l = self.load();
        l.start(on(&l.value), true)
    }
    fn failed(&self) -> u32 {
        let l = self.load();
        l.value.failed.max(l.tries.map_or(0, |t| t.failed))
    }
    fn try_pin(&self, pin: &str) -> bool {
        let ok = self.load().value.pin == pin;
        if ok {
            save_lock_by_pin(&self.p(), on, |p: &mut Pin| p.failed = 0).unwrap();
        } else {
            let _ = save_lock(&self.p(), on, |p: &mut Pin| p.failed += 1);
        }
        ok
    }
    /// Nothing in the folder still knows this PIN.
    fn nowhere(&self, pin: &str) -> bool {
        !std::fs::read_dir(&self.0.0).unwrap().flatten().any(|e| std::fs::read_to_string(e.path()).unwrap_or_default().contains(pin))
    }
}

#[test]
fn a_damaged_lock_file_never_opens() {
    for bad in ["{\"pin\":\"12", "", "{}x", "{\"pin\":7,\"failed\":0}"] {
        let d = Dir::new();
        let a = App(&d);
        a.set("111111");
        a.set("222222");
        std::fs::write(a.p(), bad).unwrap();
        assert_eq!(a.start(), Start::Locked, "{bad:?}");
        // The changed PIN counts, the old one doesn't, and wrong ones are counted without touching the file.
        assert!(!a.try_pin("111111") && !a.try_pin("333333"));
        assert_eq!(std::fs::read(a.p()).unwrap(), bad.as_bytes());
        assert_eq!((a.start(), a.failed()), (Start::Locked, 2));
        // The fingerprint opens it: the file waits for the PIN.
        save_lock(&a.p(), on, |p: &mut Pin| p.failed = 0).unwrap();
        assert_eq!(std::fs::read(a.p()).unwrap(), bad.as_bytes());
        assert!(a.try_pin("222222"));
        let l = a.load();
        assert_eq!((l.state, l.from_copy, l.value), (State::Good, false, Pin { pin: "222222".into(), failed: 0 }));
        assert_eq!(std::fs::read(a.p()).unwrap(), std::fs::read(a.copy()).unwrap());
        assert!(a.nowhere("111111") && !d.0.join(NOTICE).exists());
        assert_eq!((mode_of(&a.p()), mode_of(&a.copy())), (0o600, 0o600));
    }
}

/// Right after the update there is no copy yet: only the keyring knows. Counting must not make it "off".
#[test]
fn no_copy_yet_and_the_counter_is_saved() {
    for bad in [Some("{\"pin\":\"wrap"), Some(""), None] {
        let d = Dir::new();
        let a = App(&d);
        if let Some(b) = bad {
            std::fs::write(a.p(), b).unwrap();
        }
        assert_eq!(a.start(), Start::AskKeyring);
        for _ in 0..3 {
            save_lock(&a.p(), on, |p: &mut Pin| p.failed += 1).unwrap();
        }
        assert_eq!((a.start(), a.failed()), (Start::AskKeyring, 3));
        assert_eq!(a.load().start(false, false), Start::AskKeyring);
        assert_eq!(std::fs::read(a.p()).ok(), bad.map(|b| b.as_bytes().to_vec()));
        // The PIN is known some other way (family B): the file is there again, and the count is done with.
        a.set("111111");
        assert_eq!((a.start(), a.failed()), (Start::Locked, 0));
        assert_eq!(d.names(), ["lock.json", "lock.json.copy", "lock.json.writer"]);
    }
}

#[test]
fn both_gone_or_the_file_missing() {
    let d = Dir::new();
    let a = App(&d);
    // The very first start, and one with data but no lock file.
    assert_eq!((a.load().start(false, false), a.start()), (Start::Open, Start::AskKeyring));
    a.set("111111");
    std::fs::remove_file(a.p()).unwrap();
    assert!(!a.try_pin("3"));
    assert_eq!((a.start(), a.failed(), a.p().exists()), (Start::Locked, 1, false));
    assert_eq!(a.load().start(true, false), Start::Locked);
    std::fs::write(a.p(), "{").unwrap();
    std::fs::write(a.copy(), "{").unwrap();
    assert_eq!((a.start(), a.load().start(false, false)), (Start::AskKeyring, Start::AskKeyring));
    // A bad copy next to a good file is of no importance.
    a.set("111111");
    std::fs::write(a.copy(), "{").unwrap();
    assert_eq!(a.start(), Start::Locked);
}

#[test]
fn only_lock_off_turns_it_off() {
    let d = Dir::new();
    let a = App(&d);
    a.set("111111");
    assert!(save_lock(&a.p(), on, |p: &mut Pin| p.pin.clear()).is_err());
    assert!(save_lock_by_pin(&a.p(), on, |p: &mut Pin| p.pin.clear()).is_err());
    assert_eq!(a.start(), Start::Locked);
    lock_off(&a.p(), &Pin::default()).unwrap();
    assert_eq!((a.start(), a.copy().exists()), (Start::Open, false));
    // Ended after the file, before the copy: still off, and the old PIN doesn't come back when a new one is
    // set.
    a.set("111111");
    let old = std::fs::read(a.copy()).unwrap();
    lock_off(&a.p(), &Pin::default()).unwrap();
    std::fs::write(a.copy(), old).unwrap();
    assert_eq!(a.start(), Start::Open);
    a.set("222222");
    std::fs::write(a.p(), "{").unwrap();
    assert!(!a.try_pin("111111") && a.try_pin("222222"));
    // Turned off with a damaged file: off as well.
    std::fs::write(a.p(), "{").unwrap();
    lock_off(&a.p(), &Pin::default()).unwrap();
    assert_eq!(a.start(), Start::Open);
    assert!(forget_lock(&a.p()) && d.names().is_empty());
}

#[test]
fn ended_while_a_pin_is_changed() {
    let d = Dir::new();
    let a = App(&d);
    a.set("111111");
    let before = std::fs::read(a.p()).unwrap();
    a.set("222222");
    // Only the copy was written: it is the newer one.
    std::fs::write(a.p(), before).unwrap();
    assert!(!a.try_pin("111111") && a.try_pin("222222"));
    std::fs::write(a.p(), "{").unwrap();
    assert!(!a.try_pin("111111") && a.try_pin("222222"));
}

#[test]
fn files_of_an_older_version() {
    let d = Dir::new();
    let a = App(&d);
    // The first start after the update: no copy, no number.
    std::fs::write(a.p(), text("111111", 2)).unwrap();
    assert_eq!((a.start(), a.failed()), (Start::Locked, 2));
    assert!(!a.try_pin("3") && a.failed() == 3 && a.copy().exists());
    // Back to the older version, which changes the PIN and doesn't know the copy, and forward again.
    std::fs::write(a.p(), text("222222", 0)).unwrap();
    assert!(!a.try_pin("111111") && a.try_pin("222222"));
    std::fs::write(a.p(), "{").unwrap();
    assert!(a.try_pin("222222"));
}

/// The window and a background process, each with its own idea of the lock.
#[test]
fn another_process_repaired_it() {
    let d = Dir::new();
    let a = App(&d);
    a.set("111111");
    std::fs::write(a.p(), "{").unwrap();
    a.load();
    assert!(a.try_pin("111111"));
    a.set("222222");
    assert!(!a.try_pin("111111") && a.try_pin("222222"));
    assert!(a.nowhere("111111"));
}

#[test]
fn many_at_once_count_every_try() {
    let d = Dir::new();
    let a = App(&d);
    a.set("111111");
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| (0..5).for_each(|_| save_lock(&a.p(), on, |p: &mut Pin| p.failed += 1).unwrap()));
        }
    });
    assert_eq!((a.failed(), a.start()), (40, Start::Locked));
}

#[test]
fn a_process_that_hangs_holds_up_nobody() {
    let d = Dir::new();
    let a = App(&d);
    a.set("111111");
    let held = writer(&a.p()).unwrap();
    let t = std::time::Instant::now();
    assert_eq!(a.start(), Start::Locked);
    assert!(t.elapsed().as_millis() < 200);
    assert!(save_lock(&a.p(), on, |p: &mut Pin| p.failed += 1).is_err());
    assert!(t.elapsed().as_secs() < 3);
    drop(held);
    assert!(save_lock(&a.p(), on, |p: &mut Pin| p.failed += 1).is_ok());
}

#[test]
fn after_a_reset_everything_can_be_saved_again() {
    let d = Dir::new();
    std::fs::create_dir(d.f()).unwrap();
    load::<Prefs>(&d.f());
    // Still there: it stays off limits.
    assert!(forget(&d.0) && write(&d.f(), b"{}").is_err());
    std::fs::remove_dir(d.f()).unwrap();
    // Cut-off writes go too, other files don't.
    for n in ["settings.json.123-4.tmp", "mine.tmp", "a.1-x.tmp"] {
        std::fs::write(d.0.join(n), "x").unwrap();
    }
    assert!(forget(&d.0));
    assert_eq!(d.names(), ["a.1-x.tmp", "mine.tmp"]);
    assert!(write(&d.f(), b"{}").is_ok());
}

/// A folder that isn't empty in the file's place: the copy can be written, the file can't.
#[test]
fn what_is_said_is_what_holds() {
    let d = Dir::new();
    let a = App(&d);
    a.set("111111");
    std::fs::remove_file(a.p()).unwrap();
    std::fs::create_dir(a.p()).unwrap();
    std::fs::write(a.p().join("x"), "x").unwrap();
    assert!(save_lock_by_pin(&a.p(), on, |p: &mut Pin| p.pin = "222222".into()).is_ok());
    assert_eq!((a.start(), a.load().value.pin.as_str()), (Start::Locked, "222222"));
    // The other way round: no copy can be written. The file is, or else the old PIN holds.
    std::fs::remove_dir_all(a.p()).unwrap();
    a.set("333333");
    std::fs::remove_file(a.copy()).unwrap();
    std::fs::create_dir(a.copy()).unwrap();
    std::fs::write(a.copy().join("x"), "x").unwrap();
    a.set("444444");
    assert_eq!((a.start(), a.load().value.pin.as_str(), a.load().state), (Start::Locked, "444444", State::Good));
}

#[test]
fn tries_go_on_when_a_file_goes_bad() {
    for with_copy in [true, false] {
        let d = Dir::new();
        let a = App(&d);
        a.set("111111");
        assert!(!a.try_pin("1"));
        if !with_copy {
            std::fs::remove_file(a.copy()).unwrap();
        }
        std::fs::write(a.p(), "{").unwrap();
        let before = a.failed();
        assert!(!a.try_pin("2"));
        std::fs::write(a.p(), "").unwrap();
        assert!(!a.try_pin("3"));
        std::fs::remove_file(a.p()).unwrap();
        assert!(!a.try_pin("4"));
        assert_eq!((before, a.failed()), if with_copy { (1, 4) } else { (0, 3) });
        assert_ne!(a.start(), Start::Open);
    }
}

/// The file is a link into a folder where nothing can be written: it stays as it is, the copy is written.
#[test]
fn the_file_stays_behind() {
    // (new PIN saved?, what holds)
    for (file, saved, holds) in [
        (r#"{"pin":"111111","failed":0,"saved_no":1}"#, true, "222222"), // the copy is the newer one
        (r#"{"pin":"111111","failed":0}"#, false, "111111"),             // an older version's goes first
        (r#"{"pin":5}"#, true, "222222"),                                // JSON, but damaged
        ("{", true, "222222"),
    ] {
        let d = Dir::new();
        let a = App(&d);
        let ro = d.0.join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::write(ro.join("lock.json"), file).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
        std::os::unix::fs::symlink(ro.join("lock.json"), a.p()).unwrap();
        let r = save_lock_by_pin(&a.p(), on, |p: &mut Pin| p.pin = "222222".into());
        let (start, value) = (a.start(), a.load().value.pin);
        let left = std::fs::read_to_string(ro.join("lock.json")).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!((r.is_ok(), value.as_str(), start, left.as_str()), (saved, holds, Start::Locked, file), "{file}");
    }
}

/// Read by one while another saves it for the first time: it isn't there yet or it is good, and it can be written.
#[test]
fn read_while_it_comes() {
    let d = Dir::new();
    let go = std::sync::Barrier::new(2);
    let paths: Vec<PathBuf> = (0..3000).map(|i| d.0.join(format!("{i}.json"))).collect();
    let bad: Vec<_> = std::thread::scope(|s| {
        s.spawn(|| {
            for p in &paths {
                go.wait();
                std::fs::write(d.0.join("new"), r#"{"pin":"111111","failed":0,"saved_no":1}"#).unwrap();
                std::fs::rename(d.0.join("new"), p).unwrap();
            }
        });
        let look = |p: &PathBuf| {
            go.wait();
            (0..12).map(|_| (load_checked::<Value>(p).1, load_lock::<Pin>(p).state)).find(|(a, b)| [a, b].iter().any(|x| !matches!(x, State::Good | State::Missing)))
        };
        paths.iter().filter_map(look).collect()
    });
    assert!(bad.is_empty(), "{bad:?}");
    // (Not all 3000 written: each waits for the disk, and that holds up the other tests.)
    assert!(!paths.iter().any(|p| kept_off().contains(p)) && write(&paths[0], b"{}").is_ok());
}
