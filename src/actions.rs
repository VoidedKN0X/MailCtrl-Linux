// SPDX-License-Identifier: GPL-3.0-only
//! Everything you do to mail, on the server and in the list on the phone (MailActions.kt and the sending
//! half of AppContainer.kt). Changes show straight away; when the server refuses, the folder is read again
//! so the list shows the truth. These run on the Tokio runtime.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::crypto::pgp_engine::UnlockedKey;
use crate::data::drafts::{self, Draft};
use crate::data::later::{self, OutboxItem};
use crate::data::pending::{self, Change, What};
use crate::data::accounts::Account;
use crate::data::filters::{Filters, SCRIPT};
use crate::data::{accounts, cache, lists, prefs};
use crate::i18n::{f, t};
use crate::mail::client;
use crate::mail::sieve::Sieve;
use crate::mail::{FolderInfo, MailError, MessageHeader, OutgoingAttachment, OutgoingMessage, now_ms};

pub const INBOX: &str = "INBOX";
pub const PAGE: u32 = 50;
/// How many of a folder's newest messages on the phone are checked for changes on every refresh.
const SYNC_WINDOW: usize = 300;
/// Unread messages read ahead after an inbox refresh (copies not kept on the phone).
const READ_AHEAD: usize = 5;
/// Messages of a folder downloaded ahead and kept on the phone, newest first.
const AHEAD: usize = 50;
/// Opening a tab again within this time shows what's there without asking the server again.
pub const RECENT_S: u64 = 30;
pub const FOLDERS_RECENT_S: u64 = 120;

static REFRESHED: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

fn stamp(key: String) {
    REFRESHED.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, Instant::now());
}

fn fresh(key: &str, max_s: u64) -> bool {
    REFRESHED.lock().unwrap().as_ref().and_then(|m| m.get(key)).is_some_and(|t| t.elapsed().as_secs() < max_s)
}

pub fn is_fresh(account: &str, folder: &str) -> bool {
    fresh(&format!("{account}|{folder}"), RECENT_S)
}

pub fn folders_fresh(account: &str) -> bool {
    fresh(&format!("{account}|folders"), FOLDERS_RECENT_S)
}

/// Brings a folder's list up to date with the server, downloading only what changed.
pub async fn refresh(account: &str, folder: &str) -> Result<(), MailError> {
    catch_up(account).await?;
    let mut sync = loop {
        // The keyring hasn't given the key yet: the list on this phone can't be read, and that nothing is known says nothing.
        let no_key = crate::data::secret::data_key().is_none();
        let known = cache::known(account, folder, SYNC_WINDOW);
        let sync = client::sync(account, folder, known, PAGE, no_key).await?;
        // (It often gives the key and the password at the same moment.)
        if !no_key || crate::data::secret::data_key().is_none() {
            break sync;
        }
    };
    // The connection may have gone meanwhile, and something done to mail that the server doesn't know of yet.
    let leaving = pending::leaving(account, folder);
    if !leaving.is_empty() {
        sync.fresh.retain(|h| !leaving.contains(&h.uid));
    }
    cache::apply_sync(account, folder, &sync);
    stamp(format!("{account}|{folder}"));
    if crate::mail::store::enabled() || folder == INBOX {
        read_ahead(account, folder);
    }
    Ok(())
}

/// Downloads messages ahead in the background, so they open without waiting.
fn read_ahead(account: &str, folder: &str) {
    let wanted = if crate::mail::store::enabled() { cache::newest(account, folder, AHEAD, false) } else { cache::newest(account, folder, READ_AHEAD, true) };
    let (a, f) = (account.to_string(), folder.to_string());
    tokio::spawn(async move { client::prefetch(&a, &f, wanted).await });
}

/// Refreshes the inboxes of [ids] at once (skipping those refreshed a moment ago unless [force]).
/// Returns the problems, per account.
pub async fn refresh_inboxes(ids: Vec<String>, force: bool) -> HashMap<String, MailError> {
    let due: Vec<String> = ids.into_iter().filter(|id| force || !is_fresh(id, INBOX)).collect();
    let tasks: Vec<_> = due.into_iter().map(|id| tokio::spawn(async move { (id.clone(), refresh(&id, INBOX).await) })).collect();
    let mut out = HashMap::new();
    for t in tasks {
        if let Ok((id, Err(e))) = t.await {
            out.insert(id, e);
        }
    }
    out
}

