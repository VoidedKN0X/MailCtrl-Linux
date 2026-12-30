// SPDX-License-Identifier: GPL-3.0-only
//! Secrets (KeystoreCrypto.kt, DataKeyStore.kt, SealedFile.kt): the keyring (org.freedesktop.secrets
//! through oo7) stands in for Android's Keystore.
//!
//! - Account passwords are keyring items of their own.
//! - A random 256-bit **data key**, kept in the keyring, encrypts everything MailCtrl keeps in files
//!   (AES-256-GCM): the message lists' senders and subjects, copies of messages, drafts, waiting and snoozed
//!   messages, remembered addresses, OpenPGP keys and S/MIME certificates. Each file is bound to what it
//!   is (its label), so files can't be swapped.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use rand::RngCore;

use super::guard::{self, Secret};
use super::intact::{self, State};

static DATA_KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);

/// A keyring that says nothing (a prompt nobody sees, a stuck service) is given up on after this.
pub const WAIT: Duration = Duration::from_secs(15);

/// The item of this [kind] (and [id], for an account's password) read, written or deleted. Ok(None): the
/// keyring answered and has no such item, or it's done. Err: it didn't answer or refused; then nothing is
/// known, and nothing may be deleted, replaced, made or remembered because of it.
async fn ask(kind: &str, id: &str, what: Secret) -> Result<Option<Vec<u8>>, ()> {
    ask_for(WAIT, kind, id, what).await
}

async fn ask_for(wait: Duration, kind: &str, id: &str, what: Secret) -> Result<Option<Vec<u8>>, ()> {
    // Test builds: MAILCTRL_KEYRING_SILENT=<kind> gives no answer about that kind.
    if crate::hook!("MAILCTRL_KEYRING_SILENT").as_deref() == Ok(kind) {
        return Err(());
    }
    // Test builds: MAILCTRL_KEYRING_SLOW=<kind>:<seconds> makes every answer about that kind take so long.
    if let Some(s) = crate::hook!("MAILCTRL_KEYRING_SLOW").ok().and_then(|v| v.strip_prefix(kind)?.strip_prefix(':')?.parse().ok()) {
        tokio::time::sleep(Duration::from_secs(s)).await;
    }
    let of = (!id.is_empty()).then_some(("id", id));
    tokio::time::timeout(wait, guard::keyring_of(crate::app_id(), kind, of, what)).await.map_err(|_| ())?
}

/// Ok(None): the keyring answered and has none. Err: it didn't answer.
pub async fn kr_get(kind: &str, id: &str) -> Result<Option<Vec<u8>>, ()> {
    ask(kind, id, Secret::Get).await
}

/// Like [kr_get], for a PIN somebody just typed: the question about the keyring's password stays up for two minutes, so there is time
/// to type it. (Every other step has its own limit in guard.rs.)
pub async fn kr_get_asked(kind: &str) -> Result<Option<Vec<u8>>, ()> {
    ask_for(Duration::from_secs(150), kind, "", Secret::Get).await
}

pub async fn kr_put(kind: &str, id: &str, label: &str, value: Vec<u8>) -> bool {
    ask(kind, id, Secret::Put { label: label.into(), value }).await.is_ok()
}

pub async fn kr_delete(kind: &str, id: &str) -> bool {
    ask(kind, id, Secret::Delete).await.is_ok()
}

/// Deletes every item of this [kind]. True when the keyring answered and has none left.
pub async fn kr_erase(kind: &str) -> bool {
    // (Without an id, the attributes fit every item of the kind.)
    ask(kind, "", Secret::Delete).await.is_ok() && ask(kind, "", Secret::Get).await == Ok(None)
}

const DATA: &str = "data-key";

