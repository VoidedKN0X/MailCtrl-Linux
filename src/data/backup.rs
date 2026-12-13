// SPDX-License-Identifier: GPL-3.0-only
//! A settings file ("Back up and restore", SettingsBackup.kt), in the same format as the Android app, so a
//! file saved there restores here and the other way round. It holds MailCtrl's settings and your accounts'
//! addresses, names, signatures and server addresses. Never in it: passwords, trusted certificates, OpenPGP
//! keys, S/MIME certificates, the app lock, the ntfy push address, drafts, mail, or the encrypted lists.

use serde::{Deserialize, Serialize};

use super::accounts::{Account, Identity};
use super::prefs::{Prefs, RemoteContent, SwipeAction};
use crate::mail::{Security, ServerConfig, has_control_chars};

const APP: &str = "MailCtrl";
const FORMAT: i32 = 1;
const MAX_TEXT: usize = 4000;

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct BackupFile {
    pub app: String,
    pub format: i32,
    pub version: String,
    pub created_at: String,
    pub settings: BackupSettings,
    pub accounts: Vec<BackupAccount>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct BackupSettings {
    notify_enabled: Option<bool>,
    notify_interval: Option<u32>,
    remote_content: Option<String>,
    mark_read_on_open: Option<bool>,
    keep_messages: Option<bool>,
    unified_inbox: Option<bool>,
    swipe_right: Option<String>,
    swipe_left: Option<String>,
    confirm_delete: Option<bool>,
    default_account: Option<String>,
    wkd_lookup: Option<bool>,
    dark_messages: Option<bool>,
    suggest_recipients: Option<bool>,
    conversations: Option<bool>,
    undo_send: Option<u32>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct BackupServer {
    host: String,
    port: u32,
    security: String,
    username: String,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct BackupIdentity {
    email: String,
    name: String,
    signature: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default, rename_all = "camelCase")]
pub struct BackupAccount {
    email: String,
    sender_name: String,
    label: String,
    imap: BackupServer,
    smtp: BackupServer,
    save_sent: bool,
    signature: String,
    notify: bool,
    color: i32,
    unified: bool,
    identities: Vec<BackupIdentity>,
}

impl Default for BackupAccount {
    fn default() -> Self {
        Self { email: String::new(), sender_name: String::new(), label: String::new(), imap: Default::default(), smtp: Default::default(), save_sent: true, signature: String::new(), notify: true, color: -1, unified: true, identities: vec![] }
    }
}

fn sec_name(s: Security) -> &'static str {
    match s {
        Security::Ssl => "SSL",
        Security::StartTls => "STARTTLS",
        Security::None => "NONE",
    }
}

fn swipe_name(s: SwipeAction) -> &'static str {
    match s {
        SwipeAction::None => "NONE",
        SwipeAction::Archive => "ARCHIVE",
        SwipeAction::Delete => "DELETE",
        SwipeAction::Read => "READ",
        SwipeAction::Flag => "FLAG",
    }
}

fn swipe_of(s: Option<&str>, current: SwipeAction) -> SwipeAction {
    match s {
        Some("NONE") => SwipeAction::None,
        Some("ARCHIVE") => SwipeAction::Archive,
        Some("DELETE") => SwipeAction::Delete,
        Some("READ") => SwipeAction::Read,
        Some("FLAG") => SwipeAction::Flag,
        _ => current,
    }
}