/// Older messages below what's shown. Returns whether there are more still.
pub async fn load_more(account: &str, folder: &str) -> Result<bool, MailError> {
    let Some(oldest) = cache::oldest_uid(account, folder) else {
        refresh(account, folder).await?;
        return Ok(true);
    };
    let page = client::messages(account, folder, PAGE, Some(oldest)).await?;
    cache::put_older(&page.headers);
    if crate::mail::store::enabled() {
        let (a, f, h) = (account.to_string(), folder.to_string(), page.headers.clone());
        tokio::spawn(async move { client::prefetch(&a, &f, h).await });
    }
    Ok(page.has_more)
}

pub async fn refresh_folders(account: &str) -> Result<Vec<FolderInfo>, MailError> {
    let list = client::folders(account).await?;
    cache::put_folders(account, &list);
    stamp(format!("{account}|folders"));
    Ok(list)
}

/// Forgets what the phone has of [folder]: it has another name now, or is gone.
fn forget_folder(account: &str, folder: &str) {
    cache::clear_folder(account, folder);
    crate::mail::store::clear_folder(account, folder);
    crate::data::later::forget_snoozed(|z| z.account_id == account && z.folder == folder);
}

pub async fn create_folder(account: &str, parent: Option<&str>, name: &str) -> Result<(), MailError> {
    client::create_folder(account, parent, name).await?;
    refresh_folders(account).await.map(|_| ())
}

/// What still waits for the server is done first: it's about the folder under the name it has now.
pub async fn rename_folder(account: &str, folder: &str, name: &str) -> Result<(), MailError> {
    catch_up(account).await?;
    let all = cache::folders(account);
    let under: Vec<String> = all.iter().filter(|x| x.full_name == folder || all.iter().any(|p| p.full_name == folder && crate::mail::folder_rules::is_in(x, p))).map(|x| x.full_name.clone()).collect();
    client::rename_folder(account, folder, name).await?;
    for x in under {
        forget_folder(account, &x);
    }
    refresh_folders(account).await.map(|_| ())
}

pub async fn delete_folder(account: &str, folder: &str, expected: u32) -> Result<(), MailError> {
    catch_up(account).await?;
    client::delete_folder(account, folder, expected).await?;
    forget_folder(account, folder);
    refresh_folders(account).await.map(|_| ())
}

fn groups(headers: &[MessageHeader]) -> Vec<(String, String, Vec<u32>)> {
    let mut m: Vec<(String, String, Vec<u32>)> = vec![];
    for h in headers {
        match m.iter_mut().find(|(a, f, _)| *a == h.account_id && *f == h.folder) {
            Some(g) => g.2.push(h.uid),
            None => m.push((h.account_id.clone(), h.folder.clone(), vec![h.uid])),
        }
    }
    m
}

/// Does [what] to messages on the server (the list shows it already). Without a connection it's kept and done as
/// soon as there is one; when the server refuses, the folder is read again so the list shows the truth.
async fn change(account: &str, folder: &str, uids: Vec<u32>, what: What) -> Result<(), MailError> {
    let c = Change { account: account.into(), folder: folder.into(), validity: cache::validity(account, folder), uids, what, tries: 0, tried: 0 };
    let r = match catch_up(account).await {
        Ok(()) => apply(&c, false).await,
        Err(e) => Err(e),
    };
    match r {
        Err(e) if e.is_net() && pending::add(c) => {
            crate::events::emit(crate::events::Event::Offline);
            crate::bg::outbox_changed();
            Ok(())
        }
        r => on_server(account, folder, r).await,
    }
}

