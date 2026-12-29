// SPDX-License-Identifier: GPL-3.0-only
//! Settings (SettingsScreen in SettingsScreens.kt, BackupSection.kt): reading, writing, OpenPGP, message
//! lists, appearance, privacy and security with the app lock, and back up and restore.

use adw::prelude::*;
use gtk::{gio, glib};

use crate::data::prefs::{self, NotificationContent, RemoteContent, SwipeAction};
use crate::data::{accounts, backup, lists, lock};
use crate::i18n::{f, plural, t};
use crate::rt;
use crate::ui::backup_whole;
use crate::ui::widgets::*;
use crate::ui::window::Window;
use crate::ui::you::sub_page;

pub fn page(win: &Window) -> adw::NavigationPage {
    let col = column();
    build(win, &col);
    let page = sub_page(t("Settings"), &scrolled(&col));
    // Rebuilt when coming back from a PIN screen.
    let (w, c) = (win.clone(), col.clone());
    page.connect_showing(move |_| {
        clear(&c);
        build(&w, &c);
    });
    page
}

fn lock_timeout_label(s: i64) -> &'static str {
    match s {
        0 => t("As soon as you leave the app"),
        60 => t("After 1 minute away"),
        300 => t("After 5 minutes away"),
        900 => t("After 15 minutes away"),
        3600 => t("After 1 hour away"),
        _ => t("Only when the app restarts"),
    }
}

pub fn passphrase_label(s: i64) -> &'static str {
    match s {
        0 => t("Don't remember"),
        60 => t("1 minute"),
        300 => t("5 minutes"),
        900 => t("15 minutes"),
        3600 => t("1 hour"),
        _ => t("Until MailCtrl locks or closes"),
    }
}

fn swipe_label(s: SwipeAction) -> &'static str {
    match s {
        SwipeAction::None => t("Nothing"),
        SwipeAction::Archive => t("Archive"),
        SwipeAction::Delete => t("Delete"),
        SwipeAction::Read => t("Read or unread"),
        SwipeAction::Flag => t("Flag"),
    }
}

