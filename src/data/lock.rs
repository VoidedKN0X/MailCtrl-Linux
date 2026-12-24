// SPDX-License-Identifier: GPL-3.0-only
//! The app lock (LockVault.kt, AppLock.kt): an app PIN of its own that encrypts drafts (and, with
//! notifications off, the account passwords).
//!
//! - A random 32-byte vault key seals the passwords (AES-256-GCM). It is kept in the keyring wrapped
//!   with a key stretched from the PIN (600,000 rounds of PBKDF2-SHA256), and only exists in memory
//!   while MailCtrl is unlocked. The PIN itself is never stored.
//! - Fingerprint unlock (fprintd) releases a second copy of the vault key kept in the keyring; the
//!   PIN is still needed after the phone restarts and at least every 72 hours.
//! - Wrong PINs: after 5 tries a wait of 30 seconds, doubling up to 15 minutes. The wait is measured
//!   on the monotonic clock and survives restarting the app or the phone.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use aes_gcm::aead::{Aead, KeyInit};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::data::guard;

pub const PIN_MIN: usize = 6;
pub const PIN_MAX: usize = 12;
const SEALED: &str = "vault1:";
const ROUNDS: u32 = 600_000;
const MAX_TRIES: u32 = 5;
const PIN_EVERY_S: i64 = 72 * 3600;

static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);
/// The lock screen is showing (or should): requests wait, nothing is sent.
static LOCKED: AtomicBool = AtomicBool::new(false);
static LEFT_AT: AtomicI64 = AtomicI64::new(0);
static EXPECT_RETURN: AtomicI64 = AtomicI64::new(0);
static UNLOCKED_ONCE: AtomicBool = AtomicBool::new(false);

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn now_s() -> i64 {
    gtk::glib::monotonic_time() / 1_000_000
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().to_string()
}

/// Err: the keyring didn't answer.
async fn kr_get(kind: &str) -> Result<Option<Vec<u8>>, ()> {
    super::secret::kr_get(kind, "").await
}

async fn kr_put(kind: &str, label: &str, value: Vec<u8>) -> bool {
    super::secret::kr_put(kind, "", label, value).await
}

async fn kr_delete(kind: &str) {
    super::secret::kr_delete(kind, "").await;
}

fn aes_seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).expect("key");
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    let nonce = aes_gcm::Nonce::from_slice(&iv);
    let mut out = iv.to_vec();
    out.extend(c.encrypt(nonce, plain).expect("encrypt"));
    out
}

fn aes_open(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 28 {
        return None;
    }
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).ok()?;
    let nonce = aes_gcm::Nonce::from_slice(&data[..12]);
    c.decrypt(nonce, &data[12..]).ok()
}

/// The key that wraps the vault key: the PIN stretched (PBKDF2), then, from version 2 on, keyed with
/// the pepper from the keyring (HMAC-SHA256, as one PBKDF2 round), so the wrapped key alone isn't
/// enough to try PINs against.
fn kek(pin: &str, salt: &[u8], pepper: Option<&[u8; 32]>) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pin.as_bytes(), salt, ROUNDS, &mut out);
    if let Some(p) = pepper {
        let mut mixed = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&out, p, 1, &mut mixed);
        guard::wipe(&mut out);
        out = mixed;
    }
    out
}

/// What [VaultFile::v] is for a key wrapped with the pepper.
const WITH_PEPPER: u32 = 2;

#[derive(Serialize, Deserialize, Default)]
struct VaultFile {
    salt: String,
    wrapped: String,
    pin_len: usize,
    /// 0 (releases before the pepper): PBKDF2 only. 2: with the keyring pepper.
    #[serde(default)]
    v: u32,
}

// ---------- State on disk (not secret) ----------

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct LockState {
    failed: u32,
    lockout_remaining_s: i64,
    lockout_base_s: i64,
    lockout_boot: String,
    pin_used_s: i64,
    pin_used_boot: String,
}