/// [again]: it may have been (half) done before.
async fn apply(c: &Change, again: bool) -> Result<(), MailError> {
    match &c.what {
        What::Flag { flag, on } => client::set_flag(&c.account, &c.folder, &c.uids, c.validity, flag, *on).await,
        What::Move { target } => client::move_to(&c.account, &c.folder, &c.uids, c.validity, target, again).await,
        What::Delete => client::delete(&c.account, &c.folder, &c.uids, c.validity, again).await,
        What::DeleteForGood => client::delete_for_good(&c.account, &c.folder, &c.uids, c.validity).await,
    }
}

static CATCHING_UP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Folders with something back in them that you had taken out: the server refused that. Also after the list was read
/// again: you may have been asked about emptying it before that.
static LOOK_AGAIN: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

/// How many deleted messages came back in their lists as there is no Trash, and nobody was told yet.
static NO_TRASH: AtomicUsize = AtomicUsize::new(0);

pub fn take_no_trash() -> usize {
    NO_TRASH.swap(0, Ordering::SeqCst)
}

/// [n] deleted messages are back in their lists: said for all of them at once, not one by one.
pub fn came_back(n: usize) {
    if n > 0 {
        NO_TRASH.fetch_add(n, Ordering::SeqCst);
        crate::events::emit(crate::events::Event::NoTrash);
    }
}

/// Test builds only: MAILCTRL_LATER=<minutes> stands for the time between two occasions.
fn later_for_a_test() -> i64 {
    crate::hook!("MAILCTRL_LATER").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) * 60_000
}

/// How many messages came back as the server's answers never were whole, and nobody was told yet.
static GIVEN_UP: AtomicUsize = AtomicUsize::new(0);

pub fn take_given_up() -> usize {
    GIVEN_UP.swap(0, Ordering::SeqCst)
}

fn gave_up(n: usize) {
    if n > 0 {
        GIVEN_UP.fetch_add(n, Ordering::SeqCst);
        crate::events::emit(crate::events::Event::NoTrash);
    }
}

/// Does on the server what was kept for it. An error means it can't be reached (still).
pub async fn catch_up(account: &str) -> Result<(), MailError> {
    if pending::of(account).is_empty() {
        return Ok(());
    }
    if accounts::unreadable() {
        // Not a refusal: it waits until the accounts can be read again.
        return Err(MailError::no_account());
    }
    let _one = CATCHING_UP.lock().await;
    let (mut back, mut given_up) = (0, 0);
    for c in pending::of(account) {
        let r = match client::validity(account, &c.folder).await {
            Ok(v) if v == c.validity => apply(&c, true).await,
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        };
        match r {
            // The server's answer wasn't whole: only this one waits. Not for ever: then it's back in its list too.
            Err(e) if e == MailError::cut() => {
                if !matches!(c.what, What::Flag { .. }) && pending::half_answered(&c, now_ms() + later_for_a_test()) {
                    given_up += c.uids.len();
                    cache::start_over(account, &c.folder);
                    LOOK_AGAIN.lock().unwrap().insert((account.into(), c.folder.clone()));
                    // (Counted since, so by what it is about.)
                    for x in pending::of(account).into_iter().filter(|x| Change { tries: c.tries, tried: c.tried, ..x.clone() } == c) {
                        pending::done(&x);
                    }
                }
            }
            // Back in the list, where you can delete it again and are asked.
            Err(MailError::NoTrash) => {
                cache::start_over(account, &c.folder);
                LOOK_AGAIN.lock().unwrap().insert((account.into(), c.folder.clone()));
                pending::done(&c);
                back += c.uids.len();
            }
            // Locked, or the password was refused: it waits as well.
            Err(e) if !matches!(e, MailError::Other(_)) => {
                came_back(back);
                gave_up(given_up);
                return Err(e);
            }
            // Refused (the folder is gone, say): the list is read again from the start, so it shows the truth.
            Err(_) => {
                cache::start_over(account, &c.folder);
                LOOK_AGAIN.lock().unwrap().insert((account.into(), c.folder.clone()));
                pending::done(&c);
                crate::events::emit(crate::events::Event::Refused);
            }
            Ok(()) => pending::done(&c),
        }
    }
    came_back(back);
    gave_up(given_up);
    Ok(())
}