fn theme_name(k: &str) -> &'static str {
    match k {
        "light" => t("Light"),
        "dark" => t("Dark"),
        "black" => t("Pure black"),
        _ => t("Follow system"),
    }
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
    let all = accounts::all();

    // Reading
    let g = group(Some(t("Reading")), Some(t("Pictures loaded from the internet tell the sender when and where you opened a message. Pictures sent inside a message always show.")));
    g.add(&choice_row(t("Pictures from the internet"), vec![(RemoteContent::Ask, t("Blocked; load per message").to_string()), (RemoteContent::Always, t("Always load").to_string())], Some(p.remote_content), Some("image-x-generic-symbolic"), |v| {
        prefs::update(|p| p.remote_content = v);
    }));
    let senders = lists::picture_senders();
    let (w, c) = (win.clone(), col.clone());
    g.add(&nav_row(t("Senders whose pictures always load"), Some(&plural(senders.len() as i64, "{n} sender", "{n} senders", &[])), Some("avatar-default-symbolic"), move || picture_senders(&w, &c)));
    g.add(&switch_row(t("Dark messages"), Some(t("HTML messages are shown dark while MailCtrl is dark. A message's menu switches it back to its own colours.")), Some("mailctrl-contrast-symbolic"), p.dark_messages, |on| {
        prefs::update(|p| p.dark_messages = on);
    }));
    g.add(&switch_row(t("Mark as read when opened"), Some(t("Opening a message marks it read on the server too")), Some("mailctrl-mark-read-symbolic"), p.mark_read_on_open, |on| {
        prefs::update(|p| p.mark_read_on_open = on);
    }));
    g.add(&switch_row(t("Keep messages on this phone"), Some(t("New messages are downloaded with the list and saved encrypted, so they open without waiting. Off: messages are only kept in memory, and the saved ones are removed.")), Some("folder-download-symbolic"), p.keep_messages, |on| {
        // (Not when that couldn't be saved: turning it off deletes what is there.)
        if prefs::update(|p| p.keep_messages = on).keep_messages == on {
            crate::mail::store::set_enabled(on);
        }
    }));
    g.add(&switch_row(t("All inboxes"), Some(t("The Inbox tab can show every account's inbox together, newest first. Each account chooses whether it's in it")), Some("mailctrl-all-inbox-symbolic"), p.unified_inbox, |on| {
        prefs::update(|p| p.unified_inbox = on);
    }));
    if all.len() > 1 {
        let current = all.iter().find(|a| a.id == p.default_account).map(|a| a.id.clone()).unwrap_or_else(|| all[0].id.clone());
        g.add(&choice_row(t("Write from"), all.iter().map(|a| (a.id.clone(), a.email.clone())).collect(), Some(current), Some("mail-send-symbolic"), |id| {
            prefs::update(|p| p.default_account = id.clone());
        }));
    }
    col.append(&g);

    // Writing
    let g = group(Some(t("Writing")), Some(t("With Undo send, a message waits that long before it goes out, and a bar at the bottom lets you take it back. It's sent in the background when the time is up, also if you close MailCtrl meanwhile.")));
    let contacts = switch_row(t("Suggest from your contacts too"), Some(t("Reads names and addresses from this phone's address book while you write. Off, MailCtrl never reads your contacts.")), Some("system-users-symbolic"), p.suggest_contacts, |on| {
        prefs::update(|p| p.suggest_contacts = on);
        crate::data::addressbook::refresh();
    });
    contacts.set_sensitive(p.suggest_recipients);
    let c2 = contacts.clone();
    g.add(&switch_row(t("Suggest recipients"), Some(t("While you type, offers addresses you've sent mail to.")), Some("system-search-symbolic"), p.suggest_recipients, move |on| {
        prefs::update(|p| p.suggest_recipients = on);
        c2.set_sensitive(on);
    }));
    g.add(&contacts);
    g.add(&choice_row(
        t("Undo send"),
        prefs::UNDO_TIMES.iter().map(|n| (*n, if *n == 0 { t("Off: send at once").to_string() } else { plural(*n as i64, "{n} second", "{n} seconds", &[]) })).collect(),
        Some(p.undo_send),
        Some("edit-undo-symbolic"),
        |n| {
            prefs::update(|p| p.undo_send = n);
        },
    ));
    let mailed = lists::mailed().len();
    let (w, c) = (win.clone(), col.clone());
    g.add(&action_row(t("Forget remembered addresses"), Some(&plural(mailed as i64, "{n} address remembered, encrypted on the phone", "{n} addresses remembered, encrypted on the phone", &[])), Some("edit-clear-all-symbolic"), move || {
        let (w2, c2) = (w.clone(), c.clone());
        confirm(w.widget(), t("Forget every remembered address?"), t("Suggestions start over with the next message you send. Your mail isn't touched."), t("Forget"), true, move || {
            lists::clear_mailed();
            rebuild(&w2, &c2);
        });
    }));
    col.append(&g);

    // OpenPGP
    let g = group(Some(t("OpenPGP")), Some(t("Passphrases are only ever kept in memory, and forgotten when MailCtrl locks. Looking up a key asks the recipient's own mail domain for it, only when you tap Look up.")));
    let w = win.clone();
    g.add(&nav_row(t("OpenPGP keys"), Some(t("Your keys and your contacts' keys, to encrypt and sign mail")), Some("mailctrl-key-symbolic"), move || w.push(&crate::ui::pgp::keys_page(&w))));
    let w = win.clone();
    g.add(&nav_row(t("S/MIME certificates"), Some(t("Your certificate and your contacts' certificates")), Some("application-certificate-symbolic"), move || w.push(&crate::ui::smime::certs_page(&w))));
    g.add(&choice_row(t("Remember passphrase"), prefs::PASSPHRASE_TIMES.iter().map(|s| (*s, passphrase_label(*s).to_string())).collect(), Some(p.pgp_passphrase), Some("mailctrl-schedule-symbolic"), |s| {
        prefs::update(|p| p.pgp_passphrase = s);
        crate::crypto::service::forget();
    }));
    g.add(&switch_row(t("Encrypt the subject too"), Some(t("In an encrypted message the real subject travels inside the encryption; mail servers and the message list only see \"...\". Thunderbird, K-9 Mail and MailCtrl show the real subject once the message is decrypted.")), Some("format-text-bold-symbolic"), p.encrypt_subject, |on| {
        prefs::update(|p| p.encrypt_subject = on);
    }));
    g.add(&switch_row(t("Look up keys (WKD)"), Some(t("Offer “Look up” for a missing key. It asks the person's mail domain, and only when you tap it")), Some("web-browser-symbolic"), p.wkd_lookup, |on| {
        prefs::update(|p| p.wkd_lookup = on);
    }));
    col.append(&g);

    // Message lists
    let g = group(Some(t("Message lists")), Some(t("Archive and Delete show an Undo bar for a few seconds.")));
    g.add(&switch_row(t("Conversations"), Some(t("A message and its answers show as one row, with the number of messages. Tap it to see them all; swiping or selecting it does it to all of them.")), Some("mailctrl-forum-symbolic"), p.conversations, |on| {
        prefs::update(|p| p.conversations = on);
    }));
    let swipes: Vec<(SwipeAction, String)> = [SwipeAction::None, SwipeAction::Archive, SwipeAction::Delete, SwipeAction::Read, SwipeAction::Flag].iter().map(|s| (*s, swipe_label(*s).to_string())).collect();
    g.add(&choice_row(t("Swipe right"), swipes.clone(), Some(p.swipe_right), Some("go-next-symbolic"), |s| {
        prefs::update(|p| p.swipe_right = s);
    }));
    g.add(&choice_row(t("Swipe left"), swipes, Some(p.swipe_left), Some("go-previous-symbolic"), |s| {
        prefs::update(|p| p.swipe_left = s);
    }));
    g.add(&switch_row(t("Ask before deleting"), Some(t("When you delete an open message")), Some("user-trash-symbolic"), p.confirm_delete, |on| {
        prefs::update(|p| p.confirm_delete = on);
    }));
    col.append(&g);

    // Appearance
    let g = group(Some(t("Appearance")), None);
    g.add(&choice_row(t("Theme"), crate::theme::CHOICES.iter().map(|(k, _)| (k.to_string(), theme_name(k).to_string())).collect(), Some(p.theme.clone()), Some("weather-clear-night-symbolic"), |c| {
        prefs::update(|p| p.theme = c.clone());
        crate::theme::apply(&c);
    }));
    g.add(&switch_row(t("Colour from wallpaper"), Some(t("Use your wallpaper's colour as the accent instead of this app's own")), Some("applications-graphics-symbolic"), p.wallpaper_colour, |on| {
        let p = prefs::update(|p| p.wallpaper_colour = on);
        crate::theme::set_options(p.wallpaper_colour, p.reduce_transparency);
    }));
    g.add(&switch_row(t("Reduce transparency"), Some(t("Solid panels instead of glass, nothing blurred")), Some("view-dual-symbolic"), p.reduce_transparency, |on| {
        let p = prefs::update(|p| p.reduce_transparency = on);
        crate::theme::set_options(p.wallpaper_colour, p.reduce_transparency);
    }));
    col.append(&g);

    // Privacy and security
    let lock_on = lock::enabled();
    let footer = if lock_on && p.notify_enabled {
        t("Notifications are on, so background checks can sign in while MailCtrl is locked: passwords are then only encrypted in your keyring, as without the app lock. Turn off notifications to seal them with your PIN too. MailCtrl has no analytics or tracking.")
    } else {
        t("MailCtrl has no analytics or tracking. It only connects to your own mail servers, to other websites when a message's pictures are loaded, and to a contact's mail domain when you look up their key. With push through ntfy on, it also connects to the ntfy server you chose.")
    };
    let g = group(Some(t("Privacy and security")), Some(footer));
    let w = win.clone();
    g.add(&switch_row(t("App lock"), Some(t("Ask for an app PIN (and optionally your fingerprint) when opening MailCtrl. While locked, your drafts stay encrypted with the PIN.")), Some("system-lock-screen-symbolic"), lock_on, move |on| {
        if on {
            crate::ui::lock::enable(&w);
        } else {
            crate::ui::lock::disable(&w);
        }
    }));
    if lock_on {
        let w = win.clone();
        g.add(&nav_row(t("Change app PIN"), Some(&f("At least {n} digits, separate from your phone's PIN", &[("n", &lock::PIN_MIN)])), Some("dialog-password-symbolic"), move || crate::ui::lock::change(&w)));
        let fp = switch_row(t("Unlock with fingerprint"), Some(t("Your fingerprint, checked by the phone's fingerprint service (fprintd). The PIN is still needed after a restart and every 72 hours.")), Some("auth-fingerprint-symbolic"), p.app_lock_fingerprint, {
            let (w, c) = (win.clone(), col.clone());
            move |on| {
                if !on {
                    rt::spawn_local(async { rt::run(lock::disable_fingerprint()).await });
                    return;
                }
                // (Left without the PIN: this page is built again, with the row off.)
                let (w2, c2) = (w.clone(), c.clone());
                crate::ui::lock::before_fingerprint(&w, std::rc::Rc::new(move |at| {
                    if lock::locks() != at {
                        return;
                    }
                    let (w, c) = (w2.clone(), c2.clone());
                    w.toast(t("Touch the fingerprint sensor"));
                    rt::spawn_local(async move {
                        let ok = crate::ui::lock::turn_on_fingerprint(&w, at).await;
                        if !ok && lock::locks() == at {
                            w.toast(t("Couldn't set up fingerprint unlock"));
                        }
                        rebuild(&w, &c);
                    });
                }));
            }
        });
        g.add(&fp);
        {
            let fp2 = fp.clone();
            let on = p.app_lock_fingerprint;
            rt::spawn_local(async move {
                if !lock::fingerprint_available().await && !on {
                    fp2.set_subtitle(t("Set up a fingerprint on this phone first"));
                    fp2.set_sensitive(false);
                }
            });
        }
        g.add(&choice_row(t("Lock again"), prefs::LOCK_TIMEOUTS.iter().map(|s| (*s, lock_timeout_label(*s).to_string())).collect(), Some(p.lock_timeout), Some("mailctrl-schedule-symbolic"), |s| {
            prefs::update(|p| p.lock_timeout = s);
        }));
        g.add(&row(t("Passwords"), Some(if p.notify_enabled { t("Encrypted in your keyring, so notifications work while locked") } else { t("Sealed with your PIN: nothing can sign in while MailCtrl is locked") }), Some(if p.notify_enabled { "changes-allow-symbolic" } else { "mailctrl-key-symbolic" })));
    }
    // Phosh can't keep a window out of screenshots or the app switcher; the switches are kept for settings
    // files and say so.
    let hs = switch_row(t("Hide in screenshots"), Some(&format!("{} {}", t("Screenshots and screen recordings show a blank screen"), t("(Not possible on Phosh: kept for settings files.)"))), Some("view-conceal-symbolic"), p.hide_screenshots, |on| {
        prefs::update(|p| p.hide_screenshots = on);
    });
    hs.set_sensitive(false);
    g.add(&hs);
    let hr = switch_row(t("Hide in recent apps"), Some(&format!("{} {}", t("The recent apps view shows a blank card instead of the app"), t("(Not possible on Phosh: kept for settings files.)"))), Some("view-app-grid-symbolic"), p.hide_recents, |on| {
        prefs::update(|p| p.hide_recents = on);
    });
    hr.set_sensitive(false);
    g.add(&hr);
    let content = p.notification_content_for(lock_on);
    g.add(&choice_row(
        t("Notification content"),
        vec![
            (NotificationContent::SenderAndSubject, t("Sender and subject").to_string()),
            (NotificationContent::SenderOnly, t("Sender only").to_string()),
            (NotificationContent::Nothing, t("Just “New mail”").to_string()),
        ],
        Some(content),
        Some("preferences-system-notifications-symbolic"),
        |c| {
            prefs::update(|p| p.notification_content = Some(c));
        },
    ));
    col.append(&g);
    col.append(&backup_group(win, col));
}

