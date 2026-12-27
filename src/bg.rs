// SPDX-License-Identifier: GPL-3.0-only
//! MailCtrl's own background work (Background.kt, IdleService.kt, LaterWork.kt, Notifier.kt,
//! UnifiedPush.kt), running while MailCtrl runs, also with the window closed (started at login with
//! --background):
//!
//! - new-mail checks every 15 minutes to 3 hours, as desktop notifications with Mark as read and Delete;
//! - instant with ntfy: MailCtrl listens to its own ntfy topic and checks at once on every message there
//!   (whatever the message says: a wake-up carries no mail);
//! - instant with an open connection: one IMAP IDLE connection per notifying account;
//! - messages sent later (and after the Undo seconds), and snoozed messages coming back.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use serde::{Deserialize, Serialize};

use crate::data::accounts::{self, Account};
use crate::data::prefs::{self, NotificationContent};
use crate::data::{cache, later, lock};
use crate::i18n::{f, plural, t};
use crate::mail::{MailError, MessageHeader, client, now_ms};
use crate::rt;

thread_local! {
    /// When what was done without a connection is tried again, and how long the wait before that was (ms).
    static CATCH_UP: Cell<(i64, i64)> = const { Cell::new((0, 0)) };
    static APP: RefCell<Option<adw::Application>> = const { RefCell::new(None) };
    static HOLD: RefCell<Option<gio::ApplicationHoldGuard>> = const { RefCell::new(None) };
    static CHECKING: Cell<bool> = const { Cell::new(false) };
    static PUSH_TASK: RefCell<Option<(String, rt::TaskGuard)>> = const { RefCell::new(None) };
    static IDLE_TASKS: RefCell<HashMap<String, (String, rt::TaskGuard)>> = RefCell::new(HashMap::new());
    static SENDING: RefCell<std::collections::HashSet<String>> = RefCell::new(Default::default());
}

// ------------------------------------------------------------------ state

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct NotifyState {
    /// Per account: the newest inbox message already seen, and the inbox's numbering.
    last_uid: HashMap<String, u32>,
    validity: HashMap<String, u32>,
    last_check: i64,
    last_push: i64,
    /// A random secret only MailCtrl's own notifications carry, so "open this message" can't come from elsewhere.
    link_secret: String,
}

fn state_path() -> std::path::PathBuf {
    crate::data::data_dir().join("notify_state.json")
}

fn load_state() -> NotifyState {
    let mut s: NotifyState = std::fs::read(state_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if s.link_secret.len() < 32 {
        use rand::RngCore;
        let mut b = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut b);
        s.link_secret = hex::encode(b);
        save_state(&s);
    }
    s
}

fn save_state(s: &NotifyState) {
    if let Ok(j) = serde_json::to_vec(s) {
        let _ = crate::data::secret::write_atomic(&state_path(), &j);
    }
}

pub fn last_check() -> i64 {
    load_state().last_check
}

pub fn last_push() -> i64 {
    load_state().last_push
}

/// Starts over: the next check only notes where each inbox is, so old mail isn't reported.
pub fn reset_notify_state() {
    let mut s = load_state();
    s.last_uid.clear();
    s.validity.clear();
    save_state(&s);
}

pub fn forget_account(id: &str) {
    let mut s = load_state();
    s.last_uid.remove(id);
    s.validity.remove(id);
    save_state(&s);
}

// ------------------------------------------------------------------ running

/// Whether MailCtrl has to keep running (and start at login): notifications, or messages waiting.
pub fn wanted() -> bool {
    let p = prefs::load();
    if !p.run_in_background {
        return false;
    }
    let notifying = p.notify_enabled && (p.notify_interval > 0 || p.push_enabled || p.idle) && accounts::all().iter().any(|a| a.notify);
    if crate::ntfyctrl::in_use() {
        // Handed over to NtfyCtrl, only IDLE and messages waiting need MailCtrl running.
        return (notifying && p.idle) || waiting();
    }
    notifying || waiting()
}

/// Messages to send later, or snoozed messages to bring back.
fn waiting() -> bool {
    later::all().is_ok_and(|v| !v.is_empty()) || !crate::data::pending::all().is_empty() || !later::snoozed().is_empty()
}

/// [update_hold], from any thread.
pub fn hold_changed() {
    glib::idle_add_once(update_hold);
}

/// The phone has a network.
pub fn online() -> bool {
    gio::NetworkMonitor::default().is_network_available()
}