/// After a change on the server: when it's refused, the folder is read again so the list shows the truth.
async fn on_server(account: &str, folder: &str, r: Result<(), MailError>) -> Result<(), MailError> {
    if let Err(e) = &r {
        if matches!(e, MailError::Other(_) | MailError::NoTrash) {
            cache::start_over(account, folder);
        }
        let _ = refresh(account, folder).await;
    }
    r
}

fn flag(name: &str, on: bool) -> What {
    What::Flag { flag: name.into(), on }
}

pub async fn set_seen(headers: Vec<MessageHeader>, seen: bool) -> Result<(), MailError> {
    for (a, f, uids) in groups(&headers) {
        cache::set_flags(&a, &f, &uids, Some(seen), None, None);
        change(&a, &f, uids, flag("\\Seen", seen)).await?;
    }
    Ok(())
}

pub async fn set_flagged(headers: Vec<MessageHeader>, flagged: bool) -> Result<(), MailError> {
    for (a, f, uids) in groups(&headers) {
        cache::set_flags(&a, &f, &uids, None, Some(flagged), None);
        change(&a, &f, uids, flag("\\Flagged", flagged)).await?;
    }
    Ok(())
}

pub async fn mark_answered(account: &str, folder: &str, uid: u32) {
    cache::set_flags(account, folder, &[uid], None, None, Some(true));
    let _ = change(account, folder, vec![uid], flag("\\Answered", true)).await;
}

pub async fn mark_all_read(account: &str, folder: &str) -> Result<(), MailError> {
    let unread: Vec<u32> = cache::newest(account, folder, usize::MAX, true).iter().map(|h| h.uid).collect();
    cache::mark_folder_read(account, folder);
    match client::mark_all_read(account, folder).await {
        // At least those on the phone, once there is a connection.
        Err(e) if e.is_net() && !unread.is_empty() => change(account, folder, unread, flag("\\Seen", true)).await,
        r => on_server(account, folder, r).await,
    }
}

/// Deletes messages: to Trash, or for good when they're in the folder that is known to be Trash. Gives back those it left
/// as they are, as there is no Trash to put them in: only you can say that these go for good ([delete_for_good]).
pub async fn delete(headers: Vec<MessageHeader>) -> Result<Vec<MessageHeader>, MailError> {
    let mut left = vec![];
    for (a, f, uids) in groups(&headers) {
        let in_trash = accounts::get(&a).and_then(|x| x.trash_folder).is_some_and(|t| t == f);
        cache::remove(&a, &f, &uids);
        match change(&a, &f, uids, if in_trash { What::DeleteForGood } else { What::Delete }).await {
            Err(MailError::NoTrash) => left.extend(headers.iter().filter(|h| h.account_id == a && h.folder == f).cloned()),
            r => r?,
        }
    }
    Ok(left)
}

/// After "Delete for good?".
pub async fn delete_for_good(headers: Vec<MessageHeader>) -> Result<(), MailError> {
    for (a, f, uids) in groups(&headers) {
        cache::remove(&a, &f, &uids);
        change(&a, &f, uids, What::DeleteForGood).await?;
    }
    Ok(())
}

/// Whether messages of this account can be archived (it has an Archive or All Mail folder).
pub fn can_archive(account: &str, folder: &str) -> bool {
    accounts::get(account).and_then(|a| a.archive_folder).is_some_and(|t| t != folder)
}

pub fn can_junk(account: &str, folder: &str) -> bool {
    accounts::get(account).and_then(|a| a.junk_folder).is_some_and(|t| t != folder)
}

pub async fn archive(headers: Vec<MessageHeader>) -> Result<(), MailError> {
    for (a, f, uids) in groups(&headers) {
        let Some(target) = accounts::get(&a).and_then(|x| x.archive_folder).filter(|t| *t != f) else { continue };
        cache::remove(&a, &f, &uids);
        change(&a, &f, uids, What::Move { target }).await?;
    }
    Ok(())
}