/// The data key, made the first time: (key, whether it's new). Err: the keyring didn't answer, or has
/// something that isn't a key; then nothing is made, as a new key would take the place of the one in use.
async fn get_or_make(ask: impl AsyncFn(Secret) -> Result<Option<Vec<u8>>, ()>) -> Result<([u8; 32], bool), ()> {
    let read = |v: Vec<u8>| <[u8; 32]>::try_from(v.as_slice()).map_err(|_| ());
    if let Some(v) = ask(Secret::GetKey).await? {
        return Ok((read(v)?, false));
    }
    let mut k = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut k);
    ask(Secret::PutNew { label: "MailCtrl data key".into(), value: k.to_vec() }).await?;
    // Only used once it's safely in the keyring; of two made at once, both use the one that's there.
    let back = read(ask(Secret::GetKey).await?.ok_or(())?)?;
    Ok((back, back == k))
}

async fn init() -> bool {
    // Test builds: as in [ask].
    if crate::hook!("MAILCTRL_KEYRING_SILENT").as_deref() == Ok(DATA) {
        return false;
    }
    let Ok((key, new)) = get_or_make(async |what| guard::keyring(crate::app_id(), DATA, what).await).await else { return false };
    if new {
        // Files made with an earlier key can't be read any more. They're put aside, never deleted.
        put_aside(&crate::data::data_dir());
    }
    put_aside_foreign(&crate::data::data_dir(), &key);
    *DATA_KEY.lock().unwrap() = Some(key);
    true
}

/// Everything sealed in [data] gets out of the way of what is made with a new key, under a name of its own: what was
/// put aside before may hold the only copy of a waiting message.
fn put_aside(data: &Path) {
    let dir = data.join("sealed");
    if !dir.is_dir() {
        return;
    }
    let aside = free_name(data);
    if std::fs::rename(&dir, &aside).is_ok() {
        say(&dir, &aside);
    }
}

/// The lists that went from [dir] to [aside] count as unreadable, so the window names them (intact.rs keeps a copy
/// beside where they were, which is how it knows). Drafts and messages are counted by unopened.rs.
fn say(dir: &Path, aside: &Path) {
    for name in ["pgp_keys", "smime_certs", "outbox", "pending", "snoozed", "picture_senders", "mailed_addresses"] {
        let (was, is) = (dir.join(format!("{name}.bin")), aside.join(format!("{name}.bin")));
        if is.is_file() && !was.exists() && std::fs::create_dir_all(dir).is_ok() {
            if std::fs::copy(&is, &was).is_ok() {
                intact::damaged(&was);
            }
            let _ = std::fs::remove_file(&was);
        }
    }
}

fn free_name(data: &Path) -> PathBuf {
    let mut names = std::iter::once("sealed-unreadable".to_string()).chain((2..).map(|n| format!("sealed-unreadable-{n}")));
    names.by_ref().map(|n| data.join(n)).find(|p| std::fs::symlink_metadata(p).is_err()).expect("a free name")
}

/// What was made with another key than [key], or is damaged, never opens again (MailCtrl was stopped between making a
/// key and [put_aside]). In its place it would keep every new message from being kept, and so from being sent.
fn put_aside_foreign(data: &Path, key: &[u8; 32]) {
    let dir = data.join("sealed");
    // (Only what could be read and still doesn't open.)
    let foreign = |p: &Path, label: &str| std::fs::read(p).is_ok_and(|b| open_with(key, label.as_bytes(), &b).is_none());
    let mut away: Vec<PathBuf> = vec![];
    for name in ["outbox", "snoozed", "pending"] {
        if foreign(&dir.join(format!("{name}.bin")), &format!("mailctrl:{name}")) {
            away.push(format!("{name}.bin").into());
            if name == "outbox" {
                away.push("outbox".into());
            }
        }
    }
    for e in std::fs::read_dir(dir.join("drafts")).into_iter().flatten().flatten() {
        if e.path().extension().is_some_and(|x| x == "bin") && foreign(&e.path(), super::drafts::LABEL) {
            away.push(Path::new("drafts").join(e.file_name()));
        }
    }
    if away.is_empty() {
        return;
    }
    let aside = free_name(data);
    for p in away {
        if std::fs::create_dir_all(aside.join(&p).parent().unwrap()).is_ok() {
            let _ = std::fs::rename(dir.join(&p), aside.join(&p));
        }
    }
    say(&dir, &aside);
}

