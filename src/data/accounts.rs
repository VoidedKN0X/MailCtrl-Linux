// SPDX-License-Identifier: GPL-3.0-only
//! Your accounts (Accounts.kt): plain JSON in ~/.config/mailctrl (no secrets); passwords live in the
//! keyring, and with the app lock on and notifications off they're sealed with the app PIN inside that.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::mail::{Security, ServerConfig};

use super::intact::{self, State};
use super::secret;

/// Another address (and name) you can send from with the same account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Identity {
    pub email: String,
    /// The name people see; empty for the account's own sender name.
    pub name: String,
    /// Its own signature; empty for the account's signature.
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub sender_name: String,
    pub label: String,
    pub imap: ServerConfig,
    pub smtp: ServerConfig,
    /// SHA-256 fingerprints of server certificates you chose to trust (self-signed, private CA).
    pub trusted_certs: Vec<String>,
    pub save_sent: bool,
    pub signature: String,
    pub notify: bool,
    pub sent_folder: Option<String>,
    pub drafts_folder: Option<String>,
    pub trash_folder: Option<String>,
    pub archive_folder: Option<String>,
    pub junk_folder: Option<String>,
    /// Your own OpenPGP key for this account (fingerprint).
    pub pgp_key: Option<String>,
    /// Your own S/MIME certificate for this account (SHA-256 fingerprint).
    pub smime_cert: Option<String>,
    pub autocrypt: bool,
    /// An index into the account colours, or -1 for one picked from the account.
    pub color: i32,
    /// Shown in "All inboxes".
    pub unified: bool,
    pub identities: Vec<Identity>,
    /// The password was removed ("Forgot PIN?") and has to be typed again.
    pub needs_password: bool,
    /// Where the incoming mail server lets you keep filters (ManageSieve).
    pub sieve_port: u16,
    /// A random number of the password, new with each: what refused.rs knows it by (the password is only in the keyring).
    pub password_no: String,
}

/// Which of an account's two servers.
#[derive(Clone, Copy)]
pub enum Which {
    Incoming,
    Outgoing,
}

/// You asked for it (or the account goes): what was refused before may go out once more.
pub fn ask_again(id: &str) {
    crate::refused::forget(&format!("{id} in"));
    crate::refused::forget(&format!("{id} out"));
}

/// One sign-in, as refused.rs knows it.
pub struct SignIn {
    account: String,
    incoming: bool,
    id: String,
    /// (Passwords from before 1.0.31 have no number.)
    stored: String,
}

/// Per sign-in: when the server took it last, and how often one ended (taken or not).
#[derive(Default, Clone)]
struct Lately {
    taken: Option<std::time::Instant>,
    ended: u32,
    /// The last one ended with an unclear no: only for those that were already waiting for it.
    unclear: Option<crate::mail::MailError>,
    ahead: Arc<tokio::sync::Mutex<()>>,
}

static LATELY: Mutex<BTreeMap<String, Lately>> = Mutex::new(BTreeMap::new());

impl SignIn {
    fn lately<T>(&self, f: impl FnOnce(&mut Lately) -> T) -> T {
        f(LATELY.lock().unwrap_or_else(|e| e.into_inner()).entry(self.id.clone()).or_default())
    }

    /// How many sign-ins ended so far: noted by whoever starts to wait, for [turn].
    pub fn came(&self) -> u32 {
        self.lately(|l| l.ended)
    }

    /// Before the password is sent. When the server didn't take it lately, one connection goes ahead (while the guard lives) and
    /// the others wait for its answer: a wrong password that goes out several times at once may block the address.
    pub async fn turn(&self, came: u32) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, crate::mail::MailError> {
        self.known_refused()?;
        let before = self.lately(|l| l.clone());
        if before.taken.is_some_and(|t| t.elapsed().as_secs() < 600) {
            return Ok(None);
        }
        let ahead = before.ahead.lock_owned().await;
        self.known_refused()?;
        // (Taken, or not reached: nobody waits for that one by one.)
        match self.lately(|l| (l.ended != came, l.unclear.clone())) {
            (true, Some(no)) => Err(no),
            (true, None) => Ok(None),
            (false, _) => Ok(Some(ahead)),
        }
    }

