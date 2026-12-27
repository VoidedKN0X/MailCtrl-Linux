// SPDX-License-Identifier: GPL-3.0-only
//! Talks to your mail servers (MailClient.kt): IMAP for reading and organising, SMTP for sending.
//!
//! Each account keeps two IMAP connections open while it's in use, one per [Lane], so a refresh running in
//! the background never holds up opening a message. Connections are reused for minutes instead of signing
//! in again for every action, and dropped when the phone switches networks, where they would hang.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::imap::{Fetched, Imap, Part, quote, uid_set};
use super::smtp::Smtp;
use super::{Attachment, FolderInfo, FolderRole, MailError, MessageBody, MessageHeader, OutgoingMessage, Security, has_control_chars, mime};
use crate::data::accounts::{self, Account, Which};
use crate::data::cache::{FlagState, FolderSync, KnownRange};
use crate::i18n::t;

/// Which connection an action uses: background syncing never makes you wait to open a message.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lane {
    /// Refreshing lists, folders, new-mail checks and downloading ahead.
    Sync,
    /// What you do yourself: opening, flagging, moving.
    User,
}

/// A list of messages, newest first, and whether there are older ones.
pub struct MessagePage {
    pub headers: Vec<MessageHeader>,
    pub has_more: bool,
}

/// What checking the inbox for new mail found.
#[allow(dead_code)]
pub struct NewMail {
    pub fresh: Vec<MessageHeader>,
    pub last_uid: u32,
    pub uid_validity: u32,
    pub unread: u32,
}

/// What the speed test measured, in milliseconds.
pub struct SpeedReport {
    pub lookup_ms: u64,
    pub sign_in_ms: u64,
    pub round_trip_ms: u64,
    pub open_inbox_ms: u64,
    pub list_ms: u64,
    pub listed: usize,
    pub open_ms: Option<u64>,
    pub open_kb: Option<u64>,
    pub compressed: bool,
    pub encrypted: bool,
}

const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A connection used this recently is taken to still work, without asking the server.
const TRUST: Duration = Duration::from_secs(60);
/// How long an unused connection stays signed in.
const KEEP: Duration = Duration::from_secs(300);
/// More new messages than this since the last refresh: start the list over instead.
const MAX_NEW: usize = 300;
/// Messages up to this size are downloaded whole in one request when opened.
pub const WHOLE_MAX: i64 = 900 * 1024;
/// Signed or encrypted messages up to this size are downloaded whole, to check or decrypt them.
const PGP_WHOLE_MAX: u32 = 25 * 1024 * 1024;
/// Only messages up to this size are read ahead into memory (with copies on the phone turned off).
const PREFETCH_MAX: i64 = 300 * 1024;
/// Messages up to this size are downloaded ahead and kept on the phone (Thunderbird: 128 KB).
const AHEAD_MAX: i64 = 256 * 1024;
const BATCH_BYTES: i64 = 2 * 1024 * 1024;
const BATCH_COUNT: usize = 40;
const FORWARD_MAX: u64 = 25 * 1024 * 1024;
/// A connection waiting for new mail gives up when the server says nothing for this long.
pub const IDLE_READ: Duration = Duration::from_secs(14 * 60);

pub const LIST_ITEMS: &str = "UID FLAGS RFC822.SIZE INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE)]";

struct Link {
    imap: Imap,
    signature: String,
    last_used: Instant,
}

type Slot = Arc<tokio::sync::Mutex<Option<Link>>>;

static SLOTS: Mutex<Option<HashMap<(String, Lane), Slot>>> = Mutex::new(None);

fn slot(account: &str, lane: Lane) -> Slot {
    SLOTS.lock().unwrap().get_or_insert_with(HashMap::new).entry((account.to_string(), lane)).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))).clone()
}

/// Changes to any of these mean the open connection is for old settings.
fn signature(a: &Account) -> String {
    format!("{:?}|{:?}|{}", a.imap, a.trusted_certs, a.needs_password)
}

/// Closes every open connection (the app locked, the network changed, or an account changed).
pub fn close_all() {
    let slots: Vec<Slot> = SLOTS.lock().unwrap().as_ref().map(|m| m.values().cloned().collect()).unwrap_or_default();
    for s in slots {
        crate::rt::rt().spawn(async move {
            if let Some(mut l) = s.lock().await.take() {
                l.imap.logout().await;
            }
        });
    }
}

pub fn close(account: &str) {
    for lane in [Lane::Sync, Lane::User] {
        let s = slot(account, lane);
        crate::rt::rt().spawn(async move {
            if let Some(mut l) = s.lock().await.take() {
                l.imap.logout().await;
            }
        });
    }
}

pub async fn connect(a: &Account, timeout: Duration) -> Result<Imap, MailError> {
    connect_since(a, timeout, a.sign_in(Which::Incoming).came()).await
}

/// [came]: how many sign-ins had ended when this one began to wait.
async fn connect_since(a: &Account, timeout: Duration, came: u32) -> Result<Imap, MailError> {
    let sign_in = a.sign_in(Which::Incoming);
    let _ahead = sign_in.turn(came).await?;
    let pw = accounts::password(a).await?;
    sign_in.told(Imap::connect(&a.imap, &a.trusted_certs, &pw, timeout).await)
}

fn get_account(id: &str) -> Result<Account, MailError> {
    accounts::get(id).ok_or_else(MailError::no_account)
}

/// A connection lent out for one action (see [with_imap!]).
pub struct Lease {
    guard: tokio::sync::OwnedMutexGuard<Option<Link>>,
    pub account: Account,
    reused: bool,
}

impl Lease {
    pub fn imap(&mut self) -> &mut Imap {
        &mut self.guard.as_mut().expect("link").imap
    }

    /// After the action: Some(result), or None when it should run once more on a fresh connection (the
    /// server dropped a connection kept from before).
    pub fn finish<T>(mut self, r: Result<T, MailError>, attempt: u32) -> Option<Result<T, MailError>> {
        match r {
            Ok(v) => {
                if let Some(l) = self.guard.as_mut() {
                    l.last_used = Instant::now();
                }
                Some(Ok(v))
            }
            Err(e) if e.is_net() => {
                *self.guard = None;
                if self.reused && attempt == 0 { None } else { Some(Err(e)) }
            }
            Err(e) => {
                if let Some(l) = self.guard.as_mut() {
                    l.last_used = Instant::now();
                }
                Some(Err(e))
            }
        }
    }
}

/// The account's IMAP connection for [lane], signing in (again) when needed.
pub async fn lease(account_id: &str, lane: Lane, fresh: bool) -> Result<Lease, MailError> {
    let a = get_account(account_id)?;
    let mut came = a.sign_in(Which::Incoming).came();
    let s = slot(account_id, lane);
    let mut g = s.lock_owned().await;
    let sig = signature(&a);
    if fresh || g.as_ref().is_some_and(|l| l.signature != sig || l.last_used.elapsed() > KEEP) {
        if let Some(mut old) = g.take() {
            tokio::spawn(async move { old.imap.logout().await });
        }
    }
    let mut reused = false;
    if let Some(l) = g.as_mut() {
        if l.last_used.elapsed() < TRUST || l.imap.noop().await.is_ok() {
            reused = true;
        } else {
            *g = None;
            // (Lost: a new try, not one that was waiting.)
            came = a.sign_in(Which::Incoming).came();
        }
    }
    if g.is_none() {
        *g = Some(Link { imap: connect_since(&a, READ_TIMEOUT, came).await?, signature: sig, last_used: Instant::now() });
    }
    Ok(Lease { guard: g, account: a, reused })
}

/// Runs the block with the account's IMAP connection for a lane; when the server dropped an idle
/// connection, it signs in once more and runs it again.
#[macro_export]
macro_rules! with_imap {
    ($id:expr, $lane:expr, |$a:pat_param, $imap:ident| $body:block) => {{
        let mut attempt = 0u32;
        loop {
            let mut lease = $crate::mail::client::lease($id, $lane, attempt > 0).await?;
            let r = {
                let $a = lease.account.clone();
                let $imap = lease.imap();
                async { $body }.await
            };
            match lease.finish(r, attempt) {
                Some(r) => break r,
                None => attempt += 1,
            }
        }
    }};
}

/// Signs in ahead of time, so the first thing you tap doesn't wait for it.
pub async fn warm_up(ids: Vec<String>) {
    for id in ids {
        tokio::spawn(async move {
            let _ = lease(&id, Lane::User, false).await;
        });
    }
}

// ------------------------------------------------------------------ folders

fn role_of(name: &str, attrs: &[String], delim: Option<&str>) -> FolderRole {
    if name.eq_ignore_ascii_case("INBOX") {
        return FolderRole::Inbox;
    }
    for (a, r) in [
        ("\\sent", FolderRole::Sent),
        ("\\drafts", FolderRole::Drafts),
        ("\\trash", FolderRole::Trash),
        ("\\junk", FolderRole::Junk),
        ("\\archive", FolderRole::Archive),
        ("\\all", FolderRole::All),
        ("\\flagged", FolderRole::Flagged),
    ] {
        if attrs.iter().any(|x| x == a) {
            return r;
        }
    }
    let leaf = match delim {
        Some(d) if !d.is_empty() => name.rsplit(d).next().unwrap_or(name),
        _ => name,
    };
    super::folder_rules::role_of_name(&super::decode_mutf7(leaf))
}