pub async fn move_to(headers: Vec<MessageHeader>, target: String) -> Result<(), MailError> {
    for (a, f, uids) in groups(&headers) {
        if f == target {
            continue;
        }
        cache::remove(&a, &f, &uids);
        change(&a, &f, uids, What::Move { target: target.clone() }).await?;
    }
    Ok(())
}

pub async fn junk(headers: Vec<MessageHeader>) -> Result<(), MailError> {
    for (a, f, uids) in groups(&headers) {
        let Some(target) = accounts::get(&a).and_then(|x| x.junk_folder).filter(|t| *t != f) else { continue };
        cache::remove(&a, &f, &uids);
        change(&a, &f, uids, What::Move { target }).await?;
    }
    Ok(())
}

pub async fn empty_folder(account: &str, folder: &str) -> Result<(), MailError> {
    // Asked first: this can't wait for a connection (other mail may be in there by then).
    // What you took out of it without a connection goes out first. Refused (also a moment ago, in the background):
    // it's still in there, so you look again.
    let caught_up = catch_up(account).await;
    let again = caught_up.is_ok() && LOOK_AGAIN.lock().unwrap().remove(&(account.to_string(), folder.to_string()));
    let r = match caught_up {
        Ok(()) if again || cache::to_start_over(account).iter().any(|f| f == folder) => Err(client::folder_changed()),
        Ok(()) => client::empty_folder(account, folder).await,
        Err(e) => Err(e),
    };
    if r.is_ok() {
        cache::clear_folder(account, folder);
        // Mail that came in meanwhile is still there.
        let _ = refresh(account, folder).await;
    }
    on_server(account, folder, r).await
}

// ------------------------------------------------------------------ sending

/// A message held for the Undo seconds: the bar at the bottom offers Undo until [until].
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct PendingUndo {
    pub id: String,
    pub account_id: String,
    pub until: i64,
}

static PENDING_UNDO: Mutex<Option<PendingUndo>> = Mutex::new(None);

pub fn pending_undo() -> Option<PendingUndo> {
    PENDING_UNDO.lock().unwrap().clone()
}

pub fn set_pending_undo(p: Option<PendingUndo>) {
    *PENDING_UNDO.lock().unwrap() = p;
    crate::events::emit(crate::events::Event::Undo);
}

/// What came of sending.
pub enum SendOutcome {
    Sent { copy_saved: bool },
    /// Waiting (Send later, or the Undo seconds).
    Waiting { at: i64, undo: bool },
    /// It's under "Scheduled and snoozed", for this reason: the connection broke at the very end, so it may have gone
    /// out (or it didn't, and couldn't be made a draft again).
    Maybe(String),
    /// The server couldn't be reached: it waits there too, and goes out by itself.
    NoConnection,
}

/// Sends a message (or puts it in the outbox for later). Until it's gone it stays a draft; if it fails, the
/// draft is kept, a notification says why, and the reason is returned.
pub async fn send(draft: Draft, attachments: Vec<OutgoingAttachment>, signer: Option<UnlockedKey>, send_at: Option<i64>) -> Result<SendOutcome, String> {
    accounts::ask_again(&draft.account_id);
    let r = send_inner(&draft, attachments, signer, send_at).await;
    if let Err(reason) = &r {
        let _ = drafts::save(&draft);
        if let Some(a) = accounts::get(&draft.account_id) {
            crate::bg::notify_send_failed(&a, &draft.subject, reason);
        }
    }
    crate::events::emit(crate::events::Event::Later);
    r
}