/// The senders whose pictures always load, to remove them one by one.
fn picture_senders(win: &Window, settings_col: &gtk::Box) {
    let b = vbox(8);
    b.set_margin_start(12);
    b.set_margin_end(12);
    b.set_margin_bottom(16);
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    b.append(&list);
    let fill = {
        let (list, b) = (list.clone(), b.clone());
        std::rc::Rc::new(move || {
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            let senders = lists::picture_senders();
            if senders.is_empty() {
                b.append(&label(t("Nobody yet. Tap \"Always from this sender\" on a message with blocked pictures to add its sender."), &["dim-label"]));
            }
            list.set_visible(!senders.is_empty());
            for s in senders {
                let r = row(&s, None, None);
                let x = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Remove")).css_classes(["flat"]).valign(gtk::Align::Center).build();
                r.add_suffix(&x);
                list.append(&r);
                let (list2, r2) = (list.clone(), r.clone());
                x.connect_clicked(move |_| {
                    lists::set_picture_sender(&s, false);
                    list2.remove(&r2);
                    crate::ui::release::removed(&r2);
                });
            }
        })
    };
    fill();
    let d = sheet(win.widget(), t("Senders whose pictures always load"), &b);
    let (w, c) = (win.clone(), settings_col.clone());
    d.connect_closed(move |_| rebuild(&w, &c));
}