/// The start of MailCtrl is still waiting for the data key.
static STARTING: AtomicBool = AtomicBool::new(true);
static ASK: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Reads (or makes, the first time) the data key; call once at start-up. False when the keyring hasn't
/// answered within [wait]: the sealed files are just unreadable for now. It's asked again until it answers,
/// and then [late] is called.
pub fn start(wait: Duration, late: impl FnOnce() + Send + 'static) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    crate::rt::rt().spawn(async move {
        let mut pause = 5;
        while !init().await {
            let _ = tokio::time::timeout(Duration::from_secs(pause), ASK.notified()).await;
            pause = (pause * 2).min(300);
        }
        let _ = tx.send(());
        if !STARTING.swap(false, Ordering::SeqCst) {
            late();
        }
    });
    rx.recv_timeout(wait).is_ok() || !STARTING.swap(false, Ordering::SeqCst)
}

/// You're here, or you asked to try again: the keyring may show its own password prompt once more.
pub fn ask_again() {
    guard::ask_again();
    if data_key().is_none() {
        ASK.notify_waiters();
    }
}

/// Tests against a real server never touch a keyring.
#[cfg(test)]
pub fn test_data_key() {
    *DATA_KEY.lock().unwrap() = Some([7; 32]);
}

#[cfg(test)]
pub fn test_no_key() {
    *DATA_KEY.lock().unwrap() = None;
}

pub fn data_key() -> Option<[u8; 32]> {
    *DATA_KEY.lock().unwrap()
}

/// AES-256-GCM with [label] as associated data: 12-byte nonce, then ciphertext and tag.
pub fn seal_with(key: &[u8; 32], label: &[u8], plain: &[u8]) -> Vec<u8> {
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).expect("key");
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    let nonce = aes_gcm::Nonce::from_slice(&iv);
    let mut out = iv.to_vec();
    out.extend(c.encrypt(nonce, Payload { msg: plain, aad: label }).expect("encrypt"));
    out
}

pub fn open_with(key: &[u8; 32], label: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 28 {
        return None;
    }
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).ok()?;
    let nonce = aes_gcm::Nonce::from_slice(&data[..12]);
    c.decrypt(nonce, Payload { msg: &data[12..], aad: label }).ok()
}

/// Seals with the data key; None when there is none.
pub fn seal(label: &str, plain: &[u8]) -> Option<Vec<u8>> {
    let k = data_key()?;
    Some(seal_with(&k, label.as_bytes(), plain))
}

pub fn open(label: &str, data: &[u8]) -> Option<Vec<u8>> {
    let k = data_key()?;
    open_with(&k, label.as_bytes(), data)
}

/// Writes [bytes] to [path] in one step (a temporary file, then renamed), readable by you only. For what can be had
/// again (lists and copies of messages); the rest with intact::write.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// A JSON value kept sealed in a file of its own (SealedJsonFile.kt).
pub struct SealedJson {
    pub path: PathBuf,
    pub label: String,
}

impl SealedJson {
    pub fn new(name: &str) -> Self {
        Self { path: crate::data::data_dir().join("sealed").join(format!("{name}.bin")), label: format!("mailctrl:{name}") }
    }

    /// The value, or the default when there's none. Err(()) when the file is there but can't be opened now. What is
    /// damaged is kept, and the rest of it is the value (intact.rs).
    pub fn read<T: serde::de::DeserializeOwned + serde::Serialize + Default>(&self) -> Result<T, ()> {
        // (Without the key nothing is known about it.)
        self.read_with(data_key()).map(|(v, _)| v)
    }

    /// [read], and whether it is [State::Damaged]: then a field that got lost has its usual value.
    pub fn read_checked<T: serde::de::DeserializeOwned + serde::Serialize + Default>(&self) -> Result<(T, State), ()> {
        self.read_with(data_key())
    }