/// [count]: with how many messages are in each. Also whether these are all of them (see [Imap::list]).
async fn list_folders(imap: &mut Imap, count: bool) -> Result<(Vec<FolderInfo>, bool), MailError> {
    imap.unselect().await;
    let (entries, whole) = imap.list().await?;
    let mut infos = vec![];
    for e in entries {
        let selectable = !e.attributes.iter().any(|a| a == "\\noselect" || a == "\\nonexistent");
        let role = role_of(&e.name, &e.attributes, e.delimiter.as_deref());
        let (mut total, mut unread) = (0, 0);
        // One request per folder for both counts. Gmail's All Mail is skipped: counting it is slow.
        if count && selectable && role != FolderRole::All {
            if let Ok((m, u)) = imap.status(&e.name).await {
                total = m;
                unread = u;
            }
        }
        let delim = e.delimiter.clone().unwrap_or_default();
        let leaf = if delim.is_empty() { e.name.clone() } else { e.name.rsplit(delim.as_str()).next().unwrap_or(&e.name).to_string() };
        infos.push(FolderInfo {
            name: if role == FolderRole::Inbox { "Inbox".into() } else { super::decode_mutf7(&leaf) },
            depth: if delim.is_empty() { 0 } else { e.name.matches(delim.as_str()).count() as u32 },
            full_name: e.name,
            role,
            unread,
            total,
            selectable,
        });
    }
    let order = [FolderRole::Inbox, FolderRole::Drafts, FolderRole::Sent, FolderRole::Archive, FolderRole::All, FolderRole::Flagged, FolderRole::Junk, FolderRole::Trash];
    let mut special: Vec<FolderInfo> = infos.iter().filter(|f| f.role != FolderRole::Other).cloned().collect();
    special.sort_by_key(|f| order.iter().position(|r| *r == f.role).unwrap_or(99));
    let mut others: Vec<FolderInfo> = infos.into_iter().filter(|f| f.role == FolderRole::Other).collect();
    others.sort_by_key(|f| f.full_name.to_lowercase());
    special.extend(others);
    Ok((special, whole))
}

fn with_roles(mut a: Account, folders: &[FolderInfo]) -> Account {
    let role = |r: FolderRole| folders.iter().find(|f| f.role == r && f.selectable).map(|f| f.full_name.clone());
    a.sent_folder = role(FolderRole::Sent);
    a.drafts_folder = role(FolderRole::Drafts);
    a.trash_folder = role(FolderRole::Trash);
    // Gmail-style servers have no Archive folder: moving to All Mail is how they archive.
    a.archive_folder = role(FolderRole::Archive).or_else(|| role(FolderRole::All));
    a.junk_folder = role(FolderRole::Junk);
    a
}

/// [a] with its Trash, Sent and so on from [list]. One that was known and isn't in the list any more is asked for by name
/// first: a list that was cut short doesn't make it forgotten, or another folder take its place.
async fn roles_now(imap: &mut Imap, a: Account, list: &[FolderInfo]) -> Result<Account, MailError> {
    let mut now = with_roles(a.clone(), list);
    for (was, now) in [
        (a.trash_folder, &mut now.trash_folder),
        (a.sent_folder, &mut now.sent_folder),
        (a.drafts_folder, &mut now.drafts_folder),
        (a.archive_folder, &mut now.archive_folder),
        (a.junk_folder, &mut now.junk_folder),
    ] {
        let Some(was) = was.filter(|w| now.as_ref() != Some(w)) else { continue };
        // Listed, and another one has its place now: that's what the server says.
        if (now.is_none() || !list.iter().any(|f| f.full_name == was)) && imap.has_folder(&was).await? {
            *now = Some(was);
        }
    }
    Ok(now)
}

/// Every folder of the account, special folders first. Also remembers which folder is Sent, Trash and so on.
pub async fn folders(account_id: &str) -> Result<Vec<FolderInfo>, MailError> {
    let (list, now) = crate::with_imap!(account_id, Lane::Sync, |a, imap| {
        let (list, _) = list_folders(imap, true).await?;
        if list.is_empty() {
            return Err(MailError::cut());
        }
        let now = roles_now(imap, a, &list).await?;
        Ok((list, now))
    })?;
    remember_roles(account_id, &now);
    Ok(list)
}

fn remember_roles(account_id: &str, now: &Account) {
    let set = |x: &mut Account| {
        x.sent_folder = now.sent_folder.clone();
        x.drafts_folder = now.drafts_folder.clone();
        x.trash_folder = now.trash_folder.clone();
        x.archive_folder = now.archive_folder.clone();
        x.junk_folder = now.junk_folder.clone();
    };
    if let Some(a) = accounts::get(account_id) {
        let mut updated = a.clone();
        set(&mut updated);
        if updated != a {
            // (Only remembered: found again the next time when it can't be saved.)
            accounts::remember(account_id, set);
        }
    }
}

/// The account's Trash ([which]: `|a| a.trash_folder`), Sent and so on. When it isn't known, the server is asked:
/// the account may be new, or its row was damaged. None only when the server has none: an error when its list isn't whole.
pub async fn special(account_id: &str, which: fn(Account) -> Option<String>) -> Result<Option<String>, MailError> {
    let a = get_account(account_id)?;
    if let Some(f) = which(a.clone()) {
        return Ok(Some(f));
    }
    let (now, whole) = crate::with_imap!(account_id, Lane::User, |a, imap| {
        let (list, whole) = list_folders(imap, false).await?;
        if list.is_empty() {
            return Err(MailError::cut());
        }
        Ok((roles_now(imap, a, &list).await?, whole))
    })?;
    remember_roles(account_id, &now);
    match which(now) {
        None if !whole => Err(MailError::cut()),
        f => Ok(f),
    }
}

/// Makes a folder [name] in [parent] (None: at the top).
pub async fn create_folder(account_id: &str, parent: Option<&str>, name: &str) -> Result<(), MailError> {
    let mut tried = false;
    crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        imap.unselect().await;
        let all = imap.list().await?.0;
        let delim = all.iter().find_map(|e| e.delimiter.clone()).unwrap_or_else(|| "/".into());
        // Some servers keep all your folders under Inbox ("INBOX.Sent").
        let inbox = format!("INBOX{delim}");
        let others: Vec<_> = all.iter().filter(|e| !e.name.eq_ignore_ascii_case("INBOX")).collect();
        let top = if !others.is_empty() && others.iter().all(|e| e.name.starts_with(&inbox)) { inbox } else { String::new() };
        let full = parent.map(|p| format!("{p}{delim}")).unwrap_or(top) + &super::encode_mutf7(name.trim());
        if all.iter().any(|e| e.name == full) {
            // Made already, and the connection broke before the answer.
            return if tried { Ok(()) } else { Err(MailError::other(t("There is a folder with that name already"))) };
        }
        tried = true;
        imap.command(&format!("CREATE {}", quote(&full))).await?;
        // Other mail programs may show only folders that are subscribed to.
        if let Err(e) = imap.command(&format!("SUBSCRIBE {}", quote(&full))).await {
            if e.is_net() {
                return Err(e);
            }
        }
        Ok(())
    })
}

/// [folder] as the server has it now, when it's one of your own: the rules are checked again on the server's list.
async fn own(imap: &mut Imap, folder: &str, allowed: fn(&FolderInfo, &[FolderInfo]) -> bool) -> Result<Option<FolderInfo>, MailError> {
    let all = list_folders(imap, false).await?.0;
    match all.iter().find(|f| f.full_name == folder) {
        None => Ok(None),
        Some(f) if allowed(f, &all) => Ok(Some(f.clone())),
        Some(_) => Err(MailError::other(t("Standard folders and folders with other folders in them stay as they are."))),
    }
}

fn folder_gone() -> MailError {
    MailError::other(t("That folder isn't on the server any more. Refresh the list."))
}

pub fn folder_changed() -> MailError {
    MailError::other(t("The folder isn't as it was when you were asked: there is other mail in it now. Nothing was deleted; look at it again."))
}

pub async fn rename_folder(account_id: &str, folder: &str, name: &str) -> Result<(), MailError> {
    let mut tried = false;
    crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        let Some(f) = own(imap, folder, super::folder_rules::may_rename).await? else {
            return if tried { Ok(()) } else { Err(folder_gone()) };
        };
        let to = format!("{}{}", &folder[..folder.len() - super::encode_mutf7(&f.name).len()], super::encode_mutf7(name.trim()));
        if imap.list().await?.0.iter().any(|e| e.name == to) {
            return Err(MailError::other(t("There is a folder with that name already")));
        }
        tried = true;
        imap.command(&format!("RENAME {} {}", quote(folder), quote(&to))).await?;
        for c in [format!("SUBSCRIBE {}", quote(&to)), format!("UNSUBSCRIBE {}", quote(folder))] {
            let _ = imap.command(&c).await;
        }
        Ok(())
    })
}