fn state_path() -> std::path::PathBuf {
    super::data_dir().join("lock.json")
}
fn load_state() -> LockState {
    std::fs::read(state_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn save_state(s: &LockState) {
    let p = state_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = guard::write_private(&p, &serde_json::to_vec(s).unwrap_or_default());
}

// ---------- The keyring's copy of the lock state ----------

/// The keyring also knows that a lock is set and how many wrong PINs there were, so deleting
/// the app's files neither turns the lock off nor resets the wait.
fn mark_of(st: &LockState) -> guard::Mark {
    guard::Mark { on: enabled(), failed: st.failed, wait_ms: st.lockout_remaining_s.max(0) * 1000 }
}

async fn sync_mark() {
    let m = mark_of(&load_state());
    let _ = tokio::task::spawn_blocking(move || {
        if m.on {
            guard::mark_save(crate::app_id(), &m);
        } else {
            let _ = guard::mark_clear(crate::app_id());
        }
    })
    .await;
}

/// Takes the lock out of the keyring; false when it didn't answer (the lock then has to stay).
async fn clear_mark() -> bool {
    tokio::task::spawn_blocking(|| guard::mark_clear(crate::app_id())).await.unwrap_or(false)
}

/// Call once at start (on a thread: it asks the keyring): brings the app's files and the keyring's copy in
/// line. A lock the keyring knows of is on even when the files are gone, and the larger wrong-PIN
/// count and wait win. A lock set by a release before this is written to the keyring here. With
/// a keyring that doesn't answer, the files are what counts, as before.
/// True when a lock was turned back on: the caller shows the lock screen.
pub fn reconcile() -> bool {
    let mut restored = false;
    guard::make_private(&state_path());
    let mut st = load_state();
    match guard::mark_load(crate::app_id()) {
        Ok(Some(m)) if m.on => {
            let mut changed = false;
            if !enabled() {
                restored = true;
                let mut p = crate::data::prefs::load();
                p.app_lock = true;
                crate::data::prefs::save(&p);
            }
            if m.failed > st.failed {
                st.failed = m.failed;
                changed = true;
            }
            if m.wait_ms > st.lockout_remaining_s.max(0) * 1000 {
                st.lockout_remaining_s = (m.wait_ms + 999) / 1000;
                st.lockout_base_s = now_s();
                st.lockout_boot = boot_id();
                changed = true;
            }
            if changed {
                save_state(&st);
            }
        }
        Ok(_) if enabled() => {
            guard::mark_save(crate::app_id(), &mark_of(&st));
        }
        _ => {}
    }
    restored
}

// ---------- Public API ----------

pub fn enabled() -> bool {
    crate::data::prefs::load().app_lock
}

pub fn is_open() -> bool {
    KEY.lock().unwrap().is_some()
}

/// MailCtrl is locked: the lock screen shows and nothing is sent.
pub fn is_locked() -> bool {
    LOCKED.load(Ordering::SeqCst)
}

pub fn is_sealed(v: &str) -> bool {
    v.starts_with(SEALED)
}

pub fn seal(plain: &str) -> Option<String> {
    let k = (*KEY.lock().unwrap())?;
    Some(format!("{SEALED}{}", b64().encode(aes_seal(&k, plain.as_bytes()))))
}

pub fn open(sealed: &str) -> Option<String> {
    let k = (*KEY.lock().unwrap())?;
    let raw = b64().decode(sealed.strip_prefix(SEALED)?).ok()?;
    String::from_utf8(aes_open(&k, &raw)?).ok()
}

/// Too obvious PINs (all the same digit, or a run like 123456) are refused.
pub fn too_easy(pin: &str) -> bool {
    let distinct: std::collections::HashSet<char> = pin.chars().collect();
    distinct.len() == 1 || "0123456789012".contains(pin) || "9876543210987".contains(pin)
}

async fn store_pin(pin: &str, key: &[u8; 32]) -> bool {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let p = pin.to_string();
    // Without the pepper (a keyring that doesn't answer) nothing is stored: the old PIN stays.
    let Some(mut k) = tokio::task::spawn_blocking(move || guard::pepper(crate::app_id(), true).map(|pepper| kek(&p, &salt, Some(&pepper)))).await.ok().flatten() else { return false };
    let wrapped = aes_seal(&k, key);
    guard::wipe(&mut k);
    let file = VaultFile { salt: b64().encode(salt), wrapped: b64().encode(wrapped), pin_len: pin.len(), v: WITH_PEPPER };
    kr_put("vault", "MailCtrl app lock", serde_json::to_vec(&file).unwrap_or_default()).await
}

/// Turns the app lock on with [pin]: passwords are sealed from now on (unless background checks are on).
pub async fn set_up(pin: String) -> bool {
    // A lock the keyring still knows of (its mark couldn't be read at the start) is never replaced: what is
    // sealed with it would be lost.
    if tokio::task::spawn_blocking(reconcile).await.unwrap_or(true) {
        lock();
        return false;
    }
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    if !store_pin(&pin, &key).await {
        return false;
    }
    *KEY.lock().unwrap() = Some(key);
    let mut p = crate::data::prefs::load();
    p.app_lock = true;
    crate::data::prefs::save(&p);
    mark_pin_used();
    UNLOCKED_ONCE.store(true, Ordering::SeqCst);
    sync_mark().await;
    // Drafts are sealed with the PIN, and passwords too when notifications are off.
    crate::data::accounts::apply_sealing(crate::data::accounts::seal_policy()).await;
    crate::data::drafts::reseal_all();
    true
}

/// A new PIN for the same vault key (needs it open).
pub async fn change_pin(pin: String) -> bool {
    let Some(key) = *KEY.lock().unwrap() else { return false };
    let ok = store_pin(&pin, &key).await;
    if ok {
        mark_pin_used();
    }
    ok
}

/// Turns the app lock off (after the PIN was checked): passwords and drafts are unsealed first. False when
/// the keyring didn't answer: the lock is then still on. The vault only goes when nothing is sealed with it.
#[must_use]
pub async fn disable() -> bool {
    use crate::data::{accounts, drafts};
    if !(accounts::apply_sealing(false).await && drafts::unseal_all() && clear_mark().await) {
        accounts::apply_sealing(accounts::seal_policy()).await;
        drafts::reseal_all();
        return false;
    }
    let mut p = crate::data::prefs::load();
    p.app_lock = false;
    p.app_lock_fingerprint = false;
    crate::data::prefs::save(&p);
    kr_delete("vault").await;
    kr_delete("vault-bio").await;
    drop_key();
    LOCKED.store(false, Ordering::SeqCst);
    let _ = tokio::task::spawn_blocking(|| guard::pepper_clear(crate::app_id())).await;
    true
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PinResult {
    Ok,
    Wrong,
    LockedOut,
    /// The keyring didn't answer, so the PIN wasn't checked (and the try isn't counted).
    NoKeyring,
    /// The keyring answered and no longer has what the PIN is checked with: no PIN can open the lock any
    /// more. Not a wrong PIN, and not counted.
    KeyGone,
}

/// One PIN check at a time: a second try (say, Enter on a keyboard while the first is still being
/// checked) waits its turn, and then sees the wait a wrong PIN before it may have started.
static PIN_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Checks [pin] (slow on purpose). Every try is counted before it's checked.
pub async fn unlock_with_pin(pin: String) -> PinResult {
    let _gate = PIN_GATE.lock().await;
    if lockout_remaining() > 0 {
        return PinResult::LockedOut;
    }
    let t0 = std::time::Instant::now();
    let dbg = crate::hook!("MAILCTRL_DEBUG").ok().is_some();
    // Somebody is at the PIN page: the keyring's own password prompt may show again.
    super::secret::ask_again();
    let file = match kr_get("vault").await {
        Ok(v) => v.and_then(|b| serde_json::from_slice::<VaultFile>(&b).ok()),
        Err(()) => return PinResult::NoKeyring,
    };
    let Some(file) = file else { return PinResult::KeyGone };
    let (Ok(salt), Ok(wrapped)) = (b64().decode(&file.salt), b64().decode(&file.wrapped)) else { return PinResult::KeyGone };
    let peppered = file.v >= WITH_PEPPER;
    let pepper = if peppered {
        match kr_get("lock-pepper").await {
            Ok(v) => match v.and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()) {
                Some(p) => Some(p),
                None => return PinResult::KeyGone,
            },
            Err(()) => return PinResult::NoKeyring,
        }
    } else {
        None
    };
    if dbg {
        eprintln!("vault read in {:?}", t0.elapsed());
    }
    let mut st = load_state();
    st.failed += 1;
    let fails = st.failed;
    save_state(&st);
    let pin2 = pin.clone();
    let Ok(mut k) = tokio::task::spawn_blocking(move || kek(&pin2, &salt, pepper.as_ref())).await else { return PinResult::Wrong };
    if dbg {
        eprintln!("key derived after {:?}", t0.elapsed());
    }
    match aes_open(&k, &wrapped).and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()) {
        Some(key) => {
            guard::wipe(&mut k);
            let mut st = load_state();
            st.failed = 0;
            st.lockout_remaining_s = 0;
            save_state(&st);
            *KEY.lock().unwrap() = Some(key);
            mark_pin_used();
            // A PIN from a release before the pepper is wrapped again with it (the old item stays
            // as it was when that doesn't work, and is tried again next time).
            if !peppered {
                let _ = store_pin(&pin, &key).await;
            }
            sync_mark().await;
            crate::data::reset::cancel();
            PinResult::Ok
        }
        None => {
            guard::wipe(&mut k);
            if fails >= MAX_TRIES {
                let shift = ((fails - MAX_TRIES) / MAX_TRIES).min(5);
                start_lockout((30i64 << shift).min(900));
            }
            sync_mark().await;
            PinResult::Wrong
        }
    }
}

fn mark_pin_used() {
    let mut st = load_state();
    st.pin_used_s = now_s();
    st.pin_used_boot = boot_id();
    save_state(&st);
}

/// The fingerprint may not be used now: after a restart, or 72 hours after the PIN was last used.
pub fn pin_required() -> bool {
    let st = load_state();
    st.pin_used_boot != boot_id() || now_s() - st.pin_used_s > PIN_EVERY_S
}

fn start_lockout(seconds: i64) {
    let mut st = load_state();
    st.lockout_remaining_s = seconds;
    st.lockout_base_s = now_s();
    st.lockout_boot = boot_id();
    save_state(&st);
}

/// Seconds of wrong-PIN wait left (0 when none). After a restart it continues from the last checkpoint.
pub fn lockout_remaining() -> i64 {
    let mut st = load_state();
    if st.lockout_remaining_s <= 0 {
        return 0;
    }
    let now = now_s();
    let rebooted = st.lockout_boot != boot_id() || now < st.lockout_base_s;
    let left = if rebooted { st.lockout_remaining_s } else { (st.lockout_remaining_s - (now - st.lockout_base_s)).max(0) };
    st.lockout_remaining_s = left;
    st.lockout_base_s = now;
    st.lockout_boot = boot_id();
    save_state(&st);
    left
}

/// Fingerprint unlock on: a copy of the vault key for fprintd to release.
pub async fn enable_fingerprint() -> bool {
    let Some(key) = *KEY.lock().unwrap() else { return false };
    if !kr_put("vault-bio", "MailCtrl fingerprint unlock", key.to_vec()).await {
        return false;
    }
    let mut p = crate::data::prefs::load();
    p.app_lock_fingerprint = true;
    crate::data::prefs::save(&p);
    true
}

pub async fn disable_fingerprint() {
    kr_delete("vault-bio").await;
    let mut p = crate::data::prefs::load();
    p.app_lock_fingerprint = false;
    crate::data::prefs::save(&p);
}

/// After fprintd matched: opens the vault with the fingerprint copy.
pub async fn unlock_with_fingerprint() -> bool {
    if pin_required() || lockout_remaining() > 0 {
        return false;
    }
    let Ok(Some(v)) = kr_get("vault-bio").await else { return false };
    let Ok(key) = <[u8; 32]>::try_from(v.as_slice()) else { return false };
    *KEY.lock().unwrap() = Some(key);
    true
}

/// "Forgot PIN?": the vault and its copies go (everything else is already gone, see reset.rs). False when
/// the keyring didn't answer: the lock is still on, and this is done again.
#[must_use]
pub async fn reset() -> bool {
    if !clear_mark().await {
        return false;
    }
    kr_delete("vault").await;
    kr_delete("vault-bio").await;
    drop_key();
    let _ = std::fs::remove_file(state_path());
    let mut p = crate::data::prefs::load();
    p.app_lock = false;
    p.app_lock_fingerprint = false;
    crate::data::prefs::save(&p);
    LOCKED.store(false, Ordering::SeqCst);
    let _ = tokio::task::spawn_blocking(|| guard::pepper_clear(crate::app_id())).await;
    true
}

/// The key leaves memory, overwritten first.
fn drop_key() {
    let mut k = KEY.lock().unwrap();
    if let Some(key) = k.as_mut() {
        guard::wipe(key);
    }
    *k = None;
}

// ---------- Locking and unlocking the app ----------

/// Locks now: the key and every decrypted password leave memory.
pub fn lock() {
    if !enabled() {
        return;
    }
    LOCKED.store(true, Ordering::SeqCst);
    drop_key();
    crate::data::accounts::forget_secrets();
    crate::on_locked();
}

pub fn unlocked() {
    LOCKED.store(false, Ordering::SeqCst);
    LEFT_AT.store(0, Ordering::SeqCst);
    UNLOCKED_ONCE.store(true, Ordering::SeqCst);
}

/// Opening a link in the browser doesn't count as leaving, unless away for more than 5 minutes.
pub fn expect_return() {
    EXPECT_RETURN.store(now_s(), Ordering::SeqCst);
}

pub fn left_app() {
    LEFT_AT.store(now_s(), Ordering::SeqCst);
}

/// Whether the lock screen should show now (at start, or after the "Lock again" time away).
pub fn needs_unlock() -> bool {
    if !enabled() {
        return false;
    }
    if is_locked() || !UNLOCKED_ONCE.load(Ordering::SeqCst) || !is_open() {
        return true;
    }
    let left = LEFT_AT.load(Ordering::SeqCst);
    if left == 0 {
        return false;
    }
    let away = now_s() - left;
    let expected = EXPECT_RETURN.swap(0, Ordering::SeqCst);
    if expected > 0 && left - expected < 5 && away < 300 {
        LEFT_AT.store(0, Ordering::SeqCst);
        return false;
    }
    let timeout = crate::data::prefs::load().lock_timeout;
    if timeout < 0 {
        return false;
    }
    away >= timeout
}

/// Fingerprint check through fprintd (net.reactivated.Fprint), when the phone has it.
pub async fn verify_fingerprint() -> bool {
    use gtk::gio;
    let Ok(conn) = gio::bus_get_future(gio::BusType::System).await else { return false };
    let Ok(dev) = conn
        .call_future(Some("net.reactivated.Fprint"), "/net/reactivated/Fprint/Manager", "net.reactivated.Fprint.Manager", "GetDefaultDevice", None, None, gio::DBusCallFlags::NONE, 5000)
        .await
    else {
        return false;
    };
    let Some((path,)) = dev.get::<(gtk::glib::variant::ObjectPath,)>() else { return false };
    let path = path.as_str().to_string();
    let iface = "net.reactivated.Fprint.Device";
    let user = gtk::glib::user_name().to_string_lossy().to_string();
    if conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "Claim", Some(&(user,).into()), None, gio::DBusCallFlags::NONE, 5000).await.is_err() {
        return false;
    }
    let (tx, rx) = async_channel::bounded::<bool>(1);
    #[allow(deprecated)]
    let sub = conn.signal_subscribe(Some("net.reactivated.Fprint"), Some(iface), Some("VerifyStatus"), Some(&path), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, params| {
        if let Some((result, done)) = params.get::<(String, bool)>() {
            if done || result == "verify-match" {
                let _ = tx.try_send(result == "verify-match");
            }
        }
    });
    let started = conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "VerifyStart", Some(&("any",).into()), None, gio::DBusCallFlags::NONE, 5000).await.is_ok();
    let ok = if started {
        match futures_util::future::select(Box::pin(rx.recv()), Box::pin(gtk::glib::timeout_future_seconds(30))).await {
            futures_util::future::Either::Left((r, _)) => r.unwrap_or(false),
            futures_util::future::Either::Right(_) => false,
        }
    } else {
        false
    };
    #[allow(deprecated)]
    conn.signal_unsubscribe(sub);
    let _ = conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "VerifyStop", None, None, gio::DBusCallFlags::NONE, 5000).await;
    let _ = conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "Release", None, None, gio::DBusCallFlags::NONE, 5000).await;
    ok
}