    fn read_with<T: serde::de::DeserializeOwned + serde::Serialize + Default>(&self, key: Option<[u8; 32]>) -> Result<(T, State), ()> {
        // One that is there but can't be read: taken for empty, it would be written over.
        let Some(bytes) = intact::bytes(&self.path).map_err(|_| ())? else { return Ok((T::default(), State::Missing)) };
        let (v, state) = match open_with(&key.ok_or(())?, self.label.as_bytes(), &bytes) {
            Some(plain) => intact::parse(&self.path, &plain),
            // The key is there and doesn't open it: damaged. Kept as it is, and gone on without it.
            None => (T::default(), intact::damaged(&self.path)),
        };
        if state == State::Untouchable { Err(()) } else { Ok((v, state)) }
    }

    pub fn write<T: serde::Serialize>(&self, v: &T) -> bool {
        let Ok(json) = serde_json::to_vec(v) else { return false };
        let Some(sealed) = seal(&self.label, &json) else { return false };
        intact::write(&self.path, &sealed).is_ok()
    }
}

#[cfg(test)]
mod keyring_tests {
    use super::*;
    use std::cell::RefCell;

    /// A keyring with one place: `up` says whether it answers.
    struct Fake {
        item: RefCell<Option<Vec<u8>>>,
        up: RefCell<Vec<bool>>,
    }

    impl Fake {
        fn new(item: Option<Vec<u8>>, up: &[bool]) -> Self {
            Self { item: RefCell::new(item), up: RefCell::new(up.to_vec()) }
        }
        fn ask(&self, what: Secret) -> Result<Option<Vec<u8>>, ()> {
            let mut up = self.up.borrow_mut();
            if !(if up.len() > 1 { up.remove(0) } else { up[0] }) {
                return Err(());
            }
            let mut item = self.item.borrow_mut();
            match what {
                Secret::Get | Secret::GetKey => return Ok(item.clone()),
                Secret::Put { value, .. } => *item = Some(value),
                Secret::PutNew { value, .. } => *item = Some(item.take().unwrap_or(value)),
                Secret::Delete => *item = None,
            }
            Ok(None)
        }
    }