/// Deletes a folder of your own. Messages in it go to Trash first, and the folder only goes once it's empty, so no
/// message is ever deleted by this. [expected]: how many messages you were told are in it; when there are more by
/// now, nothing happens.
pub async fn delete_folder(account_id: &str, folder: &str, expected: u32) -> Result<(), MailError> {
    let mut tried = false;
    let trash = if expected > 0 { special(account_id, |a| a.trash_folder).await? } else { None };
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        if own(imap, folder, super::folder_rules::may_delete).await?.is_none() {
            return if tried { Ok(()) } else { Err(folder_gone()) };
        }
        let n = imap.select_now(folder, true).await?.exists;
        if n > expected {
            return Err(folder_changed());
        }
        if n > 0 {
            let Some(trash) = trash.clone() else {
                return Err(MailError::other(t("This account has no Trash folder to put its messages in. Move or delete them first.")));
            };
            let uids = imap.uid_search("ALL").await?;
            imap.uid_move(&uids, &trash).await?;
        }
        imap.unselect().await;
        if imap.status(folder).await?.0 != 0 {
            return Err(folder_changed());
        }
        tried = true;
        imap.command(&format!("DELETE {}", quote(folder))).await?;
        let _ = imap.command(&format!("UNSUBSCRIBE {}", quote(folder))).await;
        Ok(())
    })?;
    super::store::clear_folder(account_id, folder);
    Ok(())
}

/// How many messages the server has in [folder] right now.
pub async fn count_in(account_id: &str, folder: &str) -> Result<u32, MailError> {
    crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        imap.unselect().await;
        Ok(imap.status(folder).await?.0)
    })
}

/// Signs in to both servers with [password] and finds the special folders (adding or changing an account).
pub async fn test(a: &Account, password: &str) -> Result<Account, MailError> {
    let mut imap = Imap::connect(&a.imap, &a.trusted_certs, password, READ_TIMEOUT).await?;
    let found = list_folders(&mut imap, false).await;
    imap.logout().await;
    let found = found?.0;
    let smtp = Smtp::connect(&a.smtp, &a.trusted_certs, password).await?;
    smtp.quit().await;
    Ok(with_roles(a.clone(), &found))
}

// ------------------------------------------------------------------ messages

fn header_of(account: &str, folder: &str, f: &Fetched) -> Option<MessageHeader> {
    let uid = f.uid?;
    let hf = mime::header_fields(f.header.as_deref().unwrap_or(b""));
    let date = if hf.date > 0 { hf.date } else { f.internal_date.as_deref().map(mime::internal_date).unwrap_or(0) };
    Some(MessageHeader {
        account_id: account.to_string(),
        folder: folder.to_string(),
        uid,
        from: hf.from,
        to: hf.to,
        subject: hf.subject,
        date,
        seen: f.has_flag("\\Seen"),
        flagged: f.has_flag("\\Flagged"),
        answered: f.has_flag("\\Answered"),
        has_attachments: f.structure.as_ref().is_some_and(mime::structure_has_attachments),
        size: f.size.map(|s| s as i64).unwrap_or(-1),
        message_id: hf.message_id,
        refs: hf.refs,
    })
}

fn flag_state(f: &Fetched) -> FlagState {
    FlagState { seen: f.has_flag("\\Seen"), flagged: f.has_flag("\\Flagged"), answered: f.has_flag("\\Answered"), size: f.size.map(|s| s as i64).unwrap_or(-1) }
}

/// The newest [count] messages of the open folder, newest first.
async fn newest(account: &str, folder: &str, imap: &mut Imap, count: u32) -> Result<MessagePage, MailError> {
    let total = imap.select(folder, false).await?.exists;
    if total == 0 {
        return Ok(MessagePage { headers: vec![], has_more: false });
    }
    let start = total.saturating_sub(count) + 1;
    let fetched = imap.fetch(&format!("{start}:{total}"), LIST_ITEMS).await?;
    let mut hs: Vec<MessageHeader> = fetched.iter().filter_map(|f| header_of(account, folder, f)).collect();
    if hs.is_empty() {
        // There are messages, and it named none.
        return Err(MailError::cut());
    }
    hs.sort_by(|a, b| b.uid.cmp(&a.uid));
    Ok(MessagePage { headers: hs, has_more: start > 1 })
}

/// Brings a folder's list up to date: only what changed is downloaded. The first time, or when the server
/// renumbered the folder, it starts over with the newest [count]. [no_key]: what is known couldn't be read, so no copy
/// kept on the phone is removed because of it.
pub async fn sync(account_id: &str, folder: &str, known: Option<KnownRange>, count: u32, no_key: bool) -> Result<FolderSync, MailError> {
    let r = crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        let validity = imap.select_now(folder, false).await?.uid_validity;
        numbering_given(account_id, folder, validity)?;
        let known = known.clone();
        let reset = async |imap: &mut Imap| -> Result<FolderSync, MailError> {
            let page = newest(account_id, folder, imap, count).await?;
            Ok(FolderSync { uid_validity: validity, reset: true, fresh: page.headers, flags: HashMap::new(), removed: vec![], has_more: page.has_more, exists: imap.selected.as_ref().map(|s| s.exists).unwrap_or(0) })
        };
        let Some(known) = known.filter(|k| !k.uids.is_empty() && k.uid_validity == validity) else { return reset(imap).await };
        let min = *known.uids.iter().min().unwrap();
        let have: std::collections::HashSet<u32> = known.uids.iter().copied().collect();
        let exists = imap.selected.as_ref().map(|s| s.exists).unwrap_or(0);
        // "n:*" always includes the newest message, even below n: filtered by UID as well.
        let answers: Vec<Fetched> = if exists == 0 { vec![] } else { imap.uid_fetch(&format!("{min}:*"), "UID FLAGS RFC822.SIZE").await? }
            .into_iter()
            .filter(|f| f.uid.is_some_and(|u| u >= min))
            .collect();
        let missing: Vec<u32> = answers.iter().filter_map(|f| f.uid).filter(|u| !have.contains(u)).collect();
        if missing.len() > MAX_NEW {
            return reset(imap).await;
        }
        let fresh = if missing.is_empty() {
            vec![]
        } else {
            imap.uid_fetch(&uid_set(&missing), LIST_ITEMS).await?.iter().filter_map(|f| header_of(account_id, folder, f)).collect()
        };
        let present: std::collections::HashSet<u32> = answers.iter().filter_map(|f| f.uid).collect();
        let mut removed: Vec<u32> = have.iter().copied().filter(|u| !present.contains(u)).collect();
        if exists > 0 && !removed.is_empty() {
            // Asked for by number: a line that was missing or couldn't be read isn't a message that is gone.
            let mut there = std::collections::HashSet::new();
            for s in super::imap::uid_sets(&removed) {
                there.extend(imap.uid_search(&format!("UID {s}")).await?);
            }
            removed.retain(|u| !there.contains(u));
        }
        // Older messages are only gone when the numbers don't add up: then the server says which it has.
        if !known.older.is_empty() && known.exists + fresh.len() as u32 != exists + removed.len() as u32 {
            let (lo, hi) = (*known.older.iter().min().unwrap(), *known.older.iter().max().unwrap());
            let there: std::collections::HashSet<u32> = imap.uid_search(&format!("UID {lo}:{hi}")).await?.into_iter().collect();
            removed.extend(known.older.iter().filter(|u| !there.contains(u)));
        }
        Ok(FolderSync {
            uid_validity: validity,
            reset: false,
            exists,
            fresh,
            flags: answers.iter().filter(|f| f.uid.is_some_and(|u| have.contains(&u))).map(|f| (f.uid.unwrap(), flag_state(f))).collect(),
            removed,
            has_more: false,
        })
    })?;
    kept_sync(account_id, folder, &r, no_key);
    Ok(r)
}

/// Older messages than [before_uid], newest first ("Load more").
pub async fn messages(account_id: &str, folder: &str, count: u32, before_uid: Option<u32>) -> Result<MessagePage, MailError> {
    crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        let Some(before) = before_uid else { return newest(account_id, folder, imap, count).await };
        imap.select(folder, false).await?;
        if before <= 1 {
            return Ok(MessagePage { headers: vec![], has_more: false });
        }
        let mut uids = imap.uid_search(&format!("UID 1:{}", before - 1)).await?;
        uids.retain(|u| *u < before);
        uids.sort_unstable();
        let has_more = uids.len() > count as usize;
        let take: Vec<u32> = uids.iter().rev().take(count as usize).copied().collect();
        if take.is_empty() {
            return Ok(MessagePage { headers: vec![], has_more: false });
        }
        let mut hs: Vec<MessageHeader> = imap.uid_fetch(&uid_set(&take), LIST_ITEMS).await?.iter().filter_map(|f| header_of(account_id, folder, f)).collect();
        hs.sort_by(|a, b| b.uid.cmp(&a.uid));
        Ok(MessagePage { headers: hs, has_more })
    })
}

/// Server-side search in one folder: subject, sender, recipients and text.
pub async fn search(account_id: &str, folder: &str, query: &str, limit: usize) -> Result<Vec<MessageHeader>, MailError> {
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        imap.select_now(folder, false).await?;
        let q = query.trim();
        let mut uids = imap.uid_search_text(&[("SUBJECT", q), ("FROM", q), ("TO", q), ("BODY", q)]).await?;
        uids.sort_unstable();
        let n = uids.len();
        let take: Vec<u32> = uids.into_iter().skip(n.saturating_sub(limit)).collect();
        if take.is_empty() {
            return Ok(vec![]);
        }
        let mut hs: Vec<MessageHeader> = imap.uid_fetch(&uid_set(&take), LIST_ITEMS).await?.iter().filter_map(|f| header_of(account_id, folder, f)).collect();
        hs.sort_by(|a, b| b.date.cmp(&a.date));
        Ok(hs)
    })
}

// ------------------------------------------------------------------ memory

struct Lru<V> {
    map: HashMap<String, (V, usize)>,
    order: VecDeque<String>,
    used: usize,
    max: usize,
}