pub fn export(p: &Prefs, accounts: &[Account], created_at: &str) -> String {
    let f = BackupFile {
        app: APP.into(),
        format: FORMAT,
        version: env!("CARGO_PKG_VERSION").into(),
        created_at: created_at.into(),
        settings: BackupSettings {
            notify_enabled: Some(p.notify_enabled),
            notify_interval: Some(p.notify_interval),
            remote_content: Some(if p.remote_content == RemoteContent::Always { "ALWAYS".into() } else { "ASK".into() }),
            mark_read_on_open: Some(p.mark_read_on_open),
            keep_messages: Some(p.keep_messages),
            unified_inbox: Some(p.unified_inbox),
            swipe_right: Some(swipe_name(p.swipe_right).into()),
            swipe_left: Some(swipe_name(p.swipe_left).into()),
            confirm_delete: Some(p.confirm_delete),
            default_account: accounts.iter().find(|a| a.id == p.default_account).map(|a| a.email.clone()),
            wkd_lookup: Some(p.wkd_lookup),
            dark_messages: Some(p.dark_messages),
            suggest_recipients: Some(p.suggest_recipients),
            conversations: Some(p.conversations),
            undo_send: Some(p.undo_send),
        },
        accounts: accounts
            .iter()
            .map(|a| BackupAccount {
                email: a.email.clone(),
                sender_name: a.sender_name.clone(),
                label: a.label.clone(),
                imap: BackupServer { host: a.imap.host.clone(), port: a.imap.port as u32, security: sec_name(a.imap.security).into(), username: a.imap.username.clone() },
                smtp: BackupServer { host: a.smtp.host.clone(), port: a.smtp.port as u32, security: sec_name(a.smtp.security).into(), username: a.smtp.username.clone() },
                save_sent: a.save_sent,
                signature: a.signature.clone(),
                notify: a.notify,
                color: a.color,
                unified: a.unified,
                identities: a.identities.iter().map(|i| BackupIdentity { email: i.email.clone(), name: i.name.clone(), signature: i.signature.clone() }).collect(),
            })
            .collect(),
    };
    serde_json::to_string_pretty(&f).unwrap_or_default()
}

/// Not a MailCtrl settings file, or ([newer]) one from a newer MailCtrl.
pub struct FormatError {
    pub newer: bool,
}

pub fn parse(text: &str) -> Result<BackupFile, FormatError> {
    let f: BackupFile = serde_json::from_str(text).map_err(|_| FormatError { newer: false })?;
    if f.app != APP || f.format < 1 {
        return Err(FormatError { newer: false });
    }
    if f.format > FORMAT {
        return Err(FormatError { newer: true });
    }
    Ok(f)
}

/// [current] with the file's settings put over it. Privacy and security, the ntfy registration and the open
/// connection stay as they are; pictures and key lookups can only get stricter.
pub fn settings(file: &BackupFile, current: &Prefs, accounts: &[Account]) -> Prefs {
    let b = &file.settings;
    let mut p = current.clone();
    if let Some(v) = b.notify_enabled {
        p.notify_enabled = v;
    }
    if let Some(v) = b.notify_interval.filter(|v| super::prefs::INTERVALS.contains(v)) {
        p.notify_interval = v;
    }
    if b.remote_content.as_deref() == Some("ASK") {
        p.remote_content = RemoteContent::Ask;
    }
    if let Some(v) = b.mark_read_on_open {
        p.mark_read_on_open = v;
    }
    if let Some(v) = b.keep_messages {
        p.keep_messages = v;
    }
    if let Some(v) = b.unified_inbox {
        p.unified_inbox = v;
    }
    p.swipe_right = swipe_of(b.swipe_right.as_deref(), p.swipe_right);
    p.swipe_left = swipe_of(b.swipe_left.as_deref(), p.swipe_left);
    if let Some(v) = b.confirm_delete {
        p.confirm_delete = v;
    }
    if let Some(id) = b.default_account.as_ref().and_then(|e| accounts.iter().find(|a| a.email.eq_ignore_ascii_case(e))).map(|a| a.id.clone()) {
        p.default_account = id;
    }
    p.wkd_lookup = current.wkd_lookup && b.wkd_lookup.unwrap_or(true);
    if let Some(v) = b.dark_messages {
        p.dark_messages = v;
    }
    if let Some(v) = b.suggest_recipients {
        p.suggest_recipients = v;
    }
    if let Some(v) = b.conversations {
        p.conversations = v;
    }
    if let Some(v) = b.undo_send {
        p.undo_send = v.min(60);
    }
    p
}

fn valid_email(e: &str) -> bool {
    let Some((local, domain)) = e.split_once('@') else { return false };
    !local.is_empty()
        && local.len() <= 64
        && local.chars().all(|c| c.is_ascii_alphanumeric() || "._%+-".contains(c))
        && !domain.is_empty()
        && domain.len() <= 253
        && domain.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
        && !domain.starts_with(['.', '-'])
        && !domain.ends_with(['.', '-'])
}