/// Whether fprintd has a fingerprint reader with an enrolled finger for this user.
pub async fn fingerprint_available() -> bool {
    use gtk::gio;
    // Test builds: CTRL_TEST_FINGERPRINT=none acts as a phone without one, so a test never waits for a real finger.
    if crate::hook!("CTRL_TEST_FINGERPRINT").as_deref() == Ok("none") {
        return false;
    }
    let Ok(conn) = gio::bus_get_future(gio::BusType::System).await else { return false };
    let Ok(dev) = conn
        .call_future(Some("net.reactivated.Fprint"), "/net/reactivated/Fprint/Manager", "net.reactivated.Fprint.Manager", "GetDefaultDevice", None, None, gio::DBusCallFlags::NONE, 3000)
        .await
    else {
        return false;
    };
    let Some((path,)) = dev.get::<(gtk::glib::variant::ObjectPath,)>() else { return false };
    let user = gtk::glib::user_name().to_string_lossy().to_string();
    conn.call_future(Some("net.reactivated.Fprint"), path.as_str(), "net.reactivated.Fprint.Device", "ListEnrolledFingers", Some(&(user,).into()), None, gio::DBusCallFlags::NONE, 3000)
        .await
        .ok()
        .and_then(|v| v.get::<(Vec<String>,)>())
        .map(|(f,)| !f.is_empty())
        .unwrap_or(false)
}