impl<V: Clone> Lru<V> {
    fn new(max: usize) -> Self {
        Self { map: HashMap::new(), order: VecDeque::new(), used: 0, max }
    }
    fn get(&mut self, k: &str) -> Option<V> {
        let v = self.map.get(k)?.0.clone();
        self.order.retain(|x| x != k);
        self.order.push_back(k.to_string());
        Some(v)
    }
    fn put(&mut self, k: String, v: V, size: usize) {
        self.remove(&k);
        self.used += size;
        self.map.insert(k.clone(), (v, size));
        self.order.push_back(k);
        while self.used > self.max {
            let Some(old) = self.order.pop_front() else { break };
            if let Some((_, s)) = self.map.remove(&old) {
                self.used -= s;
            }
        }
    }
    fn remove(&mut self, k: &str) {
        if let Some((_, s)) = self.map.remove(k) {
            self.used -= s;
            self.order.retain(|x| x != k);
        }
    }
    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.used = 0;
    }
    fn keys(&self) -> Vec<String> {
        self.map.keys().cloned().collect()
    }
}

struct Memory {
    bodies: Lru<MessageBody>,
    raws: Lru<Arc<Vec<u8>>>,
    decrypted: Lru<Arc<Vec<u8>>>,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

fn mem<T>(f: impl FnOnce(&mut Memory) -> T) -> T {
    let mut g = MEMORY.lock().unwrap();
    let m = g.get_or_insert_with(|| Memory { bodies: Lru::new(8 << 20), raws: Lru::new(12 << 20), decrypted: Lru::new(16 << 20) });
    f(m)
}

fn body_key(a: &str, f: &str, uid: u32) -> String {
    format!("{a}|{f}|{uid}")
}

fn body_size(b: &MessageBody) -> usize {
    (b.html.iter().map(|s| s.len()).sum::<usize>() + b.text.as_ref().map(|s| s.len()).unwrap_or(0) + b.inline_images.values().map(|(_, v)| v.len()).sum::<usize>() + b.pgp.as_ref().map(|p| p.size()).unwrap_or(0)).max(1)
}

/// Forgets every message kept in memory (when MailCtrl locks).
pub fn forget_bodies() {
    mem(|m| {
        m.bodies.clear();
        m.raws.clear();
        m.decrypted.clear();
    });
}

fn keep(key: &str, body: &MessageBody, raw: Option<&Arc<Vec<u8>>>) {
    mem(|m| {
        m.bodies.put(key.to_string(), body.clone(), body_size(body));
        if let Some(r) = raw {
            m.raws.put(key.to_string(), r.clone(), r.len().max(1));
        }
    });
}

/// The decrypted inner message of an opened encrypted message, so its attachments can be opened.
pub fn keep_decrypted(a: &str, f: &str, uid: u32, inner: Vec<u8>) {
    let n = inner.len().max(1);
    mem(|m| m.decrypted.put(body_key(a, f, uid), Arc::new(inner), n));
}

fn forget_memory(a: &str, f: &str, uids: &[u32]) {
    mem(|m| {
        for u in uids {
            let k = body_key(a, f, *u);
            m.bodies.remove(&k);
            m.raws.remove(&k);
        }
    });
}

fn kept_flag(a: &str, f: &str, uids: &[u32], flag: &str, value: bool) {
    mem(|m| {
        for u in uids {
            let k = body_key(a, f, *u);
            if let Some(mut b) = m.bodies.get(&k) {
                if let Some(h) = b.header.as_mut() {
                    match flag {
                        "\\Seen" => h.seen = value,
                        "\\Flagged" => h.flagged = value,
                        "\\Answered" => h.answered = value,
                        _ => {}
                    }
                }
                let s = body_size(&b);
                m.bodies.put(k, b, s);
            }
        }
    });
}

fn kept_sync(account: &str, folder: &str, s: &FolderSync, no_key: bool) {
    if s.reset {
        let prefix = format!("{account}|{folder}|");
        mem(|m| {
            for k in m.bodies.keys().into_iter().filter(|k| k.starts_with(&prefix)) {
                m.bodies.remove(&k);
            }
            for k in m.raws.keys().into_iter().filter(|k| k.starts_with(&prefix)) {
                m.raws.remove(&k);
            }
        });
        if !no_key {
            super::store::clear_folder(account, folder);
        }
        return;
    }
    forget_memory(account, folder, &s.removed);
    super::store::remove(account, folder, &s.removed);
    for (uid, f) in &s.flags {
        kept_flag(account, folder, &[*uid], "\\Seen", f.seen);
        kept_flag(account, folder, &[*uid], "\\Flagged", f.flagged);
        kept_flag(account, folder, &[*uid], "\\Answered", f.answered);
    }
}

// ------------------------------------------------------------------ opening

fn find_section<'a>(p: &'a Part, path: &str) -> Option<&'a Part> {
    if path.is_empty() {
        return Some(p);
    }
    let mut cur = p;
    for seg in path.split('.') {
        let i: usize = seg.parse::<usize>().ok()?.checked_sub(1)?;
        cur = cur.children.get(i)?;
    }
    Some(cur)
}

/// The IMAP section of a part path ("" is the body of a single-part message: "1").
fn section_of(path: &str) -> String {
    if path.is_empty() { "1".into() } else { path.to_string() }
}

/// A big message, read part by part: its text and small inline pictures now, attachments only when opened.
async fn load_big(imap: &mut Imap, h: MessageHeader, structure: &Part, header_raw: &[u8]) -> Result<MessageBody, MailError> {
    struct Want {
        path: String,
        part: Part,
    }
    let mut leaves = vec![];
    fn walk(p: &Part, path: &str, out: &mut Vec<Want>) {
        if p.is_multipart() {
            for (i, c) in p.children.iter().enumerate() {
                walk(c, &if path.is_empty() { format!("{}", i + 1) } else { format!("{path}.{}", i + 1) }, out);
            }
        } else {
            out.push(Want { path: path.to_string(), part: p.clone() });
        }
    }
    walk(structure, "", &mut leaves);
    let mut body = mime::body_from_raw(h.clone(), header_raw);
    body.text = None;
    body.html.clear();
    body.attachments.clear();
    body.pgp = None;
    let mut inline_total = 0usize;
    // The texts, in one go (a message has a few at most).
    let plan = mime::structure_pieces(structure);
    let mut texts: HashMap<String, String> = HashMap::new();
    for w in &leaves {
        if !plan.iter().any(|p| p.text.as_ref() == Some(&w.path) || p.html.as_ref() == Some(&w.path)) || w.part.size as usize > mime::TEXT_MAX * 4 / 3 {
            continue;
        }
        let f = imap.uid_fetch(&h.uid.to_string(), &format!("UID BODY.PEEK[{}]", section_of(&w.path))).await?;
        let data = f.into_iter().find_map(|f| f.sections.into_iter().next().map(|s| s.1)).unwrap_or_default();
        let (_, text) = mime::decode_section(&data, &w.part.encoding, &w.part.ctype, w.part.param("charset"));
        if w.part.ctype == "text/plain" && body.text_charset.is_empty() {
            body.text_charset = w.part.param("charset").unwrap_or("utf-8").to_lowercase();
        }
        texts.insert(w.path.clone(), text.unwrap_or_default());
    }
    if !texts.is_empty() {
        (body.text, body.html) = mime::join_pieces(&plan, texts);
    }
    for w in leaves {
        let t = w.part.ctype.clone();
        if t == "application/pgp-signature" || t == "application/pgp-encrypted" || mime::is_signature_type(&t) {
            continue;
        }
        let name = w.part.disp_param("filename").or(w.part.param("name")).map(mime::decode_words);
        let cid = w.part.id.as_deref().map(|s| s.trim().trim_matches(|c| c == '<' || c == '>').to_string()).filter(|s| !s.is_empty());
        let attachment = mime::structure_has_attachments(&w.part);
        let section = section_of(&w.path);
        if !attachment && t.starts_with("text/") {
            continue;
        }
        let is_inline = cid.is_some() && t.starts_with("image/") && w.part.disposition.as_deref() != Some("attachment");
        body.attachments.push(Attachment {
            path: w.path.clone(),
            name: name.unwrap_or_else(|| mime::unnamed(&t).into()),
            mime_type: t.clone(),
            size: w.part.size as i64,
            content_id: cid.clone(),
            is_inline,
        });
        if is_inline && (w.part.size as usize) <= mime::INLINE_MAX * 4 / 3 && inline_total + w.part.size as usize <= mime::INLINE_TOTAL_MAX {
            let f = imap.uid_fetch(&h.uid.to_string(), &format!("UID BODY.PEEK[{section}]")).await?;
            let data = f.into_iter().next().and_then(|f| f.sections.into_iter().next().map(|s| s.1)).unwrap_or_default();
            let (bytes, _) = mime::decode_section(&data, &w.part.encoding, &t, None);
            inline_total += bytes.len();
            body.inline_images.insert(cid.unwrap(), (t, bytes));
        }
    }
    if body.text.as_ref().is_none_or(|t| t.is_empty()) && body.html.is_empty() && body.attachments.is_empty() && h.size <= mime::TEXT_MAX as i64 {
        // Parts that can't be told apart (no boundary, say): what the message holds, as it is.
        let f = imap.uid_fetch(&h.uid.to_string(), "UID BODY.PEEK[TEXT]").await?;
        body.text = f.into_iter().find_map(|f| f.sections.into_iter().next()).map(|s| String::from_utf8_lossy(&s.1).to_string());
    }
    body.has_remote_content = super::html_doc::any_remote(&body.html);
    Ok(body)
}