    /// The server refused exactly this before: it isn't sent.
    pub fn known_refused(&self) -> Result<(), crate::mail::MailError> {
        if crate::refused::is(&self.id, &self.stored) { Err(crate::mail::refused_error("")) } else { Ok(()) }
    }

    /// What the server said to it.
    pub fn told<T>(&self, r: Result<T, crate::mail::MailError>) -> Result<T, crate::mail::MailError> {
        self.lately(|l| {
            l.ended += 1;
            l.taken = r.is_ok().then(std::time::Instant::now);
            l.unclear = match &r {
                Err(e @ crate::mail::MailError::Auth(_)) => Some(e.clone()),
                _ => None,
            };
        });
        match &r {
            Err(crate::mail::MailError::Refused(_)) if self.known_refused().is_ok() => {
                crate::refused::remember(&self.id, &self.stored);
                // (A message that isn't sent is said by itself.)
                if self.incoming {
                    crate::bg::notify_refused(&self.account);
                }
            }
            Ok(_) if crate::refused::is(&self.id, &self.stored) => crate::refused::forget(&self.id),
            _ => {}
        }
        r
    }
}

impl Default for Account {
    fn default() -> Self {
        Self {
            id: new_id(),
            email: String::new(),
            sender_name: String::new(),
            label: String::new(),
            imap: ServerConfig::default(),
            smtp: ServerConfig::default(),
            trusted_certs: vec![],
            save_sent: true,
            signature: String::new(),
            notify: true,
            sent_folder: None,
            drafts_folder: None,
            trash_folder: None,
            archive_folder: None,
            junk_folder: None,
            pgp_key: None,
            smime_cert: None,
            autocrypt: false,
            color: -1,
            unified: true,
            identities: vec![],
            needs_password: false,
            sieve_port: crate::mail::sieve::PORT,
            password_no: String::new(),
        }
    }
}

impl Account {
    pub fn sign_in(&self, which: Which) -> SignIn {
        let (at, server) = match which {
            Which::Incoming => ("in", &self.imap),
            Which::Outgoing => ("out", &self.smtp),
        };
        SignIn { account: self.id.clone(), incoming: matches!(which, Which::Incoming), id: format!("{} {at}", self.id), stored: format!("{} {} {} {}", self.password_no, server.host, server.port, server.username) }
    }

    pub fn title(&self) -> String {
        if self.label.trim().is_empty() { self.email.clone() } else { self.label.trim().to_string() }
    }
    /// Every address this account can send from: its own first, then its identities.
    pub fn senders(&self) -> Vec<Identity> {
        let mut v = vec![Identity { email: self.email.clone(), name: self.sender_name.clone(), signature: self.signature.clone() }];
        v.extend(self.identities.iter().filter(|i| !i.email.eq_ignore_ascii_case(&self.email)).cloned());
        v
    }
    /// The identity for [address], or the account's own when it's empty or unknown.
    pub fn sender(&self, address: Option<&str>) -> Identity {
        let all = self.senders();
        let found = address
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .and_then(|a| all.iter().find(|i| i.email.eq_ignore_ascii_case(a)).cloned())
            .unwrap_or_else(|| all[0].clone());
        Identity {
            email: found.email,
            name: if found.name.trim().is_empty() { self.sender_name.clone() } else { found.name },
            signature: if found.signature.trim().is_empty() { self.signature.clone() } else { found.signature },
        }
    }
    pub fn is_own(&self, address: &str) -> bool {
        self.senders().iter().any(|i| i.email.eq_ignore_ascii_case(address.trim()))
    }
    /// Mail travels unencrypted to and from at least one of the servers.
    pub fn unencrypted(&self) -> bool {
        self.imap.security == Security::None || self.smtp.security == Security::None
    }
}

