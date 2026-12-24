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

/// One keyring request. Every keyring call of an app goes through [keyring] with one of these, so
/// the keyring client is compiled into the app once (the app's own keys module calls it too).
pub enum Secret {
    Get,
    Put { label: String, value: Vec<u8> },
    /// Like Put, but never in the place of an item that is there already (should one exist after
    /// all, it stays; read again after this and only use the value if it reads back the same).
    PutNew { label: String, value: Vec<u8> },
    Delete,
}

/// One keyring request at a time: the start of the app asks for several things at once (the data
/// key, the sign-in, the lock's state), each with an unlock of its own.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The keyring's password prompt was closed, or nobody answered it: it isn't brought up again until
/// the keyring was unlocked some other way or [ask_again].
static DECLINED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long one request may take, and how long the keyring's password prompt may stay up.
const ANSWER_WAIT: Duration = Duration::from_secs(15);
const PROMPT_WAIT: Duration = Duration::from_secs(120);

/// You did something that needs the keyring (signing in, "Try again"): it may show its password
/// prompt once more.
pub fn ask_again() {
    DECLINED.store(false, std::sync::atomic::Ordering::SeqCst);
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
    use std::sync::atomic::Ordering::SeqCst;
    let _one = ONE.lock().await;
    let mut a = attrs(app_id, kind);
    if let Some((name, value)) = of {
        a.insert(name, value.to_string());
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
    let ask = async {
        match what {
            Secret::Get => match kr.search_items(&a).await.map_err(|_| ())?.first() {
                Some(i) => Ok(Some(i.secret().await.map_err(|_| ())?.to_vec())),
                None => Ok(None),
            },
            Secret::Put { label, value } => kr.create_item(&label, &a, value, true).await.map(|_| None).map_err(|_| ()),
            Secret::PutNew { label, value } => kr.create_item(&label, &a, value, false).await.map(|_| None).map_err(|_| ()),
            Secret::Delete => kr.delete(&a).await.map(|_| None).map_err(|_| ()),
        }
    };
    tokio::time::timeout(ANSWER_WAIT, ask).await.map_err(|_| ())?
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
    match kr_get(app_id, PEPPER)? {
        Some(v) => Ok(<[u8; 32]>::try_from(v.as_slice()).ok()),
        None if create => {
            let mut p = [0u8; 32];
            let mut random = std::fs::File::open("/dev/urandom").map_err(|_| ())?;
            std::io::Read::read_exact(&mut random, &mut p).map_err(|_| ())?;
            if kr_put(app_id, PEPPER, "App lock pepper", p.to_vec()) { Ok(Some(p)) } else { Err(()) }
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