/// Opens one message: its text, attachments and inline pictures. Marks it read when [mark_read] (shown at
/// once; the server is told in the background). Quickest first: memory, the copy on the phone, the server.
pub async fn open(account_id: &str, folder: &str, uid: u32, mark_read: bool, known: Option<MessageHeader>) -> Result<MessageBody, MailError> {
    let key = body_key(account_id, folder, uid);
    if let Some(b) = mem(|m| m.bodies.get(&key)) {
        return Ok(shown(&key, b, mark_read));
    }
    let base = known.clone().unwrap_or(MessageHeader {
        account_id: account_id.into(),
        folder: folder.into(),
        uid,
        from: None,
        to: vec![],
        subject: String::new(),
        date: 0,
        seen: false,
        flagged: false,
        answered: false,
        has_attachments: false,
        size: -1,
        message_id: None,
        refs: vec![],
    });
    if let Some(raw) = super::store::get(account_id, folder, uid) {
        let raw = Arc::new(raw);
        let b = mime::body_from_raw(base.clone(), &raw);
        keep(&key, &b, Some(&raw));
        return Ok(shown(&key, b, mark_read));
    }
    let base2 = base.clone();
    let (body, raw) = crate::with_imap!(account_id, Lane::User, |_, imap| {
        imap.select_for(folder, false, &[uid]).await?;
        same_numbering(account_id, folder, imap)?;
        if (0..=WHOLE_MAX).contains(&base2.size) {
            let f = imap.uid_fetch(&uid.to_string(), "UID FLAGS BODY.PEEK[]").await?;
            let f = f.into_iter().find(|f| f.uid == Some(uid)).ok_or_else(MailError::gone)?;
            if let Some(whole) = f.whole.clone() {
                let mut h = base2.clone();
                let fs = flag_state(&f);
                h.seen = fs.seen;
                h.flagged = fs.flagged;
                h.answered = fs.answered;
                return Ok((mime::body_from_raw(h, &whole), Some(Arc::new(whole))));
            }
        }
        let f = imap.uid_fetch(&uid.to_string(), "UID FLAGS RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER]").await?;
        let f = f.into_iter().find(|f| f.uid == Some(uid)).ok_or_else(MailError::gone)?;
        let mut h = base2.clone();
        let fs = flag_state(&f);
        h.seen = fs.seen;
        h.flagged = fs.flagged;
        h.answered = fs.answered;
        h.size = fs.size;
        let structure = f.structure.clone().unwrap_or_default();
        let size = f.size.unwrap_or(0);
        // OpenPGP / S/MIME messages are needed whole (the signature covers the exact bytes).
        if mime::is_whole_message_type(&structure.ctype) && size <= PGP_WHOLE_MAX || size as i64 <= WHOLE_MAX {
            let w = imap.uid_fetch(&uid.to_string(), "UID BODY.PEEK[]").await?;
            if let Some(whole) = w.into_iter().find_map(|x| x.whole) {
                return Ok((mime::body_from_raw(h, &whole), Some(Arc::new(whole))));
            }
        }
        let header = f.header.clone().unwrap_or_default();
        Ok((load_big(imap, h, &structure, &header).await?, None))
    })?;
    keep(&key, &body, raw.as_ref());
    if let Some(r) = &raw {
        super::store::put(account_id, folder, uid, r);
    }
    Ok(shown(&key, body, mark_read))
}

/// A message read part by part, whatever its size (the tests).
#[cfg(test)]
pub async fn open_in_parts(account_id: &str, folder: &str, h: &MessageHeader) -> Result<MessageBody, MailError> {
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        imap.select_for(folder, false, &[h.uid]).await?;
        same_numbering(account_id, folder, imap)?;
        let f = imap.uid_fetch(&h.uid.to_string(), "UID FLAGS RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER]").await?;
        let f = f.into_iter().find(|f| f.uid == Some(h.uid)).ok_or_else(MailError::gone)?;
        load_big(imap, h.clone(), &f.structure.clone().unwrap_or_default(), f.header.as_deref().unwrap_or_default()).await
    })
}

/// [body] as shown: marked read at once when [mark_read], and on the server in the background.
fn shown(key: &str, body: MessageBody, mark_read: bool) -> MessageBody {
    let h = body.h().clone();
    if !mark_read || h.seen {
        return body;
    }
    let mut read = body.clone();
    read.header.as_mut().unwrap().seen = true;
    mem(|m| m.bodies.put(key.to_string(), read.clone(), body_size(&read)));
    crate::rt::rt().spawn(async move {
        // Without a connection it's kept for later, like everything else you do.
        if crate::actions::set_seen(vec![h.clone()], true).await.is_err() {
            // Not marked on the server: the copy in memory says unread again, so the next opening retries.
            kept_flag(&h.account_id, &h.folder, &[h.uid], "\\Seen", false);
        }
    });
    read
}

/// Downloads messages ahead, so they open without waiting, the way Thunderbird does it: many messages in one
/// request, newest first, a couple of megabytes at a time. Nothing is marked read.
pub async fn prefetch(account_id: &str, folder: &str, headers: Vec<MessageHeader>) {
    let on_phone = super::store::enabled();
    let max = if on_phone { AHEAD_MAX } else { PREFETCH_MAX };
    let mut todo: Vec<MessageHeader> = headers
        .into_iter()
        .filter(|h| h.size > 0 && h.size <= max && mem(|m| m.bodies.get(&body_key(account_id, folder, h.uid))).is_none() && !(on_phone && super::store::has(account_id, folder, h.uid)))
        .collect();
    todo.sort_by(|a, b| b.uid.cmp(&a.uid));
    let mut batches: Vec<Vec<MessageHeader>> = vec![];
    let mut cur: Vec<MessageHeader> = vec![];
    let mut bytes = 0i64;
    for h in todo {
        if !cur.is_empty() && (bytes + h.size > BATCH_BYTES || cur.len() >= BATCH_COUNT) {
            batches.push(std::mem::take(&mut cur));
            bytes = 0;
        }
        bytes += h.size;
        cur.push(h);
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    for b in batches {
        let uids: Vec<u32> = b.iter().map(|h| h.uid).collect();
        let fetch = async || -> Result<Vec<Fetched>, MailError> {
            crate::with_imap!(account_id, Lane::Sync, |_, imap| {
                imap.select_for(folder, false, &uids).await?;
                imap.uid_fetch(&uid_set(&uids), "UID BODY.PEEK[]").await
            })
        };
        let Ok(got) = fetch().await else {
            return;
        };
        for f in got {
            let (Some(uid), Some(raw)) = (f.uid, f.whole) else { continue };
            let Some(h) = b.iter().find(|h| h.uid == uid) else { continue };
            if on_phone {
                super::store::put(account_id, folder, uid, &raw);
            } else {
                let key = body_key(account_id, folder, uid);
                if mem(|m| m.bodies.get(&key)).is_none() {
                    let raw = Arc::new(raw);
                    let body = mime::body_from_raw(h.clone(), &raw);
                    keep(&key, &body, Some(&raw));
                }
            }
        }
    }
}

fn safe_file_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
    let s = s.trim().trim_start_matches('.').chars().take(120).collect::<String>();
    if s.trim().is_empty() { "attachment".into() } else { s }
}

fn write_part(bytes: &[u8], att: &Attachment) -> Result<std::path::PathBuf, MailError> {
    let dir = super::store::attachments_root().join(mime::uuid_v4());
    let file = dir.join(safe_file_name(&att.name));
    let ok = std::fs::create_dir_all(&dir).is_ok() && {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&file).and_then(|mut f| std::io::Write::write_all(&mut f, bytes)).is_ok()
    };
    if !ok {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(MailError::other(t("Couldn't save the file")));
    }
    Ok(file)
}

/// Downloads an attachment into MailCtrl's cache, to open or save it.
pub async fn download(account_id: &str, folder: &str, uid: u32, att: &Attachment) -> Result<std::path::PathBuf, MailError> {
    let key = body_key(account_id, folder, uid);
    if let Some(p) = att.path.strip_prefix(mime::PGP_PATH) {
        // Inside an encrypted message: only from the decrypted copy in memory.
        let inner = mem(|m| m.decrypted.get(&key)).ok_or_else(|| MailError::other(t("Open the message again to decrypt this attachment")))?;
        let bytes = mime::part_bytes(&inner, p).ok_or_else(|| MailError::other(t("This attachment can't be found in the message any more")))?;
        return write_part(&bytes, att);
    }
    let kept = mem(|m| m.raws.get(&key)).map(|r| (*r).clone()).or_else(|| super::store::get(account_id, folder, uid));
    if let Some(raw) = kept {
        if let Some(bytes) = mime::part_bytes(&raw, &att.path) {
            return write_part(&bytes, att);
        }
    }
    let path = att.path.clone();
    let bytes = crate::with_imap!(account_id, Lane::User, |_, imap| {
        imap.select_for(folder, false, &[uid]).await?;
        same_numbering(account_id, folder, imap)?;
        let s = imap.uid_fetch(&uid.to_string(), "UID BODYSTRUCTURE").await?;
        let structure = s.into_iter().find_map(|f| f.structure).ok_or_else(MailError::gone)?;
        let part = find_section(&structure, &path).cloned().ok_or_else(|| MailError::other(t("This attachment can't be found in the message any more")))?;
        let f = imap.uid_fetch(&uid.to_string(), &format!("UID BODY.PEEK[{}]", section_of(&path))).await?;
        let data = f.into_iter().next().and_then(|f| f.sections.into_iter().next().map(|s| s.1)).ok_or_else(MailError::gone)?;
        if part.ctype == "message/rfc822" {
            return Ok(data);
        }
        Ok(mime::decode_section(&data, &part.encoding, &part.ctype, None).0)
    })?;
    write_part(&bytes, att)
}