/// The colours an account can have in lists and notifications, the same set senders' avatars use.
pub const PALETTE: [(u8, u8, u8); 8] = [
    (0x81, 0x8C, 0xF8),
    (0x7F, 0xC8, 0xF8),
    (0x8B, 0xD8, 0xC6),
    (0xF4, 0xC7, 0x6B),
    (0xF2, 0xA0, 0xA0),
    (0xA6, 0xD6, 0x8A),
    (0xF2, 0xB8, 0x80),
    (0x9F, 0xB4, 0xF2),
];

/// Java's String.hashCode, so a key gets the same colour as on Android.
pub fn java_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u as i32);
    }
    h
}

/// A steady colour picked from [key] (an account id, a sender's address), as an index into [PALETTE].
pub fn color_index_for_key(key: &str) -> usize {
    (java_hash(&key.to_lowercase()).unsigned_abs() as usize) % PALETTE.len()
}

/// The account's own colour (an index into [PALETTE]): the one you picked, or one picked from the account.
pub fn color_index(a: &Account) -> usize {
    if a.color >= 0 && (a.color as usize) < PALETTE.len() { a.color as usize } else { color_index_for_key(&a.id) }
}

pub fn new_id() -> String {
    crate::mail::mime::uuid_v4()
}

// ------------------------------------------------------------------ presets

/// Server settings MailCtrl knows for an address, or a best guess.
#[allow(dead_code)]
pub struct Preset {
    pub imap: ServerConfig,
    pub smtp: ServerConfig,
    pub save_sent: bool,
    /// The server address can't be known (it's on your own network): ask for it.
    pub needs_host: bool,
    /// A Proton Mail address: read through hydroxide or Proton Mail Bridge on your own network.
    pub proton: bool,
    pub known: bool,
}

pub fn domain_of(email: &str) -> String {
    email.rsplit_once('@').map(|(_, d)| d.trim().to_lowercase()).unwrap_or_default()
}

const LOCAL_SUFFIXES: [&str; 5] = [".lan", ".local", ".home.arpa", ".internal", ".ts.net"];

/// A host that can only be on your own network, your tailnet or this phone: a private or loopback
/// address, a name without a dot, or a name ending in .lan, .local, .home.arpa, .internal or
/// .ts.net. Only such servers may be used without encryption ("None").
pub fn is_private_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']).to_lowercase();
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v) => {
                let [a, b, ..] = v.octets();
                a == 10 || a == 127 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 169 && b == 254) || (a == 100 && (64..=127).contains(&b))
            }
            std::net::IpAddr::V6(v) => {
                let s = v.segments();
                v.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
            }
        };
    }
    if !h.contains('.') {
        return !h.is_empty();
    }
    LOCAL_SUFFIXES.iter().any(|s| h.ends_with(s))
}

/// The server of `new` that would be used without encryption on a public address, unless the
/// account was already set up that way (`old`): what is saved keeps working, with its warning.
pub fn refused_unencrypted(new: &Account, old: Option<&Account>) -> Option<String> {
    let bad = |s: &ServerConfig, o: Option<&ServerConfig>| s.security == Security::None && !is_private_host(&s.host) && o != Some(s);
    if bad(&new.imap, old.map(|o| &o.imap)) {
        Some(new.imap.host.clone())
    } else if bad(&new.smtp, old.map(|o| &o.smtp)) {
        Some(new.smtp.host.clone())
    } else {
        None
    }
}

const PROTON: [&str; 4] = ["proton.me", "protonmail.com", "protonmail.ch", "pm.me"];

pub fn is_proton(email: &str) -> bool {
    PROTON.contains(&domain_of(email).as_str())
}

/// Tutanota has no IMAP at all.
pub fn unsupported(email: &str) -> bool {
    ["tutanota.com", "tutanota.de", "tutamail.com", "tuta.io", "keemail.me", "tuta.com"].contains(&domain_of(email).as_str())
}

/// Gmail shows app passwords in groups with spaces; they never contain spaces themselves.
pub fn clean_password(email: &str, pw: &str) -> String {
    if ["gmail.com", "googlemail.com"].contains(&domain_of(email).as_str()) { pw.chars().filter(|c| !c.is_whitespace()).collect() } else { pw.to_string() }
}