// ---------- Back up and restore ----------

fn backup_group(win: &Window, col: &gtk::Box) -> adw::PreferencesGroup {
    let g = group(Some(t("Back up and restore")), Some(t("The file holds MailCtrl's settings and your accounts' addresses, names, signatures, identities and server addresses. It never holds passwords, trusted certificates, OpenPGP keys, the app lock, mail or drafts. Restoring leaves everything under Privacy and security as it is on this phone, and can only make Pictures from the internet and key lookups (WKD) stricter, never looser.")));
    let w = win.clone();
    g.add(&action_row(t("Save settings to a file"), Some(t("Pick where to keep it")), Some("document-save-symbolic"), move || export(&w)));
    let (w, c) = (win.clone(), col.clone());
    g.add(&action_row(t("Restore settings from a file"), Some(t("Shows what will be replaced first")), Some("document-open-symbolic"), move || import(&w, &c)));
    g
}

fn json_filter() -> gio::ListStore {
    let fl = gtk::FileFilter::new();
    fl.add_suffix("json");
    fl.set_name(Some("JSON"));
    let store = gio::ListStore::new::<gtk::FileFilter>();
    store.append(&fl);
    store
}

/// What a settings file is made of, each with what is said when some of it couldn't be read.
fn made_of() -> [(std::path::PathBuf, &'static str); 2] {
    [
        (prefs::path(), t("Settings: what couldn't be read is set to the careful side. Notifications name nobody, pictures stay blocked, a swipe does nothing, and no copies of messages are added. Check them.")),
        (accounts::path(), t("Accounts: some may be missing, or have lost a setting. Your mail is still on the server. Add them again.")),
    ]
}

/// False, with the reason shown, while something of it can't be opened: a file with the careful settings, or without
/// accounts, would look like a good copy.
fn can(win: &Window, title: &str) -> bool {
    // (Read first: that is when damage is found.)
    let closed = prefs::unreadable() | accounts::unreadable();
    if !backup_whole::can(win.widget(), title, &made_of(), false) {
        return false;
    }
    if closed {
        // (It couldn't be opened when MailCtrl started.)
        win.toast_long(t("Something this app saved can't be opened right now. Close the app, open it again and try once more."));
    }
    !closed
}

fn export(win: &Window) {
    if !can(win, t("No file was written")) {
        return;
    }
    let now = glib::DateTime::now_local().ok();
    let date = now.as_ref().and_then(|d| d.format("%Y-%m-%d").ok()).map(|s| s.to_string()).unwrap_or_default();
    let created = now.as_ref().and_then(|d| d.format_iso8601().ok()).map(|s| s.to_string()).unwrap_or_default();
    let d = gtk::FileDialog::builder().initial_name(format!("mailctrl-settings-{date}.json")).filters(&json_filter()).build();
    let w = win.clone();
    lock::expect_return();
    d.save(Some(win.widget()), gio::Cancellable::NONE, move |r| {
        let Ok(file) = r else { return };
        let text = backup::export(&prefs::load(), &accounts::all(), &created);
        if !can(&w, t("No file was written")) {
            return;
        }
        let ok = file.path().is_some_and(|p| crate::data::save_as::write(&p, text.as_bytes()).is_ok());
        if ok && backup_whole::said_missing(w.widget(), &made_of()) {
            return;
        }
        w.toast(if ok { t("Settings saved") } else { t("Couldn't save the settings file") });
    });
}

fn import(win: &Window, col: &gtk::Box) {
    if !can(win, t("Nothing was restored")) {
        return;
    }
    let d = gtk::FileDialog::builder().filters(&json_filter()).build();
    let (w, c) = (win.clone(), col.clone());
    lock::expect_return();
    d.open(Some(win.widget()), gio::Cancellable::NONE, move |r| {
        let Ok(file) = r else { return };
        let Some(path) = file.path() else { return };
        let text = match std::fs::metadata(&path) {
            Ok(m) if m.len() <= 1024 * 1024 => std::fs::read_to_string(&path).unwrap_or_default(),
            _ => String::new(),
        };
        let file = match backup::parse(&text) {
            Ok(f) => f,
            Err(e) => return w.toast(if e.newer { t("That file is from a newer MailCtrl. Update MailCtrl first.") } else { t("That isn't a MailCtrl settings file") }),
        };
        let existing = accounts::all();
        let plan = backup::accounts(&file, &existing);
        let none = t("none");
        let added = if plan.added.is_empty() { none.to_string() } else { plan.added.iter().map(|a| a.email.clone()).collect::<Vec<_>>().join("\n") };
        let updated = if plan.updated.is_empty() { none.to_string() } else { plan.updated.iter().map(|a| a.email.clone()).collect::<Vec<_>>().join("\n") };
        let body = f(
            "Saved on {date}.\n\nThe settings in the file replace the ones on this phone.\n\nAccounts added (each asks for its password before it's used):\n{added}\n\nAccounts already here whose names, signature, identities and switches are replaced (server, password and certificates stay):\n{updated}",
            &[("date", &saved_on(&file.created_at)), ("added", &added), ("updated", &updated)],
        );
        let (w2, c2) = (w.clone(), c.clone());
        let file = std::rc::Rc::new(file);
        let plan = std::rc::Rc::new(plan);
        confirm(w.widget(), t("Restore these settings?"), &body, t("Restore"), false, move || {
            let (w3, c3, file, plan) = (w2.clone(), c2.clone(), file.clone(), plan.clone());
            let plan_c = plan.clone();
            let apply = move |with_unencrypted: bool| {
                let added = plan.added.iter().filter(|a| !a.unencrypted() || with_unencrypted);
                // (Settings that can't be written now would leave half of the file restored.)
                if prefs::unreadable() || !plan.updated.iter().chain(added).all(|a| accounts::put(a.clone())) {
                    w3.toast_long(t("This couldn't be saved on this phone. Is its storage full?"));
                    rebuild(&w3, &c3);
                    return;
                }
                let p = backup::settings(&file, &prefs::load(), &accounts::all());
                if !prefs::save(&p) {
                    rebuild(&w3, &c3);
                    return;
                }
                crate::mail::store::set_enabled(p.keep_messages);
                crate::bg::settings_changed();
                w3.toast(if plan.added.is_empty() { t("Settings restored") } else { t("Settings restored. Open each added account and type its password.") });
                rebuild(&w3, &c3);
            };
            let plan = plan_c;
            if plan.unencrypted.is_empty() {
                apply(false);
            } else {
                // Accounts with an unencrypted connection need a second yes.
                let list = plan.unencrypted.iter().map(|a| format!("{} ({})", a.email, a.imap.host)).collect::<Vec<_>>().join("\n");
                let d = adw::AlertDialog::new(Some(t("Connections without encryption")), Some(&f("The file adds accounts whose connection to the mail server has no encryption. Only do this for a server on your own network or behind a VPN:\n\n{list}", &[("list", &list)])));
                d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Add them"))]);
                d.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
                d.set_default_response(Some("cancel"));
                let (w4, apply) = (w2.clone(), std::rc::Rc::new(apply));
                d.connect_response(None, move |_, r| {
                    if r == "ok" {
                        apply(true);
                    } else {
                        w4.toast(t("Nothing was restored"));
                    }
                });
                d.present(Some(w2.widget()));
            }
        });
    });
}

/// When a settings file was saved ("2026-12-15T…"), as a date in the phone's language.
fn saved_on(created_at: &str) -> String {
    gtk::glib::DateTime::from_iso8601(created_at, Some(&gtk::glib::TimeZone::utc()))
        .ok()
        .and_then(|d| d.to_local().ok())
        .map(|d| crate::i18n::format_date(&d, "%e %B %Y").trim().to_string())
        .unwrap_or_else(|| created_at.chars().take(10).collect())
}

#[cfg(test)]
mod saved_on_tests {
    #[test]
    fn saved_on_is_a_date_in_words() {
        let s = super::saved_on("2026-12-15T10:30:00Z");
        assert!(s.contains("December") && s.contains("2026"), "{s}");
        assert_eq!(super::saved_on("garbage"), "garbage");
    }
}