/// The bytes of an attachment, for forwarding it.
pub async fn attachment_bytes(account_id: &str, folder: &str, uid: u32, att: &Attachment) -> Result<Vec<u8>, MailError> {
    let p = download(account_id, folder, uid, att).await?;
    let r = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    let out = if r > FORWARD_MAX { Err(MailError::other(t("That's too big to open here"))) } else { std::fs::read(&p).map_err(|_| MailError::generic()) };
    if let Some(d) = p.parent() {
        let _ = std::fs::remove_dir_all(d);
    }
    out
}

// ------------------------------------------------------------------ changes

/// The folder's numbering now.
pub async fn validity(account_id: &str, folder: &str) -> Result<u32, MailError> {
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        let v = imap.select_now(folder, true).await?.uid_validity;
        numbering_given(account_id, folder, v)?;
        Ok(v)
    })
}

/// A folder that had a numbering has one: without it in the answer, its messages aren't taken for other ones.
fn numbering_given(account_id: &str, folder: &str, validity: u32) -> Result<(), MailError> {
    if validity == 0 && crate::data::cache::validity(account_id, folder) != 0 { Err(MailError::cut()) } else { Ok(()) }
}

/// The open folder still has the numbering its list was read with. If not (deleted and made again, or the mail moved to
/// another server), the same numbers mean other messages now, and nothing may be done to those.
fn same_numbering(account_id: &str, folder: &str, imap: &Imap) -> Result<(), MailError> {
    numbered(crate::data::cache::validity(account_id, folder), imap)
}

/// [same_numbering], for numbers that belong to numbering [known] (0: not known).
fn numbered(known: u32, imap: &Imap) -> Result<(), MailError> {
    match &imap.selected {
        Some(s) if known != 0 && s.uid_validity != 0 && s.uid_validity != known => Err(MailError::gone()),
        _ => Ok(()),
    }
}

/// Opens [folder] to change [uids] in it, which belong to numbering [known]. Not known: noted now, so that a second try
/// on a new connection doesn't hit other messages.
async fn open_for(imap: &mut Imap, folder: &str, uids: &[u32], known: &mut u32) -> Result<(), MailError> {
    imap.select_for(folder, true, uids).await?;
    numbered(*known, imap)?;
    if *known == 0 {
        *known = imap.selected.as_ref().map_or(0, |s| s.uid_validity);
    }
    Ok(())
}

/// [validity] here and below: the folder's numbering that [uids] belong to.
pub async fn set_flag(account_id: &str, folder: &str, uids: &[u32], validity: u32, flag: &str, value: bool) -> Result<(), MailError> {
    if uids.is_empty() {
        return Ok(());
    }
    let mut known = validity;
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        open_for(imap, folder, uids, &mut known).await?;
        imap.uid_store(&uid_set(uids), flag, value).await
    })?;
    kept_flag(account_id, folder, uids, flag, value);
    Ok(())
}

pub async fn mark_all_read(account_id: &str, folder: &str) -> Result<(), MailError> {
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        imap.select_now(folder, true).await?;
        let unread = imap.uid_search("UNSEEN").await?;
        if !unread.is_empty() {
            imap.uid_store(&uid_set(&unread), "\\Seen", true).await?;
        }
        Ok(())
    })
}

fn forget_kept(account_id: &str, folder: &str, uids: &[u32]) {
    forget_memory(account_id, folder, uids);
    super::store::remove(account_id, folder, uids);
}

/// Moving on a server that can only copy and delete. [tried]: it may have been half done before, so what [target] has
/// already isn't copied again.
async fn move_by_copy(imap: &mut Imap, folder: &str, uids: &[u32], target: &str, tried: bool) -> Result<(), MailError> {
    imap.may_remove(uids).await?;
    let mut copy = uids.to_vec();
    if tried {
        copy.clear();
        for m in imap.uid_fetch(&uid_set(uids), "UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)]").await? {
            let id = m.header.as_deref().and_then(|h| mime::header_fields(h).message_id);
            if let (Some(uid), false) = (m.uid, has_copy(imap, target, id.as_deref()).await?) {
                copy.push(uid);
            }
            imap.select(folder, true).await?;
        }
    }
    let mut there: Vec<u32> = uids.iter().copied().filter(|u| !copy.contains(u)).collect();
    if !copy.is_empty() {
        there.extend(imap.uid_copy(&copy, target).await?);
    }
    if there.is_empty() { Ok(()) } else { imap.remove(&there).await }
}

/// Moves messages to another folder of the same account. [again]: it was tried before, and may have been half done.
pub async fn move_to(account_id: &str, folder: &str, uids: &[u32], validity: u32, target: &str, again: bool) -> Result<(), MailError> {
    if uids.is_empty() || folder == target {
        return Ok(());
    }
    let (mut tried, mut known) = (again, validity);
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        open_for(imap, folder, uids, &mut known).await?;
        if imap.has("MOVE") {
            return imap.uid_move(uids, target).await;
        }
        let before = std::mem::replace(&mut tried, true);
        move_by_copy(imap, folder, uids, target, before).await
    })?;
    forget_kept(account_id, folder, uids);
    Ok(())
}

/// Deletes messages: to the Trash folder. Without one (or when they turn out to be in it) nothing is deleted, whatever the
/// server's list of folders says or leaves out: for good is only [delete_for_good].
pub async fn delete(account_id: &str, folder: &str, uids: &[u32], validity: u32, again: bool) -> Result<(), MailError> {
    if uids.is_empty() {
        return Ok(());
    }
    let mut again = again;
    for last in [false, true] {
        match special(account_id, |a| a.trash_folder).await? {
            Some(trash) if trash != folder => match move_to(account_id, folder, uids, validity, &trash, again).await {
                // The server says that this Trash isn't there (any more): the folders are looked at again, once.
                Err(MailError::Other(m)) if !last && m.to_ascii_uppercase().contains("[TRYCREATE]") => {
                    accounts::remember(account_id, |a| a.trash_folder = a.trash_folder.take().filter(|t| *t != trash));
                    again = true;
                }
                r => return r,
            },
            _ => break,
        }
    }
    Err(MailError::NoTrash)
}

/// Deletes messages for good: what was in Trash, or what you were asked about.
pub async fn delete_for_good(account_id: &str, folder: &str, uids: &[u32], validity: u32) -> Result<(), MailError> {
    if uids.is_empty() {
        return Ok(());
    }
    let mut known = validity;
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        delete_in(imap, folder, uids, &mut known).await
    })?;
    forget_kept(account_id, folder, uids);
    Ok(())
}

async fn delete_in(imap: &mut Imap, folder: &str, uids: &[u32], known: &mut u32) -> Result<(), MailError> {
    open_for(imap, folder, uids, known).await?;
    imap.remove(uids).await
}

/// What is in [folder] is noted the first time (its numbering and the messages' numbers). A second try, on a new
/// connection, deletes only those: mail that came in meanwhile stays.
async fn empty_in(imap: &mut Imap, folder: &str, noted: &mut Option<(u32, Vec<u32>)>) -> Result<(), MailError> {
    let validity = imap.select_now(folder, true).await?.uid_validity;
    if noted.is_none() {
        *noted = Some((validity, imap.uid_search("ALL").await?));
    }
    match noted {
        // Made anew since: these numbers are other messages.
        Some((v, _)) if *v != validity => Err(folder_gone()),
        Some((_, uids)) if !uids.is_empty() => imap.remove(uids).await,
        _ => Ok(()),
    }
}

/// Deletes everything that is in a folder now for good (Trash or Junk).
pub async fn empty_folder(account_id: &str, folder: &str) -> Result<(), MailError> {
    let mut noted = None;
    crate::with_imap!(account_id, Lane::User, |_, imap| {
        empty_in(imap, folder, &mut noted).await
    })?;
    super::store::clear_folder(account_id, folder);
    Ok(())
}

// ------------------------------------------------------------------ new mail

/// Unread messages in the inbox that arrived after [last_uid]. The first time (no [uid_validity] noted yet,
/// or the server renumbered its messages) it only notes where the inbox is, so turning notifications on
/// doesn't report old mail.
pub async fn check_inbox(account_id: &str, last_uid: u32, uid_validity: u32) -> Result<NewMail, MailError> {
    crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        // Selected afresh, so the counts are the server's now.
        imap.unselect().await;
        let sel = imap.select("INBOX", false).await?.clone();
        let unread = imap.uid_search("UNSEEN").await.map(|v| v.len() as u32).unwrap_or(0);
        let newest = if sel.exists > 0 { imap.fetch(&sel.exists.to_string(), "UID").await?.into_iter().find_map(|f| f.uid).unwrap_or(0) } else { 0 };
        if uid_validity == 0 || sel.uid_validity != uid_validity {
            return Ok(NewMail { fresh: vec![], last_uid: newest, uid_validity: sel.uid_validity, unread });
        }
        if newest <= last_uid {
            return Ok(NewMail { fresh: vec![], last_uid, uid_validity: sel.uid_validity, unread });
        }
        let got = imap.uid_fetch(&format!("{}:*", last_uid + 1), LIST_ITEMS).await?;
        let mut fresh: Vec<MessageHeader> = got.iter().filter_map(|f| header_of(account_id, "INBOX", f)).filter(|h| h.uid > last_uid && !h.seen).collect();
        fresh.sort_by_key(|h| h.uid);
        let n = fresh.len();
        let fresh: Vec<MessageHeader> = fresh.into_iter().skip(n.saturating_sub(20)).collect();
        Ok(NewMail { fresh, last_uid: last_uid.max(newest), uid_validity: sel.uid_validity, unread })
    })
}

