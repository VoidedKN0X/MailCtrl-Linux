// SPDX-License-Identifier: GPL-3.0-only
//! Notifications (NotificationsScreen.kt): background checks, instant with ntfy, instant with an open
//! connection (IMAP IDLE), and which accounts notify.

use adw::prelude::*;
use gtk::glib;

use crate::bg::{self, IdleState, PushStatus};
use crate::data::{accounts, prefs};
use crate::events::Event;
use crate::i18n::{f, plural, t};
use crate::ui::widgets::*;
use crate::ui::window::Window;
use crate::ui::you::sub_page;

pub fn summary() -> String {
    let p = prefs::load();
    if !p.notify_enabled {
        return t("Off").into();
    }
    let parts: Vec<String> = [
        (p.notify_interval > 0).then(|| interval_label(p.notify_interval)),
        (p.push_enabled && bg::push_address().is_some()).then(|| t("instant with ntfy").to_string()),
        p.idle.then(|| t("open connection").to_string()),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() { t("On").into() } else { parts.join(" · ") }
}

fn interval_label(m: u32) -> String {
    if m == 0 {
        t("Never (only when woken by ntfy)").into()
    } else if m < 60 {
        f("{n} minutes", &[("n", &m)])
    } else {
        plural((m / 60) as i64, "{n} hour", "{n} hours", &[])
    }
}

pub fn page(win: &Window) -> adw::NavigationPage {
    let col = column();
    build(win, &col);
    let page = sub_page(t("Notifications"), &scrolled(&col));
    let (w, c) = (win.clone(), col.clone());
    crate::events::listen_while(&page, move |p, e| {
        if matches!(e, Event::Push | Event::Accounts) && p.is_mapped() && c.focus_child().is_none() {
            clear(&c);
            build(&w, &c);
        }
    });
    page
}

fn rebuild(win: &Window, col: &gtk::Box) {
    let (w, c) = (win.clone(), col.clone());
    glib::idle_add_local_once(move || {
        clear(&c);
        build(&w, &c);
    });
}

fn build(win: &Window, col: &gtk::Box) {
    let p = prefs::load();
    let g = group(None, Some(t("MailCtrl checks your inboxes itself, now and then, and tells you about new mail. Nothing goes through Google or any other push service.")));
    let (w, c) = (win.clone(), col.clone());
    g.add(&switch_row(t("Notifications"), Some(&summary()), Some("preferences-system-notifications-symbolic"), p.notify_enabled, move |on| {
        prefs::update(|p| p.notify_enabled = on);
        if on {
            // Starts over: the first check only notes where each inbox is, so old mail isn't reported.
            bg::reset_notify_state();
        }
        // Passwords are sealed with the PIN only while notifications are off.
        crate::rt::spawn_local(async move {
            crate::rt::run(async {
                let _one = crate::data::lock::SEALING.lock().await;
                crate::data::accounts::apply_sealing(crate::data::accounts::seal_policy()).await
            })
            .await;
        });
        rebuild(&w, &c);
    }));
    col.append(&g);
    // "Run in the background" (all background work: checks, IDLE, ntfy through NtfyCtrl, sending later).
    let g = group(None, Some(t("Off: MailCtrl stops when you close it and doesn't start when you log in. No new-mail notifications, and messages sent later or snoozed wait until you open MailCtrl again.")));
    let (w, c) = (win.clone(), col.clone());
    g.add(&switch_row(t("Run in the background"), Some(t("Keeps MailCtrl running after you close it, and starts it when you log in")), Some("mailctrl-schedule-symbolic"), p.run_in_background, move |on| {
        prefs::update(|p| p.run_in_background = on);
        rebuild(&w, &c);
    }));
    col.append(&g);
    if !p.notify_enabled {
        return;
    }
    let g = group(Some(t("How MailCtrl checks")), Some(t("With ntfy, whatever watches your mail (for example goimapnotify on your server) posts to MailCtrl's push address the moment mail arrives; MailCtrl then checks and notifies you. The README shows how.")));
    let (w, c) = (win.clone(), col.clone());
    g.add(&choice_row(t("Check every"), prefs::INTERVALS.iter().map(|m| (*m, interval_label(*m))).collect(), Some(p.notify_interval), Some("mailctrl-schedule-symbolic"), move |m| {
        prefs::update(|p| p.notify_interval = m);
        rebuild(&w, &c);
    }));
    let mut sub = vec![];
    let last = bg::last_check();
    if last > 0 {
        sub.push(f("last check {when}", &[("when", &crate::ui::fmt::relative(last))]));
    }
    let lp = bg::last_push();
    if lp > 0 && p.push_enabled {
        sub.push(f("last wake-up {when}", &[("when", &crate::ui::fmt::relative(lp))]));
    }
    let w = win.clone();
    g.add(&action_row(t("Check now"), Some(&sub.join(" · ")), Some("view-refresh-symbolic"), move || {
        w.toast(t("Checking…"));
        bg::check_now(false);
    }));
    // Instant with ntfy: MailCtrl listens to its own topic on your ntfy server.
    let status = bg::push_status();
    let push_sub = if !p.push_enabled {
        t("Your server wakes MailCtrl through ntfy when mail arrives").to_string()
    } else if p.ntfy_server.trim().is_empty() {
        t("Enter your ntfy server below (your own, or a public one such as https://ntfy.sh)").to_string()
    } else {
        match status {
            PushStatus::Failed(e) => f("ntfy temporarily unavailable: its server can't be reached. Your address stays the same, and background checks keep running. ({reason})", &[("reason", &e)]),
            PushStatus::Connecting | PushStatus::Off => t("Waiting for ntfy…").into(),
            PushStatus::Connected => t("On. Give your mail watcher the address below").into(),
        }
    };
    let (w, c) = (win.clone(), col.clone());
    g.add(&switch_row(t("Instant with ntfy"), Some(&push_sub), Some("mail-send-receive-symbolic"), p.push_enabled, move |on| {
        prefs::update(|p| {
            p.push_enabled = on;
            if on && p.ntfy_topic.is_empty() {
                p.ntfy_topic = bg::new_topic();
            }
        });
        rebuild(&w, &c);
    }));
    if p.push_enabled {
        let server = adw::EntryRow::builder().title(t("ntfy server")).text(&p.ntfy_server).show_apply_button(true).build();
        crate::ui::hint::fits(&server);
        said_as(&server, t("ntfy server (like https://ntfy.sh)"));
        let (w, c) = (win.clone(), col.clone());
        server.connect_apply(move |e| {
            let s = e.text().trim().trim_end_matches('/').to_string();
            if !s.starts_with("https://") && !s.starts_with("http://") {
                w.toast(t("That isn't a web address"));
                return;
            }
            prefs::update(|p| p.ntfy_server = s.clone());
            rebuild(&w, &c);
        });
        g.add(&server);
        g.add(&row(t("Its whole address, like https://ntfy.sh"), None, None));
        if let Some(addr) = bg::push_address() {
            let w = win.clone();
            let a2 = addr.clone();
            let r = action_row(t("Push address"), Some(&addr), Some("edit-copy-symbolic"), move || {
                copy(&a2);
                w.toast(t("Copied"));
            });
            r.add_css_class("property");
            g.add(&r);
            let w = win.clone();
            g.add(&action_row(t("Send a test wake-up"), Some(t("Posts to the push address, like your mail watcher will, so MailCtrl checks straight away")), Some("mail-send-symbolic"), move || {
                let w = w.clone();
                crate::rt::spawn_local(async move {
                    w.toast_long(&match bg::test_push().await {
                        bg::TestPush::Sent => t("Sent. “Last wake-up” updates when it arrives.").to_string(),
                        bg::TestPush::Failed => t("Couldn't reach the push address. Is your ntfy server reachable from this phone?").to_string(),
                        bg::TestPush::SentOn(host) => f("Not carried out: the push address sent this on to another address ({host}). Check the address of your ntfy server.", &[("host", &host)]),
                    });
                });
            }));
            let (w, c) = (win.clone(), col.clone());
            g.add(&action_row(t("New push address"), Some(t("The old address stops working: give your mail watcher the new one")), Some("view-refresh-symbolic"), move || {
                let (w2, c2) = (w.clone(), c.clone());
                confirm(w.widget(), t("New push address"), t("The old address stops working: give your mail watcher the new one"), t("OK"), false, move || {
                    prefs::update(|p| p.ntfy_topic = bg::new_topic());
                    rebuild(&w2, &c2);
                });
            }));
        }
    }
    // Instant with an open connection (IMAP IDLE).
    let (w, c) = (win.clone(), col.clone());
    g.add(&switch_row(t("Instant with an open connection"), Some(t("MailCtrl keeps a connection to each inbox open, and the mail server says so the moment mail arrives (IMAP IDLE). No ntfy needed. It uses more battery than the scheduled check.")), Some("network-transmit-receive-symbolic"), p.idle, move |on| {
        bg::ask_refused_again();
        prefs::update(|p| p.idle = on);
        rebuild(&w, &c);
    }));
    if p.idle {
        for a in accounts::all().into_iter().filter(|a| a.notify) {
            let state = match bg::idle_state(&a.id) {
                Some(IdleState::Waiting) => t("Connected: new mail is announced at once"),
                Some(IdleState::Connecting) => t("Signing in…"),
                Some(IdleState::Unsupported) => t("This server has no IMAP IDLE: checked on the schedule only"),
                Some(IdleState::Refused) => t("Sign-in refused. Check the account's password, then turn this off and on again."),
                Some(IdleState::Retrying) => t("No connection right now; trying again by itself"),
                None => t("Not running. Open MailCtrl so it can start."),
            };
            g.add(&row(&a.title(), Some(state), Some("network-server-symbolic")));
        }
    }
    col.append(&g);
    let g = group(Some(t("Accounts")), Some(t("Accounts that are off are never checked in the background.")));
    for a in accounts::all() {
        let id = a.id.clone();
        g.add(&switch_row(&a.title(), (a.email != a.title()).then_some(a.email.as_str()), Some("avatar-default-symbolic"), a.notify, move |on| {
            accounts::update(&id, |x| x.notify = on);
        }));
    }
    col.append(&g);
}