pub fn app_password_url(email: &str) -> Option<&'static str> {
    match domain_of(email).as_str() {
        "gmail.com" | "googlemail.com" => Some("https://myaccount.google.com/apppasswords"),
        "yahoo.com" | "yahoo.co.uk" | "yahoo.fr" | "yahoo.de" | "ymail.com" | "rocketmail.com" => Some("https://login.yahoo.com/account/security/app-passwords"),
        "icloud.com" | "me.com" | "mac.com" => Some("https://account.apple.com/account/manage"),
        _ => None,
    }
}

fn known(domain: &str) -> Option<(&'static str, u16, Security, &'static str, u16, Security, bool)> {
    use Security::{Ssl as S, StartTls as T};
    Some(match domain {
        "gmail.com" | "googlemail.com" => ("imap.gmail.com", 993, S, "smtp.gmail.com", 465, S, false),
        "yahoo.com" | "yahoo.co.uk" | "yahoo.fr" | "yahoo.de" | "ymail.com" | "rocketmail.com" => ("imap.mail.yahoo.com", 993, S, "smtp.mail.yahoo.com", 465, S, true),
        "icloud.com" | "me.com" | "mac.com" => ("imap.mail.me.com", 993, S, "smtp.mail.me.com", 587, T, true),
        "fastmail.com" | "fastmail.fm" => ("imap.fastmail.com", 993, S, "smtp.fastmail.com", 465, S, true),
        "posteo.de" | "posteo.net" => ("posteo.de", 993, S, "posteo.de", 465, S, true),
        "mailbox.org" => ("imap.mailbox.org", 993, S, "smtp.mailbox.org", 465, S, true),
        "gmx.net" | "gmx.de" | "gmx.at" | "gmx.ch" => ("imap.gmx.net", 993, S, "mail.gmx.net", 465, S, true),
        "gmx.com" | "gmx.co.uk" | "gmx.fr" | "gmx.us" => ("imap.gmx.com", 993, S, "mail.gmx.com", 465, S, true),
        "web.de" => ("imap.web.de", 993, S, "smtp.web.de", 587, T, true),
        "zoho.com" => ("imap.zoho.com", 993, S, "smtp.zoho.com", 465, S, true),
        "disroot.org" => ("disroot.org", 993, S, "disroot.org", 465, S, true),
        "riseup.net" => ("mail.riseup.net", 993, S, "mail.riseup.net", 465, S, true),
        "telenet.be" => ("imap.telenet.be", 993, S, "smtp.telenet.be", 587, T, true),
        "skynet.be" | "proximus.be" => ("imap.proximus.be", 993, S, "relay.proximus.be", 587, T, true),
        _ => return None,
    })
}

pub fn preset_for(email: &str) -> Preset {
    let user = email.trim().to_string();
    let domain = domain_of(&user);
    if PROTON.contains(&domain.as_str()) {
        // hydroxide and Proton Mail Bridge: IMAP on 1143 and SMTP on 1025, on your server's address.
        return Preset {
            imap: ServerConfig { host: String::new(), port: 1143, security: Security::None, username: user.clone() },
            smtp: ServerConfig { host: String::new(), port: 1025, security: Security::None, username: user },
            save_sent: false,
            needs_host: true,
            proton: true,
            known: true,
        };
    }
    if let Some((ih, ip, is, sh, sp, ss, save)) = known(&domain) {
        return Preset {
            imap: ServerConfig { host: ih.into(), port: ip, security: is, username: user.clone() },
            smtp: ServerConfig { host: sh.into(), port: sp, security: ss, username: user },
            save_sent: save,
            needs_host: false,
            proton: false,
            known: true,
        };
    }
    // A guess most providers follow; the next screen lets you change it.
    Preset {
        imap: ServerConfig { host: if domain.is_empty() { String::new() } else { format!("imap.{domain}") }, port: 993, security: Security::Ssl, username: user.clone() },
        smtp: ServerConfig { host: if domain.is_empty() { String::new() } else { format!("smtp.{domain}") }, port: 465, security: Security::Ssl, username: user },
        save_sent: true,
        needs_host: false,
        proton: false,
        known: false,
    }
}