/// One more connection to an account, with its inbox open, that waits for the server to say that mail arrived.
pub async fn open_idle(account_id: &str) -> Result<Imap, MailError> {
    let a = get_account(account_id)?;
    let mut imap = connect(&a, IDLE_READ).await?;
    imap.select("INBOX", false).await?;
    Ok(imap)
}

// ------------------------------------------------------------------ sending

/// Refuses to send when an address, a name, the subject or an attachment's name holds a line break or
/// another control character (header and SMTP injection).
fn require_clean(a: &Account, out: &OutgoingMessage) -> Result<(), MailError> {
    let from = a.sender(out.from.as_deref());
    let mut values = vec![a.email.clone(), a.sender_name.clone(), from.email, from.name, out.subject.clone()];
    for x in out.to.iter().chain(&out.cc).chain(&out.bcc) {
        values.push(x.email.clone());
        values.push(x.name.clone());
    }
    for x in &out.attachments {
        values.push(x.name.clone());
        values.push(x.mime_type.clone());
    }
    if values.iter().any(|v| has_control_chars(v)) {
        return Err(MailError::other(t("An address, a name, the subject or an attachment's name contains a line break or another hidden control character, so the message wasn't sent. Retype it and try again.")));
    }
    Ok(())
}

/// [out] exactly as it will be sent (signed or encrypted now, attachments included). Nothing is sent.
pub fn prepare(account_id: &str, out: &OutgoingMessage) -> Result<Vec<u8>, MailError> {
    let a = get_account(account_id)?;
    require_clean(&a, out)?;
    let id = a.sender(out.from.as_deref());
    let from = super::Address::new(&id.name, &id.email);
    mime::build(&from, out).map_err(|e| MailError::other(e.0))
}

/// Sends a message made by [prepare], exactly as it is. [handing_over]: see [Smtp::send].
pub async fn transmit(account_id: &str, raw: &[u8], handing_over: impl FnOnce() -> bool) -> Result<(), MailError> {
    let a = get_account(account_id)?;
    let (from, rcpt) = mime::envelope_of(raw);
    if rcpt.is_empty() {
        return Err(MailError::other(t("Add at least one recipient")));
    }
    let sender = from.filter(|f| a.is_own(f)).unwrap_or_else(|| a.email.clone());
    if rcpt.iter().any(|r| has_control_chars(r) || r.contains(['<', '>'])) || has_control_chars(&sender) {
        return Err(MailError::other(t("An address, a name, the subject or an attachment's name contains a line break or another hidden control character, so the message wasn't sent. Retype it and try again.")));
    }
    let sign_in = a.sign_in(Which::Outgoing);
    let _ahead = sign_in.turn(sign_in.came()).await?;
    let pw = accounts::password(&a).await?;
    let mut smtp = sign_in.told(Smtp::connect(&a.smtp, &a.trusted_certs, &pw).await).map_err(MailError::not_sent)?;
    smtp.send(&sender, &rcpt, &mime::without_bcc(raw), handing_over).await?;
    tokio::spawn(smtp.quit());
    Ok(())
}

/// Puts the copy of a message that was sent in the Sent folder, once. False: this account has no Sent folder.
pub async fn save_copy(account_id: &str, raw: &[u8]) -> Result<bool, MailError> {
    let a = get_account(account_id)?;
    if !a.save_sent {
        return Ok(true);
    }
    let Some(sent) = special(account_id, |a| a.sent_folder).await? else { return Ok(false) };
    let id = mime::header_fields(raw).message_id;
    let mut tried = false;
    crate::with_imap!(account_id, Lane::Sync, |_, imap| {
        // The connection broke the last time: the copy may be there already.
        if std::mem::replace(&mut tried, true) && has_copy(imap, &sent, id.as_deref()).await? {
            return Ok(true);
        }
        imap.append(&sent, "\\Seen", raw).await?;
        Ok(true)
    })
}

async fn has_copy(imap: &mut Imap, sent: &str, id: Option<&str>) -> Result<bool, MailError> {
    let Some(id) = id else { return Ok(false) };
    imap.select_now(sent, false).await?;
    Ok(!imap.uid_search(&format!("HEADER Message-ID {}", super::imap::quote(id))).await?.is_empty())
}

/// [save_copy], for a message whose copy couldn't be saved at the time: looks whether it's there first.
pub async fn save_copy_late(account_id: &str, raw: &[u8]) -> Result<bool, MailError> {
    let a = get_account(account_id)?;
    if let (true, Some(sent)) = (a.save_sent, a.sent_folder.clone()) {
        let id = mime::header_fields(raw).message_id;
        if crate::with_imap!(account_id, Lane::Sync, |_, imap| { has_copy(imap, &sent, id.as_deref()).await })? {
            return Ok(true);
        }
    }
    save_copy(account_id, raw).await
}

/// Sends [raw] with the date of now and saves the copy (the tests).
#[cfg(test)]
pub async fn send_prepared(account_id: &str, raw: &[u8]) -> Result<bool, MailError> {
    let raw = mime::with_date_now(raw);
    transmit(account_id, &raw, || true).await?;
    Ok(save_copy(account_id, &raw).await.unwrap_or(false))
}

#[cfg(test)]
pub async fn send(account_id: &str, out: &OutgoingMessage) -> Result<bool, MailError> {
    send_prepared(account_id, &prepare(account_id, out)?).await
}

// ------------------------------------------------------------------ speed

/// How long each step with the server takes, measured on a separate, fresh connection. Nothing changes.
pub async fn speed_test(account_id: &str) -> Result<SpeedReport, MailError> {
    let a = get_account(account_id)?;
    let pw = accounts::password(&a).await?;
    let t0 = Instant::now();
    let _ = tokio::net::lookup_host(format!("{}:{}", a.imap.host, a.imap.port)).await;
    let lookup = t0.elapsed().as_millis() as u64;
    let t1 = Instant::now();
    let mut imap = Imap::connect(&a.imap, &a.trusted_certs, &pw, READ_TIMEOUT).await?;
    let sign_in = t1.elapsed().as_millis() as u64;
    let res = async {
        let t2 = Instant::now();
        let total = imap.select("INBOX", false).await?.exists;
        let open_inbox = t2.elapsed().as_millis() as u64;
        let mut rts = vec![];
        for _ in 0..3 {
            let t = Instant::now();
            imap.noop().await?;
            rts.push(t.elapsed().as_millis() as u64);
        }
        rts.sort_unstable();
        let t3 = Instant::now();
        let listed = if total == 0 { vec![] } else { imap.fetch(&format!("{}:{}", total.saturating_sub(24).max(1), total), LIST_ITEMS).await? };
        let list = t3.elapsed().as_millis() as u64;
        let mut open_ms = None;
        let mut open_kb = None;
        if let Some(last) = listed.iter().max_by_key(|f| f.uid) {
            if last.size.is_some_and(|s| (s as i64) <= WHOLE_MAX) {
                let t4 = Instant::now();
                let w = imap.uid_fetch(&last.uid.unwrap_or(0).to_string(), "UID BODY.PEEK[]").await?;
                let n = w.iter().find_map(|f| f.whole.as_ref().map(|x| x.len())).unwrap_or(0);
                open_ms = Some(t4.elapsed().as_millis() as u64);
                open_kb = Some(((n + 1023) / 1024) as u64);
            }
        }
        Ok::<_, MailError>(SpeedReport {
            lookup_ms: lookup,
            sign_in_ms: sign_in,
            round_trip_ms: rts[1],
            open_inbox_ms: open_inbox,
            list_ms: list,
            listed: listed.len(),
            open_ms,
            open_kb,
            compressed: imap.compressed,
            encrypted: a.imap.security != Security::None,
        })
    }
    .await;
    imap.logout().await;
    res
}