pub fn update_hold() {
    let want = wanted();
    // A draft that couldn't be written is gone when MailCtrl ends.
    let hold = want || !crate::data::drafts::unsaved_ids().is_empty();
    APP.with(|a| {
        let Some(app) = a.borrow().clone() else { return };
        HOLD.with(|h| {
            let mut h = h.borrow_mut();
            if hold && h.is_none() {
                *h = Some(app.hold());
            } else if !hold {
                *h = None;
            }
        });
    });
    // Not known what you want, or which accounts there are: whatever starts MailCtrl stays as it is.
    if prefs::unreadable() || accounts::unreadable() {
        return;
    }
    if !prefs::load().run_in_background {
        // "Run in the background" off: nothing starts MailCtrl, and it ends with its window.
        crate::ntfyctrl::unregister();
        prefs::set_autostart(false);
    } else if crate::ntfyctrl::in_use() {
        // NtfyCtrl listens and keeps the time (and starts MailCtrl at login when it must run).
        prefs::set_autostart(false);
        crate::ntfyctrl::register(&registration(&prefs::load()));
    } else {
        crate::ntfyctrl::unregister();
        prefs::set_autostart(want);
    }
}

/// What NtfyCtrl does for MailCtrl: the push topic and the check interval.
fn registration(p: &prefs::Prefs) -> crate::ntfyctrl::Registration {
    let notifying = p.notify_enabled && accounts::all().iter().any(|a| a.notify);
    let push = if notifying && p.push_enabled { push_address().and_then(|a| crate::ntfyctrl::split_endpoint(&a)) } else { None };
    crate::ntfyctrl::Registration {
        name: "MailCtrl",
        enabled: notifying || waiting(),
        topics: push.into_iter().collect(),
        check_every_min: if notifying { p.notify_interval } else { 0 },
        // At login MailCtrl checked as soon as it had started.
        first_check_after_s: 20,
        push_min_gap_s: 0,
        extra_checks: vec![],
        // IMAP IDLE, sending later and snoozed messages run in MailCtrl itself.
        resident: (notifying && p.idle) || waiting(),
        background_args: vec!["--background".into()],
        categories: vec![],
        settings_action: String::new(),
    }
}

/// NtfyCtrl woke MailCtrl: a push on its topic (a wake-up call, as from its own stream) or a due check.
pub fn on_wake(trigger: crate::ntfyctrl::Trigger, work: crate::ntfyctrl::Work) {
    let push = matches!(trigger, crate::ntfyctrl::Trigger::Push { .. });
    if push {
        let p = prefs::load();
        if !(p.push_enabled && p.notify_enabled) {
            return;
        }
        let mut s = load_state();
        s.last_push = now_ms();
        save_state(&s);
    }
    check_now_then(push, move || work.finish());
}

pub fn start(app: &adw::Application) {
    APP.with(|a| a.replace(Some(app.clone())));
    for (name, f) in [("open-message", 0u8), ("mark-read", 1), ("delete", 2)] {
        let act = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        act.connect_activate(move |_, v| {
            let Some(s) = v.and_then(|v| v.str().map(String::from)) else { return };
            notification_action(f, &s);
        });
        app.add_action(&act);
    }
    let app2 = app.clone();
    if let Some(mon) = Some(gio::NetworkMonitor::default()) {
        // A connection made over one network hangs once the phone moves to another: closed at once.
        mon.connect_network_changed(move |_, _| {
            client::close_all();
            restart_idle();
            CATCH_UP.set((0, 0));
            later::try_now();
            outbox_changed();
            let _ = &app2;
        });
    }
    update_hold();
    glib::timeout_add_seconds_local(15, || {
        tick();
        glib::ControlFlow::Continue
    });
    glib::timeout_add_local_once(Duration::from_secs(2), || {
        tick();
        notify_lost();
    });
}

pub fn settings_changed() {
    crate::events::emit(crate::events::Event::Settings);
    glib::idle_add_once(|| {
        update_hold();
        sync_push();
        sync_idle();
    });
}

pub fn accounts_changed() {
    crate::events::emit(crate::events::Event::Accounts);
    glib::idle_add_once(|| {
        update_hold();
        sync_idle();
    });
}

pub fn outbox_changed() {
    glib::idle_add_once(|| {
        update_hold();
        tick();
    });
}

fn tick() {
    let p = prefs::load();
    if p.notify_enabled && p.notify_interval > 0 && !crate::ntfyctrl::in_use() {
        let last = load_state().last_check;
        if now_ms() - last >= p.notify_interval as i64 * 60_000 - 10_000 {
            check_now(false);
        }
    }
    send_due();
    catch_up();
    wake_snoozed();
    sync_push();
    sync_idle();
}