/// The usual port for [security], when you switch it on the server screen.
pub fn imap_port(security: Security, current: u16) -> u16 {
    if ![0, 143, 993, 1143].contains(&current) {
        current
    } else if security == Security::Ssl {
        993
    } else if current == 1143 {
        1143
    } else {
        143
    }
}

pub fn smtp_port(security: Security, current: u16) -> u16 {
    if ![0, 25, 465, 587, 1025].contains(&current) {
        current
    } else if security == Security::Ssl {
        465
    } else if current == 1025 {
        1025
    } else {
        587
    }
}

// ------------------------------------------------------------------ the list

pub fn path() -> std::path::PathBuf {
    super::config_dir().join("accounts.json")
}

static LIST: Mutex<Option<Vec<Account>>> = Mutex::new(None);

/// The list is there, but can't be read in this run: that there are no accounts isn't known then.
static UNREADABLE: AtomicBool = AtomicBool::new(false);

pub fn unreadable() -> bool {
    with(|_| ());
    UNREADABLE.load(Ordering::SeqCst)
}

fn with<T>(f: impl FnOnce(&mut Vec<Account>) -> T) -> T {
    let mut g = LIST.lock().unwrap();
    if g.is_none() {
        let (list, state) = read_in(&path());
        UNREADABLE.store(state == State::Untouchable, Ordering::SeqCst);
        if state == State::Damaged {
            // (The file as it was is kept.) What a row got anew, like its id, stays the same from now on.
            persist(&list);
        }
        *g = Some(list);
    }
    f(g.as_mut().unwrap())
}

fn read_in(path: &std::path::Path) -> (Vec<Account>, State) {
    let (mut list, state) = intact::load_checked::<Vec<Account>>(path);
    if state.suspect() {
        // What is left of a damaged row without its address or its servers is no account.
        list.retain(|a| !a.email.is_empty() && [&a.imap, &a.smtp].iter().all(|s| !s.host.is_empty() && s.port != 0));
    }
    (list, state)
}

fn persist(list: &[Account]) -> bool {
    serde_json::to_vec_pretty(list).is_ok_and(|j| intact::write(&path(), &j).is_ok())
}

/// On the disk first; false when that isn't possible: nothing changed then.
fn change(f: impl FnOnce(&mut Vec<Account>)) -> bool {
    let ok = with(|l| {
        let mut new = l.clone();
        f(&mut new);
        if new == *l {
            return true;
        }
        let ok = persist(&new);
        if ok {
            *l = new;
        }
        ok
    });
    crate::bg::accounts_changed();
    ok
}

pub fn all() -> Vec<Account> {
    with(|l| l.clone())
}

pub fn get(id: &str) -> Option<Account> {
    with(|l| l.iter().find(|a| a.id == id).cloned())
}

/// Adds [a], or replaces the account with the same id. False when it couldn't be saved.
#[must_use]
pub fn put(a: Account) -> bool {
    change(|l| match l.iter_mut().find(|x| x.id == a.id) {
        Some(x) => *x = a,
        None => l.push(a),
    })
}

/// [remember], for something you chose: said when it couldn't be saved.
pub fn update(id: &str, f: impl FnOnce(&mut Account)) {
    if !remember(id, f) {
        crate::events::emit(crate::events::Event::NotSaved);
    }
}

pub fn remember(id: &str, f: impl FnOnce(&mut Account)) -> bool {
    change(|l| {
        if let Some(x) = l.iter_mut().find(|x| x.id == id) {
            f(x);
        }
    })
}

/// A damaged list was kept as it was: the sign-in of an account that is removed may be in it.
pub fn has_kept() -> bool {
    !intact::complete(&path())
}