#[cfg(test)]
mod delete_tests {
    use super::*;
    use crate::mail::{Security, ServerConfig};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A folder on a stand-in server: what is in it, and when to break the connection.
    #[derive(Default)]
    struct Box_ {
        caps: &'static str,
        validity: u32,
        /// Number, and marked as deleted.
        mail: Vec<(u32, bool)>,
        copied: Vec<u32>,
        /// Breaks once: at the first command with this in it, before or after doing it; then this happens.
        cut: Option<(&'static str, bool, fn(&mut Box_))>,
        /// Happens once after the first command with this in it.
        then: Option<(&'static str, fn(&mut Box_))>,
        /// What it says instead of "OK done" to a command with this in it.
        says: Option<(&'static str, &'static str)>,
        got: Vec<String>,
    }
    type Shared = Arc<Mutex<Box_>>;

    fn within(set: &str, u: u32) -> bool {
        set.split(',').any(|p| {
            let (a, b) = p.split_once(':').unwrap_or((p, p));
            (a.parse::<u32>().unwrap()..=b.parse::<u32>().unwrap()).contains(&u)
        })
    }

    impl Box_ {
        fn does(&mut self, c: &str) -> String {
            let w: Vec<&str> = c.split(' ').collect();
            match w.as_slice() {
                ["CAPABILITY"] => format!("* CAPABILITY IMAP4rev1{}\r\n", self.caps),
                ["SELECT", ..] => format!("* {} EXISTS\r\n* OK [UIDVALIDITY {}] x\r\n* OK [UIDNEXT 900] x\r\n", self.mail.len(), self.validity),
                ["UID", "SEARCH", what] => {
                    let l: Vec<String> = self.mail.iter().filter(|m| *what == "ALL" || m.1).map(|m| m.0.to_string()).collect();
                    format!("* SEARCH {}\r\n", l.join(" ")).replace(" \r", "\r")
                }
                ["UID", "STORE", set, op, _] => {
                    self.mail.iter_mut().filter(|m| within(set, m.0)).for_each(|m| m.1 = op.starts_with('+'));
                    String::new()
                }
                ["UID", "COPY", set, _] => {
                    let l: Vec<u32> = self.mail.iter().map(|m| m.0).filter(|u| within(set, *u)).collect();
                    self.copied.extend(l);
                    String::new()
                }
                ["UID", "EXPUNGE", set] => {
                    self.mail.retain(|m| !(m.1 && within(set, m.0)));
                    String::new()
                }
                ["EXPUNGE"] => {
                    self.mail.retain(|m| !m.1);
                    String::new()
                }
                _ => String::new(),
            }
        }
        fn left(&self) -> Vec<u32> {
            self.mail.iter().map(|m| m.0).collect()
        }
    }

    async fn server(b: Box_) -> (Shared, u16) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let b = Arc::new(Mutex::new(b));
        let shared = b.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let b = b.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    w.write_all(b"* OK hello\r\n").await.unwrap();
                    while let Ok(Some(c)) = lines.next_line().await {
                        let (tag, c) = c.split_once(' ').unwrap();
                        let says = b.lock().unwrap().says.filter(|x| c.contains(x.0)).map_or("OK done", |x| x.1);
                        if says.starts_with("NO") {
                            w.write_all(format!("{tag} {says}\r\n").as_bytes()).await.unwrap();
                            continue;
                        }
                        let answer = {
                            let mut b = b.lock().unwrap();
                            b.got.push(c.to_string());
                            let cut = b.cut.take_if(|x| c.contains(x.0));
                            if let Some((_, after, then)) = cut {
                                if after {
                                    b.does(c);
                                }
                                then(&mut b);
                                return;
                            }
                            let a = b.does(c);
                            if let Some((_, f)) = b.then.take_if(|x| c.contains(x.0)) {
                                f(&mut b);
                            }
                            a
                        };
                        if w.write_all(format!("{answer}{tag} {says}\r\n").as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (shared, port)
    }

    async fn sign_in(port: u16) -> Imap {
        let cfg = ServerConfig { host: "127.0.0.1".into(), port, security: Security::None, username: "alice".into() };
        Imap::connect(&cfg, &[], "x", Duration::from_secs(5)).await.unwrap()
    }

    fn mail(uids: &[u32]) -> Vec<(u32, bool)> {
        uids.iter().map(|u| (*u, false)).collect()
    }

    const PLUS: &str = " UIDPLUS";

    #[test]
    fn emptying_again_after_a_break_leaves_new_mail() {
        crate::rt::rt().block_on(async {
            for caps in [PLUS, ""] {
                for (at, after) in [("UID STORE", false), ("UID STORE", true), ("EXPUNGE", false), ("EXPUNGE", true)] {
                    let (b, port) = server(Box_ { caps, validity: 5, mail: mail(&[3, 4, 9]), cut: Some((at, after, |b| b.mail.push((12, false)))), ..Default::default() }).await;
                    let mut noted = None;
                    assert!(empty_in(&mut sign_in(port).await, "Trash", &mut noted).await.unwrap_err().is_net());
                    empty_in(&mut sign_in(port).await, "Trash", &mut noted).await.unwrap();
                    assert_eq!(b.lock().unwrap().left(), [12], "{caps} {at} {after}");
                }
            }
        });
    }

    #[test]
    fn a_folder_made_anew_is_left_alone() {
        crate::rt::rt().block_on(async {
            let anew = |b: &mut Box_| {
                b.validity = 6;
                b.mail = mail(&[3, 4]);
            };
            let (b, port) = server(Box_ { caps: PLUS, validity: 5, mail: mail(&[3, 4]), cut: Some(("UID STORE", false, anew)), ..Default::default() }).await;
            let mut noted = None;
            assert!(empty_in(&mut sign_in(port).await, "Trash", &mut noted).await.unwrap_err().is_net());
            assert!(matches!(empty_in(&mut sign_in(port).await, "Trash", &mut noted).await, Err(MailError::Other(_))));
            assert_eq!(b.lock().unwrap().mail, mail(&[3, 4]));
            // One message or a selection: also when the numbering wasn't known before the first try.
            for known in [0, 5] {
                let (b, port) = server(Box_ { caps: PLUS, validity: 5, mail: mail(&[3, 4]), cut: Some(("UID STORE", false, anew)), ..Default::default() }).await;
                let mut known = known;
                assert!(delete_in(&mut sign_in(port).await, "Trash", &[3], &mut known).await.unwrap_err().is_net());
                assert!(matches!(delete_in(&mut sign_in(port).await, "Trash", &[3], &mut known).await, Err(MailError::Other(_))));
                assert_eq!(b.lock().unwrap().mail, mail(&[3, 4]));
            }
        });
    }

    #[test]
    fn what_another_program_marked_stays() {
        crate::rt::rt().block_on(async {
            let marked = || vec![(3, false), (4, true), (9, false)];
            // The server can delete by number: only that one goes.
            let (b, port) = server(Box_ { caps: PLUS, validity: 5, mail: marked(), ..Default::default() }).await;
            delete_in(&mut sign_in(port).await, "Trash", &[3], &mut 5).await.unwrap();
            assert_eq!(b.lock().unwrap().mail, [(4, true), (9, false)]);
            // It can't: nothing is deleted, nothing is marked, and it's said. The same for a move by copying.
            let (b, port) = server(Box_ { validity: 5, mail: marked(), ..Default::default() }).await;
            let mut imap = sign_in(port).await;
            assert!(matches!(delete_in(&mut imap, "Trash", &[3], &mut 5).await, Err(MailError::Other(m)) if m.contains("Another app")));
            assert!(move_by_copy(&mut imap, "Trash", &[3], "Archive", false).await.is_err());
            assert!(imap.uid_move(&[3], "Archive").await.is_err());
            {
                let b = b.lock().unwrap();
                assert!(b.mail == marked() && b.copied.is_empty());
                assert!(!b.got.iter().any(|c| c.starts_with("EXPUNGE")), "{:?}", b.got);
            }
            // Marked in between: ours are put back as they were.
            let (b, port) = server(Box_ { validity: 5, mail: mail(&[3, 4]), then: Some(("UID STORE", |b| b.mail[1].1 = true)), ..Default::default() }).await;
            assert!(delete_in(&mut sign_in(port).await, "Trash", &[3], &mut 5).await.is_err());
            assert_eq!(b.lock().unwrap().mail, [(3, false), (4, true)]);
            // Marked by an earlier try that broke off: that's ours.
            let (b, port) = server(Box_ { validity: 5, mail: vec![(3, true), (4, false)], ..Default::default() }).await;
            delete_in(&mut sign_in(port).await, "Trash", &[3], &mut 5).await.unwrap();
            assert_eq!(b.lock().unwrap().left(), [4]);
        });
    }

    /// Without MOVE: only what the server says it copied goes from the folder, and nothing when it refused.
    #[test]
    fn only_what_was_copied_goes() {
        crate::rt::rt().block_on(async {
            let cases: [(Option<(&str, &str)>, &[u32]); 5] = [
                (None, &[9]),
                (Some(("COPY", "OK [COPYUID 7 3:4 30:31] done")), &[9]),
                (Some(("COPY", "OK [copyuid 7 4 31] done")), &[3, 9]),
                (Some(("COPY", "NO [OVERQUOTA] Trash is full")), &[3, 4, 9]),
                (Some(("COPY", "NO [NOPERM] Not allowed")), &[3, 4, 9]),
            ];
            for (says, left) in cases {
                for direct in [false, true] {
                    let (b, port) = server(Box_ { caps: PLUS, validity: 5, mail: mail(&[3, 4, 9]), says, ..Default::default() }).await;
                    let mut imap = sign_in(port).await;
                    imap.select("INBOX", true).await.unwrap();
                    let r = if direct { imap.uid_move(&[3, 4], "Trash").await } else { move_by_copy(&mut imap, "INBOX", &[3, 4], "Trash", false).await };
                    assert_eq!(r.is_err(), says.is_some_and(|s| s.1.starts_with("NO")), "{says:?}");
                    assert_eq!(b.lock().unwrap().mail, mail(left), "{says:?}");
                }
            }
        });
    }

    #[test]
    fn many_messages_go_in_pieces() {
        let uids: Vec<u32> = (0..5000).map(|i| 100_000 + i * 2).collect();
        let sets = crate::mail::imap::uid_sets(&uids);
        assert!(sets.len() > 1 && sets.iter().all(|s| s.len() < 7100));
        assert_eq!(sets.join(","), uid_set(&uids));
        assert!(crate::mail::imap::uid_sets(&[]).is_empty() && uid_set(&[]).is_empty());
    }
}