async fn send_inner(draft: &Draft, attachments: Vec<OutgoingAttachment>, signer: Option<UnlockedKey>, send_at: Option<i64>) -> Result<SendOutcome, String> {
    let account = accounts::get(&draft.account_id).ok_or_else(|| MailError::no_account().message())?;
    let pgp = crate::crypto::service::pgp_outgoing(&account, draft, signer).map_err(|e| e.message())?;
    let smime = crate::crypto::service::smime_outgoing(&account, draft).map_err(|e| e.message())?;
    let options = prefs::load();
    // The key in an Autocrypt header is for the account's own address, not for an identity.
    let own_address = account.sender(draft.from.as_deref()).email.eq_ignore_ascii_case(&account.email);
    let out = OutgoingMessage {
        to: draft.to.clone(),
        cc: draft.cc.clone(),
        bcc: draft.bcc.clone(),
        subject: draft.subject.clone(),
        body: draft.body.clone(),
        attachments,
        in_reply_to: draft.in_reply_to.clone(),
        references: draft.references.clone(),
        pgp,
        smime,
        autocrypt: if own_address { crate::crypto::service::autocrypt_header(&account) } else { None },
        from: draft.from.clone(),
        protect_subject: options.encrypt_subject,
    };
    let now = now_ms();
    let at = send_at.or(if options.undo_send > 0 { Some(now + options.undo_send as i64 * 1000) } else { None });
    if let Some(at) = at {
        let raw = client::prepare(&draft.account_id, &out).map_err(|e| e.message())?;
        let undo = send_at.is_none();
        let item = OutboxItem { id: draft.id.clone(), account_id: draft.account_id.clone(), draft: draft.clone(), send_at: at, created: now, undo, error: None, handed: false, copy: false, tries: 0, waits: 0 };
        if later::add(item, &raw) {
            drafts::delete(&draft.id);
            if undo {
                set_pending_undo(Some(PendingUndo { id: draft.id.clone(), account_id: draft.account_id.clone(), until: at }));
            }
            crate::bg::outbox_changed();
            return Ok(SendOutcome::Waiting { at, undo });
        }
        // It can't be kept encrypted on this phone: a scheduled message isn't sent early instead.
        if !undo {
            return Err(t("This message can't be kept encrypted on this phone right now, so it can't be scheduled. It's still a draft.").into());
        }
    }
    // Kept like a message sent later while it goes out, so that it's never lost and never sent twice, whatever
    // happens to the connection, to MailCtrl or to the phone meanwhile.
    let raw = client::prepare(&draft.account_id, &out).map_err(|e| e.message())?;
    let item = OutboxItem { id: draft.id.clone(), account_id: draft.account_id.clone(), draft: draft.clone(), send_at: now, created: now, undo: true, error: None, handed: false, copy: false, tries: 0, waits: 0 };
    if !later::add_claimed(item.clone(), &raw) {
        return Err(t("this phone can't keep it encrypted right now").into());
    }
    drafts::delete(&draft.id);
    match transmit(&item, &raw).await {
        Ok(copy_saved) => {
            drafts::delete(&draft.id);
            after_sent(draft).await;
            Ok(SendOutcome::Sent { copy_saved })
        }
        Err(MailError::MaybeSent) => {
            let reason = MailError::MaybeSent.message();
            later::finish(&draft.id, false, Some(reason.clone()));
            Ok(SendOutcome::Maybe(reason))
        }
        Err(e) if e.never_connected() && later::wait(&draft.id, crate::bg::online()) => {
            crate::bg::outbox_changed();
            Ok(SendOutcome::NoConnection)
        }
        Err(e) => {
            // Kept as a draft first (see [send]).
            let _ = drafts::save(draft);
            if later::finish(&draft.id, true, None) {
                return Err(e.message());
            }
            // It can't be taken off the list now, so it goes out by itself later: not a draft as well.
            drafts::delete(&draft.id);
            Ok(SendOutcome::Maybe(f("{reason}. It stays under You, “Scheduled and snoozed”, and is tried again.", &[("reason", &e.message())])))
        }
    }
}

/// Sends a message of the outbox (claimed before: [later::begin], [later::add_claimed]) with the date of now, and
/// takes it off the outbox once it's gone. Returns whether its copy is, or will be, in Sent.
pub async fn transmit(item: &OutboxItem, raw: &[u8]) -> Result<bool, MailError> {
    let raw = crate::mail::mime::with_date_now(raw);
    client::transmit(&item.account_id, &raw, || later::handing_over(&item.id)).await?;
    match client::save_copy(&item.account_id, &raw).await {
        Err(e) if e.is_net() && later::keep_for_copy(&item.id, &raw) => {
            crate::bg::outbox_changed();
            Ok(true)
        }
        r => {
            later::finish(&item.id, true, None);
            Ok(r.unwrap_or(false))
        }
    }
}