/// Deletes what was kept of a damaged list. False when some of it is left.
fn drop_kept(path: &std::path::Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return true };
    let start = format!("{}.unreadable-", name.to_string_lossy());
    let Ok(rd) = std::fs::read_dir(dir) else { return !dir.exists() };
    rd.map(|e| e.is_ok_and(|e| !e.file_name().to_string_lossy().starts_with(&start) || super::reset::gone(&e.path()))).fold(true, |a, b| a && b)
}

/// Also what was kept of a damaged list goes, before that. False when it is still there: it couldn't be saved.
#[must_use]
pub fn remove(id: &str) -> bool {
    if !drop_kept(&path()) {
        return false;
    }
    let ok = change(|l| l.retain(|a| a.id != id));
    if ok {
        forget_cached(id);
    }
    ok
}

// ------------------------------------------------------------------ passwords

static PW_CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn cache_get(id: &str) -> Option<String> {
    PW_CACHE.lock().unwrap().as_ref().and_then(|m| m.get(id).cloned())
}
fn cache_put(id: &str, pw: &str) {
    PW_CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(id.to_string(), pw.to_string());
}
fn forget_cached(id: &str) {
    if let Some(m) = PW_CACHE.lock().unwrap().as_mut() {
        m.remove(id);
    }
}

/// Tests against a real server never touch a keyring.
#[cfg(test)]
pub fn test_password(id: &str, pw: &str) {
    cache_put(id, pw);
}

/// Every decrypted password leaves memory (MailCtrl locked).
pub fn forget_secrets() {
    *PW_CACHE.lock().unwrap() = None;
}

/// Whether passwords are sealed with the app PIN as well: only while the app lock is on and notifications
/// are off (background checks need the password while MailCtrl is locked).
pub fn seal_policy() -> bool {
    let p = super::prefs::load();
    super::lock::enabled() && (!p.notify_enabled || super::prefs::unreadable())
}

/// What's stored for the account: the password, or the password sealed with the vault ("vault1:...").
/// Ok(None): there is none. Err: the keyring didn't answer.
pub async fn stored_secret(id: &str) -> Result<Option<String>, ()> {
    Ok(secret::kr_get("password", id).await?.and_then(|v| String::from_utf8(v).ok()))
}

/// The password, or an error when it's sealed and MailCtrl is locked, or when it has to be typed again.
pub async fn password(a: &Account) -> Result<String, crate::mail::MailError> {
    if a.needs_password {
        return Err(crate::mail::MailError::PasswordNeeded);
    }
    if let Some(p) = cache_get(&a.id) {
        return Ok(p);
    }
    let Some(stored) = stored_secret(&a.id).await.map_err(|_| crate::mail::MailError::Keyring)? else { return Err(crate::mail::MailError::PasswordNeeded) };
    let plain = if super::lock::is_sealed(&stored) {
        let (at, was_open) = (super::lock::locks(), super::lock::is_open());
        match super::lock::open(&stored) {
            Some(p) => p,
            // Open all the time, and its key doesn't open this one: only typing it again helps.
            None if was_open && super::lock::is_open() && super::lock::locks() == at => return Err(crate::mail::MailError::PasswordNeeded),
            None => return Err(crate::mail::MailError::Locked),
        }
    } else {
        stored
    };
    cache_put(&a.id, &plain);
    Ok(plain)
}

/// Saves [pw] for the account, sealed when the policy says so.
pub async fn save_password(id: &str, pw: &str) -> bool {
    let _one = super::lock::SEALING.lock().await;
    let seal = seal_policy();
    let sealed = if seal { super::lock::seal(pw) } else { None };
    if seal && sealed.is_none() {
        // (Locked while it waited for its turn.)
        super::lock::seal_later();
    }
    let value = sealed.unwrap_or_else(|| pw.to_string());
    let ok = secret::kr_put("password", id, "MailCtrl account password", value.into_bytes()).await;
    if ok {
        cache_put(id, pw);
    }
    ok
}

pub async fn delete_password(id: &str) {
    let _one = super::lock::SEALING.lock().await;
    secret::kr_delete("password", id).await;
    forget_cached(id);
}