/// Does on the servers what was done here without a connection; tried again after a minute at first, then less often.
fn catch_up() {
    thread_local! {
        static BUSY: Cell<bool> = const { Cell::new(false) };
    }
    let (at, wait) = CATCH_UP.get();
    let accounts: std::collections::BTreeSet<String> = crate::data::pending::all().into_iter().map(|c| c.account).collect();
    if accounts.is_empty() {
        CATCH_UP.set((0, 0));
        return;
    }
    if now_ms() < at || !gio::NetworkMonitor::default().is_network_available() || BUSY.replace(true) {
        return;
    }
    CATCH_UP.set((now_ms() + (wait * 2).clamp(60_000, 900_000), (wait * 2).clamp(60_000, 900_000)));
    rt::spawn_local(async move {
        rt::run(async move {
            if !blocked().await {
                for a in accounts {
                    let _ = crate::actions::catch_up(&a).await;
                    for f in cache::to_start_over(&a) {
                        let _ = crate::actions::refresh(&a, &f).await;
                    }
                }
            }
        })
        .await;
        BUSY.set(false);
        update_hold();
    });
}

/// Background work can't read the passwords right now: they're sealed with the app lock and MailCtrl is locked.
async fn blocked() -> bool {
    lock::enabled() && !lock::is_open() && accounts::any_sealed().await
}

// ------------------------------------------------------------------ checks

/// Checks every account that notifies, now (periodic, after a wake-up, or "Check now").
pub fn check_now(push: bool) {
    check_now_then(push, || {});
}