fn clean(t: &str, max: usize) -> String {
    t.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(max).collect()
}

fn server(b: &BackupServer, fallback: &str) -> Option<ServerConfig> {
    let host = b.host.trim();
    if host.is_empty() || host.len() > 253 || has_control_chars(host) || host.contains(char::is_whitespace) || !(1..=65535).contains(&b.port) {
        return None;
    }
    let security = match b.security.as_str() {
        "SSL" => Security::Ssl,
        "STARTTLS" => Security::StartTls,
        "NONE" => Security::None,
        _ => return None,
    };
    let user = clean(&b.username, 200);
    Some(ServerConfig { host: host.into(), port: b.port as u16, security, username: if user.is_empty() { fallback.into() } else { user } })
}

/// What restoring a file will do to the accounts.
pub struct AccountRestore {
    /// Not on this phone yet: added without a password, so each asks for it before it's used.
    pub added: Vec<Account>,
    /// Already here (same address): names, signature, identities and switches are replaced.
    pub updated: Vec<Account>,
    /// New accounts without encryption: they need their own yes first.
    pub unencrypted: Vec<Account>,
}

pub fn accounts(file: &BackupFile, existing: &[Account]) -> AccountRestore {
    let mut added = vec![];
    let mut updated = vec![];
    let mut seen = std::collections::HashSet::new();
    for b in file.accounts.iter().take(50) {
        let email = b.email.trim().to_string();
        if !valid_email(&email) || !seen.insert(email.to_lowercase()) {
            continue;
        }
        let mut ids: Vec<Identity> = vec![];
        for i in b.identities.iter() {
            let ie = i.email.trim().to_string();
            if valid_email(&ie) && !ie.eq_ignore_ascii_case(&email) && !ids.iter().any(|x| x.email.eq_ignore_ascii_case(&ie)) && ids.len() < 50 {
                ids.push(Identity { email: ie, name: clean(&i.name, 200), signature: i.signature.chars().take(MAX_TEXT).collect() });
            }
        }
        let color = if (-1..=31).contains(&b.color) { b.color } else { -1 };
        if let Some(here) = existing.iter().find(|a| a.email.eq_ignore_ascii_case(&email)) {
            let mut a = here.clone();
            a.sender_name = clean(&b.sender_name, 200);
            a.label = clean(&b.label, 200);
            a.signature = b.signature.chars().take(MAX_TEXT).collect();
            a.notify = b.notify;
            a.save_sent = b.save_sent;
            a.color = color;
            a.unified = b.unified;
            a.identities = ids;
            updated.push(a);
        } else {
            let (Some(imap), Some(smtp)) = (server(&b.imap, &email), server(&b.smtp, &email)) else { continue };
            added.push(Account {
                email: email.clone(),
                sender_name: clean(&b.sender_name, 200),
                label: clean(&b.label, 200),
                imap,
                smtp,
                trusted_certs: vec![],
                save_sent: b.save_sent,
                signature: b.signature.chars().take(MAX_TEXT).collect(),
                notify: b.notify,
                color,
                unified: b.unified,
                identities: ids,
                needs_password: true,
                ..Default::default()
            });
        }
    }
    let unencrypted = added.iter().filter(|a| a.unencrypted()).cloned().collect();
    AccountRestore { added, updated, unencrypted }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip() {
        let a = Account { email: "ann@example.org".into(), imap: ServerConfig { host: "imap.example.org".into(), port: 993, security: Security::Ssl, username: "ann".into() }, smtp: ServerConfig { host: "smtp.example.org".into(), port: 465, security: Security::Ssl, username: "ann".into() }, ..Default::default() };
        let mut p = Prefs::default();
        p.remote_content = RemoteContent::Ask;
        let text = export(&p, &[a.clone()], "now");
        let f = parse(&text).ok().unwrap();
        let r = accounts(&f, &[]);
        assert_eq!(r.added.len(), 1);
        assert!(r.added[0].needs_password);
        let mut cur = Prefs::default();
        cur.remote_content = RemoteContent::Always;
        assert_eq!(settings(&f, &cur, &[]).remote_content, RemoteContent::Ask);
        assert!(parse("{\"app\":\"MailCtrl\",\"format\":9}").is_err_and(|e| e.newer));
    }
}