/// After a message really went out: the message it answers is marked, and its recipients are remembered.
pub async fn after_sent(d: &Draft) {
    if let (Some(f), Some(u)) = (&d.reply_folder, d.reply_uid) {
        mark_answered(&d.account_id, f, u).await;
    }
    if prefs::load().suggest_recipients {
        let all: Vec<_> = d.to.iter().chain(&d.cc).chain(&d.bcc).cloned().collect();
        lists::record(&all);
    }
}

/// Undo, or Cancel in "Scheduled and snoozed": takes a waiting message back and makes it a draft again. Err says
/// why it can't be.
pub fn take_back(id: &str) -> Result<Draft, &'static str> {
    if pending_undo().is_some_and(|p| p.id == id) {
        set_pending_undo(None);
    }
    let gone = || t("That message is already being sent.");
    let item = later::items().ok().and_then(|v| v.into_iter().find(|i| i.id == id)).ok_or_else(gone)?;
    // A draft first: a message that can't be kept as one goes on waiting.
    let held = crate::data::draft_files::hold(id);
    if !drafts::save(&item.draft) {
        drafts::delete(id);
        return Err(t("This draft can't be saved right now. It goes on waiting."));
    }
    if later::cancel(id).is_none() {
        drafts::delete(id);
        return Err(gone());
    }
    drop(held);
    crate::events::emit(crate::events::Event::Later);
    crate::bg::outbox_changed();
    Ok(item.draft)
}

/// Sends a waiting message now instead of at its time.
pub fn send_now(id: &str) {
    if let Some(i) = later::items().ok().and_then(|v| v.into_iter().find(|i| i.id == id)) {
        accounts::ask_again(&i.account_id);
    }
    later::reschedule(id, now_ms());
    crate::events::emit(crate::events::Event::Later);
    crate::bg::outbox_changed();
}

/// Hides [headers] from the lists on this phone until [until]; a notification brings them back. Err says why not.
pub fn snooze(headers: &[MessageHeader], until: i64) -> Result<(), &'static str> {
    if headers.is_empty() {
        return Ok(());
    }
    if !later::snooze(headers, until) {
        return Err(t("This phone can't keep what you snooze right now, so nothing was snoozed."));
    }
    for h in headers {
        crate::bg::withdraw_message(h);
    }
    crate::events::emit(crate::events::Event::Later);
    for (a, f, _) in groups(headers) {
        crate::events::emit(crate::events::Event::List { account: a, folder: f });
    }
    Ok(())
}

// ------------------------------------------------------------------ filters on the server

/// What the server keeps: MailCtrl's rules, and scripts made elsewhere.
#[derive(Clone, Debug, Default)]
pub struct OnServer {
    pub filters: Filters,
    /// MailCtrl's rules are in use.
    pub active: bool,
    /// The other scripts, and whether each is in use (itself, or along with MailCtrl's rules).
    pub others: Vec<(String, bool)>,
    /// MailCtrl's script was changed by something else: it's among the others then.
    pub changed: bool,
    /// The Sieve extensions of the server.
    pub can: Vec<String>,
}

impl OnServer {
    /// Another script can stay in use next to MailCtrl's rules.
    pub fn both(&self) -> bool {
        self.can.iter().any(|c| c == "include")
    }
}

async fn sieve(account: &str) -> Result<(Account, Sieve), MailError> {
    let a = accounts::get(account).ok_or_else(MailError::no_account)?;
    let pw = accounts::password(&a).await?;
    let s = Sieve::connect(&a, &pw).await?;
    Ok((a, s))
}