/// A password can't be read right now (sealed, and MailCtrl is locked).
pub async fn any_sealed() -> bool {
    if super::lock::is_open() {
        return false;
    }
    for a in all() {
        if let Ok(Some(s)) = stored_secret(&a.id).await {
            if super::lock::is_sealed(&s) {
                return true;
            }
        }
    }
    false
}

/// Seals or unseals every password to match the policy (needs the vault open). False when the keyring
/// didn't answer for one of them: that one is as it was. With lock::SEALING held.
pub async fn apply_sealing(seal: bool) -> bool {
    if unreadable() {
        // Which passwords there are isn't known: one may be sealed.
        return false;
    }
    let mut ok = true;
    for a in all() {
        let s = match stored_secret(&a.id).await {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(()) => {
                ok = false;
                continue;
            }
        };
        let sealed = super::lock::is_sealed(&s);
        let new = if seal && !sealed {
            super::lock::seal(&s)
        } else if !seal && sealed {
            // (With the key there it was sealed with another PIN: no use with or without the lock.)
            ok &= super::lock::is_open();
            super::lock::open(&s)
        } else {
            None
        };
        if let Some(v) = new {
            ok &= secret::kr_put("password", &a.id, "MailCtrl account password", v.into_bytes()).await;
        }
    }
    ok
}

#[cfg(test)]
mod private_host_tests {
    use super::*;

    #[test]
    fn only_private_servers_go_unencrypted() {
        for h in ["127.0.0.1", "10.1.2.3", concat!("192.", "168.0.9"), "172.16.4.1", "100.100.1.1", "::1", "[fd00::1]", "bridge", "mail.lan", "nas.local", "box.tailnet.ts.net"] {
            assert!(is_private_host(h), "{h}");
        }
        for h in ["8.8.8.8", "172.32.0.1", "mail.example.org", "100.128.0.1", "2001:db8::1", ""] {
            assert!(!is_private_host(h), "{h}");
        }
        let server = |host: &str, security| ServerConfig { host: host.into(), port: 143, security, username: "u".into() };
        let mut a = Account { imap: server("mail.example.org", Security::None), smtp: server("mail.example.org", Security::Ssl), ..Default::default() };
        assert_eq!(refused_unencrypted(&a, None).as_deref(), Some("mail.example.org"));
        // Already saved that way: keeps working.
        assert_eq!(refused_unencrypted(&a, Some(&a.clone())), None);
        a.imap = server("10.0.0.5", Security::None);
        assert_eq!(refused_unencrypted(&a, None), None);
    }
}

#[cfg(test)]
mod damaged_tests {
    use super::*;

    #[test]
    fn a_damaged_row_costs_only_itself() {
        let d = std::env::temp_dir().join(format!("mailctrl-accounts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("accounts.json");
        let server = |h: &str| ServerConfig { host: h.into(), port: 993, security: Security::Ssl, username: "alice".into() };
        let one = |id: &str| Account { id: id.into(), email: format!("{id}@example.org"), imap: server("imap.example.org"), smtp: server("smtp.example.org"), ..Default::default() };
        let mut v = serde_json::to_value([one("a"), one("b"), one("c"), one("d")]).unwrap();
        v[1]["imap"]["host"] = 7.into();
        v[2]["color"] = "blue".into();
        v[3]["smtp"] = serde_json::Value::Null;
        std::fs::write(&p, v.to_string()).unwrap();
        let (l, s) = read_in(&p);
        assert_eq!(s, State::Damaged);
        assert_eq!(l, [one("a"), one("c")], "without its server a row is no account");
        assert!(!intact::complete(&p), "the file as it was is kept");
        // An account that is removed doesn't stay in it. Other files are left alone.
        let other = d.join("settings.json.unreadable-1");
        std::fs::write(&other, "x").unwrap();
        assert!(drop_kept(&p) && intact::complete(&p) && other.exists() && p.exists());
        // A folder that can't be deleted stands for one that can't be removed.
        std::fs::create_dir(d.join("accounts.json.unreadable-2")).unwrap();
        assert!(!drop_kept(&p));
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(read_in(&p), (vec![], State::Missing));
    }
}