    #[test]
    fn a_damaged_file_is_kept_and_a_closed_one_left_alone() {
        let d = std::env::temp_dir().join(format!("mailctrl-sealed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (key, f) = ([5; 32], SealedJson { path: d.join("list.bin"), label: "mailctrl:list".into() });
        let read = |k| f.read_with::<Vec<(String, u32)>>(k);
        let put = |json: &[u8]| std::fs::write(&f.path, seal_with(&key, f.label.as_bytes(), json)).unwrap();
        assert_eq!(read(None), Ok((vec![], State::Missing)), "there is none");
        put(br#"[["a",1]]"#);
        // No key yet: nothing is known, and nothing is said about it.
        assert_eq!(read(None), Err(()));
        assert!(intact::complete(&f.path));
        assert_eq!(read(Some(key)), Ok((vec![("a".into(), 1)], State::Good)));
        // A row that makes no sense costs only itself.
        put(br#"[["a",1],["b","x"],["c",3]]"#);
        assert_eq!(read(Some(key)), Ok((vec![("a".into(), 1), ("c".into(), 3)], State::Damaged)));
        assert!(!intact::complete(&f.path));
        // Doesn't open with the key: kept as it is.
        std::fs::write(&f.path, "nonsense").unwrap();
        assert_eq!(read(Some(key)), Ok((vec![], State::Damaged)));
        let kept: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".unreadable-")).filter_map(|e| std::fs::read_to_string(e.path()).ok()).collect();
        assert_eq!(kept, ["nonsense"], "and the other one, which isn't text");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_read_never_makes_a_key() {
        crate::rt::rt().block_on(async {
            let old = vec![9u8; 32];
            // Silent for the read, back for whatever would come next: nothing comes next.
            let k = Fake::new(Some(old.clone()), &[false, true]);
            assert_eq!(get_or_make(async |w| k.ask(w)).await, Err(()));
            assert_eq!(*k.item.borrow(), Some(old));
            assert_eq!(get_or_make(async |w| k.ask(w)).await, Ok(([9; 32], false)));
            // Something that isn't a key isn't replaced either.
            let k = Fake::new(Some(b"odd".to_vec()), &[true]);
            assert_eq!(get_or_make(async |w| k.ask(w)).await, Err(()));
            assert_eq!(*k.item.borrow(), Some(b"odd".to_vec()));
            // None there: one is made, once, and only used when it reads back.
            let k = Fake::new(None, &[true]);
            let (made, new) = get_or_make(async |w| k.ask(w)).await.unwrap();
            assert!(new);
            assert_eq!(get_or_make(async |w| k.ask(w)).await, Ok((made, false)));
            let k = Fake::new(None, &[true, true, false]);
            assert_eq!(get_or_make(async |w| k.ask(w)).await, Err(()));
        });
    }
}

#[cfg(test)]
mod aside_tests {
    use super::*;

    /// A key that is lost again and again: what was put aside before is never touched.
    #[test]
    fn what_another_key_made_does_not_stay_in_the_way() {
        let d = std::env::temp_dir().join(format!("mailctrl-foreign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (now, before) = ([1; 32], [2; 32]);
        put_aside_foreign(&d, &now);
        assert!(!d.exists());
        let put = |f: &str, key: &[u8; 32], label: &str| {
            let p = d.join("sealed").join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, seal_with(key, label.as_bytes(), b"x")).unwrap();
        };
        put("snoozed.bin", &now, "mailctrl:snoozed");
        put("drafts/a.bin", &now, "mailctrl:draft");
        put_aside_foreign(&d, &now);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "nothing to put aside");
        put("outbox.bin", &before, "mailctrl:outbox");
        put("outbox/w.msg", &before, "mailctrl:outbox-message");
        put("drafts/b.bin", &before, "mailctrl:draft");
        put_aside_foreign(&d, &now);
        let there = |f: &str| d.join(f).is_file();
        for f in ["sealed/snoozed.bin", "sealed/drafts/a.bin", "sealed-unreadable/outbox.bin", "sealed-unreadable/outbox/w.msg", "sealed-unreadable/drafts/b.bin"] {
            assert!(there(f), "{f}");
        }
        assert!(!there("sealed/outbox.bin") && !there("sealed/drafts/b.bin"));
        // The window says so, and names only what it was.
        let whole = |f: &str| intact::complete(&d.join("sealed").join(f));
        assert!(!whole("outbox.bin") && whole("snoozed.bin") && whole("pending.bin"));
        assert!(intact::take_notice(&d.join("sealed")) && !intact::take_notice(&d.join("sealed")));
        // The key itself was lost: the same for everything it sealed.
        put("pgp_keys.bin", &before, "mailctrl:pgp_keys");
        put_aside(&d);
        assert!(there("sealed-unreadable-2/pgp_keys.bin") && !there("sealed/pgp_keys.bin"));
        assert!(!whole("pgp_keys.bin") && !whole("snoozed.bin") && whole("pending.bin"));
        assert!(intact::take_notice(&d.join("sealed")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_was_put_aside_stays() {
        let d = std::env::temp_dir().join(format!("mailctrl-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        put_aside(&d);
        assert!(!d.exists(), "nothing there, nothing made");
        for n in 0..4 {
            let msg = d.join("sealed/outbox").join("w-1.msg");
            std::fs::create_dir_all(msg.parent().unwrap()).unwrap();
            std::fs::write(&msg, format!("waiting {n}")).unwrap();
            put_aside(&d);
            assert!(!d.join("sealed").exists());
        }
        let mut kept: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| std::fs::read_to_string(e.path().join("outbox/w-1.msg")).unwrap()).collect();
        kept.sort();
        assert_eq!(kept, ["waiting 0", "waiting 1", "waiting 2", "waiting 3"]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