/// `check_now`, then `done` (also when there was nothing to check).
fn check_now_then(push: bool, done: impl FnOnce() + 'static) {
    if CHECKING.with(|c| c.replace(true)) {
        done();
        return;
    }
    let p = prefs::load();
    if !p.notify_enabled {
        CHECKING.with(|c| c.set(false));
        done();
        return;
    }
    let content = p.notification_content_for(lock::enabled());
    let keep = p.keep_messages;
    rt::spawn_local(async move {
        let results = rt::run(async move {
            if blocked().await {
                return vec![];
            }
            // A wake-up usually arrives the moment the mail does; give the server a moment to file it.
            if push {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let mut st = load_state();
            let mut out = vec![];
            for a in accounts::all().into_iter().filter(|a| a.notify && !a.needs_password) {
                let last = st.last_uid.get(&a.id).copied().unwrap_or(0);
                let validity = st.validity.get(&a.id).copied().unwrap_or(0);
                match client::check_inbox(&a.id, last, validity).await {
                    Ok(r) => {
                        st.last_uid.insert(a.id.clone(), r.last_uid);
                        st.validity.insert(a.id.clone(), r.uid_validity);
                        if !r.fresh.is_empty() {
                            // The inbox list shows them too, the next time it's opened.
                            cache::put_older(&r.fresh);
                            if keep {
                                let (id, fr) = (a.id.clone(), r.fresh.clone());
                                tokio::spawn(async move { client::prefetch(&id, "INBOX", fr).await });
                            }
                            out.push((a.clone(), r.fresh));
                        }
                    }
                    Err(_) => {
                        // One account failing doesn't stop the others; the next check tries again.
                    }
                }
            }
            st.last_check = now_ms();
            save_state(&st);
            out
        })
        .await;
        let many = accounts::all().len() > 1;
        for (a, fresh) in results {
            notify_new(&a, &fresh, content, many);
        }
        CHECKING.with(|c| c.set(false));
        crate::events::emit(crate::events::Event::Push);
        done();
    });
}

// ------------------------------------------------------------------ notifications

fn send(id: &str, n: &crate::ntfyctrl::Note) {
    APP.with(|a| {
        let app_now = a.borrow().clone();
        if let Some(app) = app_now.as_ref() {
            crate::ntfyctrl::send(app, Some(id), n);
        }
    });
}

fn withdraw(id: &str) {
    APP.with(|a| {
        let app_now = a.borrow().clone();
        if let Some(app) = app_now.as_ref() {
            crate::ntfyctrl::withdraw(app, id);
        }
    });
}

fn note_id(h: &MessageHeader) -> String {
    format!("mail:{}", crate::data::accounts::java_hash(&h.key()))
}

fn target(h: &MessageHeader) -> glib::Variant {
    let s = load_state();
    format!("{}\n{}\n{}\n{}", h.account_id, h.folder, h.uid, s.link_secret).to_variant()
}

pub fn withdraw_message(h: &MessageHeader) {
    withdraw(&note_id(h));
}

fn notify_new(a: &Account, fresh: &[MessageHeader], content: NotificationContent, many: bool) {
    for h in fresh {
        let sender = h.from.as_ref().map(|x| x.display()).unwrap_or_else(|| t("Unknown sender").into());
        let subject = if h.subject.trim().is_empty() { t("(no subject)").to_string() } else { h.subject.clone() };
        let (title, body) = match content {
            NotificationContent::SenderAndSubject => (sender, Some(subject)),
            NotificationContent::SenderOnly => (sender, Some(t("New mail").to_string())),
            NotificationContent::Nothing => (t("New mail").to_string(), None),
        };
        let mut n = crate::ntfyctrl::Note::new(&title);
        let body = match (body, many && content != NotificationContent::Nothing) {
            (Some(b), true) => Some(format!("{b}\n{}", a.title())),
            (b, _) => b,
        };
        if let Some(b) = body {
            n.set_body(Some(&b));
        }
        n.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
        n.set_category(Some("email.arrived"));
        n.set_default_action_and_target_value("app.open-message", Some(&target(h)));
        n.add_button_with_target_value(t("Mark as read"), "app.mark-read", Some(&target(h)));
        n.add_button_with_target_value(t("Delete"), "app.delete", Some(&target(h)));
        send(&note_id(h), &n);
    }
}

/// A message couldn't be sent: shown so it isn't lost silently while you're elsewhere.
pub fn notify_send_failed(a: &Account, subject: &str, reason: &str) {
    let (a, subject, reason) = (a.clone(), subject.to_string(), reason.to_string());
    glib::idle_add_once(move || {
        let s = if subject.trim().is_empty() { t("(no subject)").to_string() } else { subject };
        let mut n = crate::ntfyctrl::Note::new(&f("Not sent: {subject}", &[("subject", &s)]));
        n.set_body(Some(&format!("{reason}\n{}", a.title())));
        n.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
        n.set_default_action("app.show");
        send(&format!("problem:{}", a.id), &n);
    });
}

/// A mail server refused the password: said once, as nothing arrives any more. Not while the window shows it itself.
pub fn notify_refused(account: &str) {
    let id = account.to_string();
    glib::idle_add_once(move || {
        if crate::ui::window::Window::current().is_some_and(|w| w.widget().is_visible()) {
            return;
        }
        let Some(a) = accounts::get(&id) else { return };
        let mut n = crate::ntfyctrl::Note::new(&f("Can't sign in to {a0}", &[("a0", &a.title())]));
        n.set_body(Some(t("The mail server refused the password, so new mail isn't announced. Open MailCtrl to type it again.")));
        n.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
        n.set_default_action("app.show");
        send(&format!("refused:{id}"), &n);
    });
}

/// Messages to send later went with the key this phone's keyring lost: said once, as they won't go out.
pub fn notify_lost() {
    // (Without the key it isn't known yet.)
    if crate::data::secret::data_key().is_none() {
        return;
    }
    let count = crate::data::unopened::news();
    if count == 0 {
        return;
    }
    let mut n = crate::ntfyctrl::Note::new(t("A message couldn't be sent"));
    n.set_body(Some(&lost_messages(count)));
    n.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
    n.set_default_action("app.show");
    send("problem:lost", &n);
}

pub fn lost_messages(count: usize) -> String {
    plural(count as i64, "{n} message to send later can't be opened any more and isn't sent: this phone's keyring lost the key for it. It's kept as it is.", "{n} messages to send later can't be opened any more and aren't sent: this phone's keyring lost the key for them. They're kept as they are.", &[])
}

fn notify_snoozed_back(a: &Account, h: &MessageHeader, content: NotificationContent, many: bool) {
    let label = t("Snoozed message is back").to_string();
    let sender = h.from.as_ref().map(|x| x.display()).unwrap_or_else(|| t("Unknown sender").into());
    let subject = if h.subject.trim().is_empty() { t("(no subject)").to_string() } else { h.subject.clone() };
    let (title, body) = match content {
        NotificationContent::SenderAndSubject => (sender, format!("{subject}\n{}{label}", if many { format!("{} · ", a.title()) } else { String::new() })),
        NotificationContent::SenderOnly => (sender, label),
        NotificationContent::Nothing => (label, String::new()),
    };
    let mut n = crate::ntfyctrl::Note::new(&title);
    if !body.is_empty() {
        n.set_body(Some(&body));
    }
    n.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
    n.set_default_action_and_target_value("app.open-message", Some(&target(h)));
    send(&note_id(h), &n);
}

/// "Open", "Mark as read" or "Delete" from a notification. Only MailCtrl's own notifications carry the secret.
fn notification_action(kind: u8, s: &str) {
    let parts: Vec<&str> = s.split('\n').collect();
    if parts.len() != 4 {
        return;
    }
    let secret = load_state().link_secret;
    let given = parts[3];
    let ok = given.len() == secret.len() && given.bytes().zip(secret.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
    let Ok(uid) = parts[2].parse::<u32>() else { return };
    let (account, folder) = (parts[0].to_string(), parts[1].to_string());
    let h = cache::header(&account, &folder, uid).unwrap_or(MessageHeader {
        account_id: account.clone(),
        folder: folder.clone(),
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
    withdraw_message(&h);
    match kind {
        0 => {
            // Anything not from MailCtrl's own notifications just opens the inbox.
            APP.with(|a| {
                let app_now = a.borrow().clone();
                if let Some(app) = app_now {
                    crate::activate(&app, true, if ok { Some(crate::Pending::Open(account, folder, uid)) } else { Some(crate::Pending::Inbox) });
                }
            });
        }
        1 | 2 if ok => {
            // Kept running while the server is asked (a process NtfyCtrl started for the tap ends soon).
            let hold = APP.with(|a| a.borrow().as_ref().map(|app| app.hold()));
            rt::spawn_local(async move {
                let _hold = hold;
                let _ = rt::run(async move {
                    if blocked().await {
                        return Ok(());
                    }
                    if kind == 1 { crate::actions::set_seen(vec![h], true).await } else { crate::actions::delete(vec![h]).await.map(|left| crate::actions::came_back(left.len())) }
                })
                .await;
            });
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ later and snooze

/// Sends the waiting messages whose time has come.
fn send_due() {
    if accounts::unreadable() {
        return;
    }
    let Ok(items) = later::settled() else { return };
    let now = now_ms();
    for item in items.into_iter().filter(|i| i.send_at <= now && i.error.is_none()) {
        if SENDING.with(|s| !s.borrow_mut().insert(item.id.clone())) {
            continue;
        }
        let id = item.id.clone();
        rt::spawn_local(async move {
            let id2 = id.clone();
            let failed = rt::run(async move { send_one(&id2).await }).await;
            if crate::actions::pending_undo().is_some_and(|p| p.id == id) {
                crate::actions::set_pending_undo(None);
            }
            SENDING.with(|s| s.borrow_mut().remove(&id));
            if let Some((a, subject, reason)) = failed {
                notify_send_failed(&a, &subject, &reason);
            }
            crate::events::emit(crate::events::Event::Later);
            update_hold();
        });
    }
}

/// Sends one waiting message; returns what to tell you when it failed.
pub(crate) async fn send_one(id: &str) -> Option<(Account, String, String)> {
    if accounts::unreadable() {
        // Nothing is wrong with the message: it stays as it is, and goes when the accounts can be read again.
        return None;
    }
    let (item, raw) = later::begin(id)?;
    if item.copy {
        // Sent already: only its copy is missing. Quietly, whatever comes of it.
        match raw {
            Some(raw) if !blocked().await => match client::save_copy_late(&item.account_id, &raw).await {
                Err(_) => {
                    later::keep_for_copy(id, &raw);
                }
                Ok(_) => {
                    later::finish(id, true, None);
                }
            },
            Some(raw) => {
                later::keep_for_copy(id, &raw);
            }
            None => {
                later::finish(id, true, None);
            }
        }
        return None;
    }
    if item.handed && item.error.is_none() {
        // MailCtrl ended (or the phone went off) while the server was taking it.
        let reason = t("MailCtrl was stopped while this was being sent, so it may already have arrived. MailCtrl can't tell, and doesn't send it again by itself. If you do, it may arrive twice.").to_string();
        later::finish(id, false, Some(reason.clone()));
        return accounts::get(&item.account_id).map(|a| (a, item.draft.subject.clone(), reason));
    }
    // A message that failed before waits for "Send now" (which clears the note).
    if item.error.is_some() {
        later::finish(id, false, item.error.clone());
        return None;
    }
    let account = accounts::get(&item.account_id);
    let mut retry = false;
    let reason: String = match (&account, &raw) {
        (None, _) => MailError::no_account().message(),
        (_, None) => t("This message can't be read on this phone any more. It's left where it is; cancel it here to remove it.").into(),
        _ if blocked().await => t("Waiting until you unlock MailCtrl: the password is sealed with the app PIN.").into(),
        (Some(_), Some(raw)) => match crate::actions::transmit(&item, raw).await {
            Ok(_) => {
                crate::data::draft_files::tidy();
                crate::actions::after_sent(&item.draft).await;
                return None;
            }
            Err(MailError::Locked) => t("Waiting until you unlock MailCtrl: the password is sealed with the app PIN.").into(),
            // The keyring said nothing: nothing was sent, and it's asked again.
            Err(MailError::Keyring) => {
                retry = true;
                String::new()
            }
            // Only when it can't have been handed over is another try certain not to send it twice.
            Err(e) if e.never_connected() && later::wait(id, online()) => return None,
            Err(e) => e.message(),
        },
    };
    if retry {
        // Tried again a minute later, by itself.
        later::finish(id, false, None);
        later::reschedule(id, now_ms() + 60_000);
        return None;
    }
    if !later::finish(id, false, Some(reason.clone())) {
        // Not noted, so it's tried again.
        return None;
    }
    account.map(|a| (a, item.draft.subject.clone(), reason))
}

/// Messages that waited while the passwords were sealed go out once MailCtrl is unlocked.
pub fn unlocked() {
    crate::data::drafts::retry();
    let locked = t("Waiting until you unlock MailCtrl: the password is sealed with the app PIN.");
    let now = now_ms();
    for i in later::items().unwrap_or_default() {
        if i.send_at <= now && i.error.as_deref() == Some(locked) {
            later::reschedule(&i.id, now);
        }
    }
    tick();
}

/// Shows the snoozed messages whose time has come again, and notifies about them.
fn wake_snoozed() {
    if accounts::unreadable() {
        return;
    }
    let due = later::take_due(now_ms());
    if due.is_empty() {
        return;
    }
    let p = prefs::load();
    let all = accounts::all();
    for z in &due {
        crate::events::emit(crate::events::Event::List { account: z.account_id.clone(), folder: z.folder.clone() });
        if !p.notify_enabled {
            continue;
        }
        let Some(a) = all.iter().find(|a| a.id == z.account_id) else { continue };
        // Deleted or moved meanwhile: nothing to bring back.
        let Some(h) = cache::header(&z.account_id, &z.folder, z.uid) else { continue };
        notify_snoozed_back(a, &h, p.notification_content_for(lock::enabled()), all.len() > 1);
    }
    crate::events::emit(crate::events::Event::Later);
    update_hold();
}

// ------------------------------------------------------------------ ntfy

/// The push address (treat it like a password): the ntfy server and MailCtrl's secret topic.
pub fn push_address() -> Option<String> {
    let p = prefs::load();
    (!p.ntfy_server.trim().is_empty() && !p.ntfy_topic.is_empty()).then(|| format!("{}/{}", p.ntfy_server.trim().trim_end_matches('/'), p.ntfy_topic))
}

pub fn new_topic() -> String {
    use rand::Rng;
    let chars: Vec<char> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".chars().collect();
    let mut r = rand::thread_rng();
    format!("up{}", (0..22).map(|_| chars[r.gen_range(0..chars.len())]).collect::<String>())
}

#[derive(Clone, Debug, PartialEq)]
pub enum PushStatus {
    Off,
    Connecting,
    Connected,
    Failed(String),
}

static PUSH_STATUS: Mutex<Option<PushStatus>> = Mutex::new(None);

pub fn push_status() -> PushStatus {
    if crate::ntfyctrl::in_use() {
        // NtfyCtrl holds the stream: its state, in the same words.
        let p = prefs::load();
        let Some((server, topic)) = push_address().and_then(|a| crate::ntfyctrl::split_endpoint(&a)).filter(|_| p.push_enabled && p.notify_enabled) else { return PushStatus::Off };
        return match crate::ntfyctrl::stream_state(&server, &topic).as_deref() {
            Some("connected") => PushStatus::Connected,
            Some("waiting") | Some("failed") => PushStatus::Failed(t("Couldn't reach the push address. Is your ntfy server reachable from this phone?").into()),
            _ => PushStatus::Connecting,
        };
    }
    PUSH_STATUS.lock().unwrap().clone().unwrap_or(PushStatus::Off)
}

fn set_push_status(s: PushStatus) {
    *PUSH_STATUS.lock().unwrap() = Some(s);
    crate::events::emit(crate::events::Event::Push);
}

fn sync_push() {
    let p = prefs::load();
    let want = if p.push_enabled && p.notify_enabled && !crate::ntfyctrl::in_use() { push_address() } else { None };
    let current = PUSH_TASK.with(|t| t.borrow().as_ref().map(|(a, _)| a.clone()));
    if want == current {
        return;
    }
    PUSH_TASK.with(|t| t.replace(None));
    let Some(addr) = want else {
        set_push_status(PushStatus::Off);
        return;
    };
    set_push_status(PushStatus::Connecting);
    let (tx, rx) = async_channel::unbounded::<Result<bool, String>>();
    let url = format!("{addr}/json");
    let handle = rt::rt().spawn(async move {
        let mut wait = 5u64;
        loop {
            let tx2 = tx.clone();
            let tx3 = tx.clone();
            let r = crate::http::stream_lines(
                &url,
                Duration::from_secs(120),
                move |line| {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                        // Only "message" events wake the check; keepalives and "open" don't.
                        if v.get("event").and_then(|e| e.as_str()) == Some("message") {
                            let _ = tx2.try_send(Ok(true));
                        }
                    }
                    true
                },
                move || {
                    let _ = tx3.try_send(Ok(false));
                },
            )
            .await;
            match r {
                Ok(s) if (200..300).contains(&s) => wait = 5,
                Ok(s) => {
                    let _ = tx.send(Err(format!("HTTP {s}"))).await;
                }
                Err(_) => {
                    let _ = tx.send(Err(t("Couldn't reach the push address. Is your ntfy server reachable from this phone?").into())).await;
                }
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
            wait = (wait * 2).min(300);
        }
    });
    PUSH_TASK.with(|t| t.replace(Some((addr, rt::TaskGuard::from_handle(handle)))));
    rt::spawn_local(async move {
        while let Ok(m) = rx.recv().await {
            match m {
                Ok(false) => set_push_status(PushStatus::Connected),
                Ok(true) => {
                    set_push_status(PushStatus::Connected);
                    let mut s = load_state();
                    s.last_push = now_ms();
                    save_state(&s);
                    check_now(true);
                }
                Err(e) => set_push_status(PushStatus::Failed(e)),
            }
        }
    });
}

#[derive(Debug, PartialEq)]
pub enum TestPush {
    Sent,
    Failed,
    /// The address answered with another one. It isn't followed: that could lead anywhere.
    SentOn(String),
}

/// Posts to the push address, like your mail watcher will.
pub async fn test_push() -> TestPush {
    let Some(addr) = push_address() else { return TestPush::Failed };
    rt::run(async move { post_wake(&addr).await }).await
}

async fn post_wake(addr: &str) -> TestPush {
    match crate::http::fetch("POST", addr, &[("Content-Type", "text/plain")], b"wake", 64 * 1024, 0).await {
        Ok(r) if (200..300).contains(&r.status) => TestPush::Sent,
        Ok(r) if (300..400).contains(&r.status) => match r.header("location") {
            // (A path alone is on the same server.)
            Some(to) => crate::http::host(to).or_else(|| crate::http::host(addr)).map_or(TestPush::Failed, TestPush::SentOn),
            None => TestPush::Failed,
        },
        _ => TestPush::Failed,
    }
}

#[cfg(test)]
#[test]
fn a_test_wake_up_goes_nowhere_else() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let asked = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let a2 = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut b = vec![0u8; 4096];
                let n = s.read(&mut b).await.unwrap_or(0);
                let path = String::from_utf8_lossy(&b[..n]).split(' ').nth(1).unwrap_or("").to_string();
                a2.lock().unwrap().push(path.clone());
                let head = match path.as_str() {
                    "/up" => "200 OK".to_string(),
                    "/away" => format!("307 Moved\r\nLocation: http://localhost:{port}/up"),
                    "/path" => "302 Moved\r\nLocation: /up".to_string(),
                    "/lost" => "302 Moved".to_string(),
                    _ => "404 Not Found".to_string(),
                };
                let _ = s.write_all(format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await;
            }
        });
        let at = |p: &str| format!("http://127.0.0.1:{port}{p}");
        assert_eq!(post_wake(&at("/up")).await, TestPush::Sent);
        assert_eq!(post_wake(&at("/away")).await, TestPush::SentOn("localhost".into()));
        assert_eq!(post_wake(&at("/path")).await, TestPush::SentOn("127.0.0.1".into()));
        assert_eq!(post_wake(&at("/lost")).await, TestPush::Failed);
        assert_eq!(post_wake(&at("/none")).await, TestPush::Failed);
        assert_eq!(*asked.lock().unwrap(), ["/up", "/away", "/path", "/lost", "/none"], "one request each");
    });
}

// ------------------------------------------------------------------ IMAP IDLE

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleState {
    Connecting,
    Waiting,
    Unsupported,
    Refused,
    Retrying,
}

static IDLE_STATES: Mutex<Option<HashMap<String, IdleState>>> = Mutex::new(None);

pub fn idle_state(account: &str) -> Option<IdleState> {
    IDLE_STATES.lock().unwrap().as_ref().and_then(|m| m.get(account).copied())
}

fn set_idle(account: &str, s: Option<IdleState>) {
    let mut g = IDLE_STATES.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    match s {
        Some(s) => {
            m.insert(account.to_string(), s);
        }
        None => {
            m.remove(account);
        }
    }
    drop(g);
    crate::events::emit(crate::events::Event::Push);
}

fn idle_signature(a: &Account) -> String {
    format!("{:?}|{:?}|{}|{}", a.imap, a.trusted_certs, a.needs_password, a.password_no)
}

fn sync_idle() {
    let p = prefs::load();
    let wanted: HashMap<String, String> = if p.notify_enabled && p.idle {
        accounts::all().into_iter().filter(|a| a.notify).map(|a| (a.id.clone(), idle_signature(&a))).collect()
    } else {
        HashMap::new()
    };
    IDLE_TASKS.with(|t| {
        let mut t = t.borrow_mut();
        let gone: Vec<String> = t.iter().filter(|(id, (sig, _))| wanted.get(*id) != Some(sig)).map(|(id, _)| id.clone()).collect();
        for id in gone {
            t.remove(&id);
            set_idle(&id, None);
        }
        for (id, sig) in wanted {
            if t.contains_key(&id) {
                continue;
            }
            let (tx, rx) = async_channel::unbounded::<()>();
            let id2 = id.clone();
            let h = rt::rt().spawn(idle_loop(id2, tx));
            rt::spawn_local(async move {
                while rx.recv().await.is_ok() {
                    check_now(false);
                }
            });
            t.insert(id, (sig, rt::TaskGuard::from_handle(h)));
        }
    });
}

/// The window opens: a password that was refused goes out once more, also for the open connections that had ended with it.
pub fn ask_refused_again() {
    crate::refused::start_anew();
    IDLE_TASKS.with(|t| t.borrow_mut().retain(|id, _| idle_state(id) != Some(IdleState::Refused)));
    for a in accounts::all() {
        withdraw(&format!("refused:{}", a.id));
    }
    glib::idle_add_once(sync_idle);
}

/// Every connection is made again (the network changed).
fn restart_idle() {
    IDLE_TASKS.with(|t| t.borrow_mut().clear());
    sync_idle();
}

/// One account's open connection: waits for the server to say that mail arrived, and asks for a check.
pub(crate) async fn idle_loop(id: String, wake: async_channel::Sender<()>) {
    const FIRST: u64 = 15;
    let mut backoff = FIRST;
    loop {
        if blocked().await {
            set_idle(&id, Some(IdleState::Retrying));
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        set_idle(&id, Some(IdleState::Connecting));
        let mut imap = match client::open_idle(&id).await {
            Ok(i) => i,
            Err(MailError::Auth(_) | MailError::Refused(_) | MailError::PasswordNeeded) => {
                set_idle(&id, Some(IdleState::Refused));
                return;
            }
            Err(e) => {
                set_idle(&id, Some(IdleState::Retrying));
                tokio::time::sleep(Duration::from_secs(if e == MailError::Locked { 60 } else { backoff })).await;
                backoff = (backoff * 2).min(900);
                continue;
            }
        };
        if !imap.has("IDLE") {
            imap.logout().await;
            set_idle(&id, Some(IdleState::Unsupported));
            return;
        }
        backoff = FIRST;
        set_idle(&id, Some(IdleState::Waiting));
        let _ = wake.send(()).await;
        'conn: loop {
            let Ok(tag) = imap.idle_start().await else { break };
            // A sign of life every ten minutes, so the connection isn't dropped.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
            loop {
                // Also what came in between two rounds, with the answers to DONE, NOOP and IDLE.
                if imap.take_arrived() {
                    let _ = wake.send(()).await;
                }
                match tokio::time::timeout_at(deadline, imap.idle_wait()).await {
                    Err(_) => break,
                    Ok(Err(_)) => break 'conn,
                    Ok(Ok(())) => {}
                }
            }
            if imap.idle_done(&tag).await.is_err() || imap.noop().await.is_err() {
                break;
            }
        }
        set_idle(&id, Some(IdleState::Retrying));
        tokio::time::sleep(Duration::from_secs(backoff)).await;
    }
}