async fn read_filters(s: &mut Sieve) -> Result<OnServer, MailError> {
    let mut out = OnServer { can: s.extensions(), ..Default::default() };
    let list = s.list().await?;
    if let Some((_, active)) = list.iter().find(|(n, _)| n == SCRIPT) {
        match Filters::read(&s.get(SCRIPT).await?) {
            Some(f) => {
                out.filters = f;
                out.active = *active;
                // Another script was put in use since: that one counts now.
                if !active || !list.iter().any(|(n, _)| *n == out.filters.also) {
                    out.filters.also.clear();
                }
            }
            None => out.changed = true,
        }
    } else {
        // Asked for by name: rules missing from a list that was cut short would be written over.
        match s.get(SCRIPT).await {
            Ok(x) if !x.is_empty() => return Err(MailError::cut()),
            Err(e) if e.is_net() => return Err(e),
            _ => {}
        }
    }
    let also = out.filters.also.clone();
    out.others = list.into_iter().filter(|(n, _)| n != SCRIPT || out.changed).map(|(n, on)| (n.clone(), on || (n == also && !also.is_empty()))).collect();
    Ok(out)
}

pub async fn filters(account: &str) -> Result<OnServer, MailError> {
    let (_, mut s) = sieve(account).await?;
    let r = read_filters(&mut s).await;
    s.logout().await;
    r
}

/// Keeps the rules on the server and puts them in use, instead of [before] (what they were when they were read). A
/// script of yours that was in use stays so, after the rules, when the server can do that.
pub async fn save_filters(account: &str, before: &Filters, f: Filters) -> Result<(), MailError> {
    let (a, mut s) = sieve(account).await?;
    let r = async {
        let now = read_filters(&mut s).await?;
        if now.changed || now.filters.rules != before.rules || now.filters.away != before.away {
            return Err(MailError::other(t("The filters were changed somewhere else in the meantime. Here they are as they are now.")));
        }
        write_filters(&mut s, &a, &now, f).await
    }
    .await;
    s.logout().await;
    r
}

async fn write_filters(s: &mut Sieve, a: &Account, now: &OnServer, mut f: Filters) -> Result<(), MailError> {
    f.mine = std::iter::once(a.email.clone()).chain(a.identities.iter().map(|i| i.email.clone())).filter(|e| !e.is_empty()).collect();
    if !now.active {
        f.also = now.others.iter().find(|(_, on)| *on && now.both()).map(|(n, _)| n.clone()).unwrap_or_default();
    }
    if let Some(x) = f.needs().into_iter().find(|x| !now.can.iter().any(|c| c == x)) {
        return Err(MailError::other(crate::i18n::f("This server can't do this (it has no “{name}”).", &[("name", &x)])));
    }
    s.put(SCRIPT, &f.script()).await?;
    s.activate(SCRIPT).await
}

pub async fn filter_script(account: &str, name: &str) -> Result<String, MailError> {
    let (_, mut s) = sieve(account).await?;
    let r = s.get(name).await;
    s.logout().await;
    r
}

pub async fn save_filter_script(account: &str, name: &str, text: &str) -> Result<(), MailError> {
    let (_, mut s) = sieve(account).await?;
    let r = s.put(name, text).await;
    s.logout().await;
    r
}

/// Puts a script made elsewhere in or out of use: next to MailCtrl's rules when those are in use and the server can
/// do that, otherwise instead of them.
pub async fn use_filter_script(account: &str, name: &str, on: bool) -> Result<(), MailError> {
    let (a, mut s) = sieve(account).await?;
    let r = use_script(&mut s, &a, name, on).await;
    s.logout().await;
    r
}

async fn use_script(s: &mut Sieve, a: &Account, name: &str, on: bool) -> Result<(), MailError> {
    let now = read_filters(s).await?;
    if now.active && now.both() {
        let mut f = now.filters.clone();
        f.also = if on { name.into() } else { String::new() };
        return write_filters(s, a, &now, f).await;
    }
    s.activate(if on { name } else { "" }).await
}

pub async fn delete_filter_script(account: &str, name: &str) -> Result<(), MailError> {
    let (a, mut s) = sieve(account).await?;
    let r = async {
        if read_filters(&mut s).await?.others.iter().any(|(n, on)| n == name && *on) {
            use_script(&mut s, &a, name, false).await?;
        }
        s.delete(name).await
    }
    .await;
    s.logout().await;
    r
}
