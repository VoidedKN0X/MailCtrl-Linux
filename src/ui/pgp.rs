// SPDX-License-Identifier: GPL-3.0-only
//! OpenPGP screens (PgpScreens.kt): your keys and contacts' keys, one key, making a key, unlocking a key with
//! its passphrase, importing keys, and looking a key up (Web Key Directory).

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::crypto::pgp_engine::{self as pe, Key, KeyInfo, KeyType, UnlockedKey};
use crate::data::{accounts, pgpkeys, prefs};
use crate::events::Event;
use crate::i18n::{f, plural, t};
use crate::rt;
use crate::ui::message::short_fingerprint;
use crate::ui::widgets::*;
use crate::ui::window::Window;
use crate::ui::you::sub_page;

const PASSPHRASE_MIN: usize = 8;

fn date(ms: i64) -> String {
    glib::DateTime::from_unix_local(ms / 1000).ok().map(|d| crate::i18n::numeric_date(&d)).unwrap_or_default()
}

pub fn key_summary(info: &KeyInfo) -> String {
    let now = crate::mail::now_ms();
    if info.revoked {
        t("Revoked").into()
    } else if info.expired(now) {
        f("Expired {date}", &[("date", &date(info.expires.unwrap_or(0)))])
    } else if let Some(e) = info.expires {
        f("Expires {date}", &[("date", &date(e))])
    } else if !info.can_encrypt && !info.can_sign {
        t("Can't be used").into()
    } else {
        t("No expiry date").into()
    }
}

fn key_row(w: &Window, info: &KeyInfo) -> adw::ActionRow {
    let (w2, fp) = (w.clone(), info.fingerprint.clone());
    let title = if info.primary_user_id().is_empty() { short_fingerprint(&info.fingerprint) } else { info.primary_user_id() };
    let r = nav_row(&title, Some(&format!("{}\n{}", short_fingerprint(&info.fingerprint), key_summary(info))), Some("mailctrl-key-symbolic"), move || w2.push(&key_page(&w2, &fp)));
    r
}

pub fn keys_page(win: &Window) -> adw::NavigationPage {
    let col = column();
    let build = {
        let (w, col) = (win.clone(), col.clone());
        move || {
            clear(&col);
            let keys = pgpkeys::keys();
            let g = group(Some(t("Your keys")), Some(t("Your secret keys stay on this phone, encrypted and protected by their passphrase. Only public keys can be shared.")));
            for k in keys.iter().filter(|k| k.info.secret) {
                g.add(&key_row(&w, &k.info));
            }
            let w2 = w.clone();
            g.add(&nav_row(t("Make a new key"), None, Some("list-add-symbolic"), move || w2.push(&generate_page(&w2, None))));
            let w2 = w.clone();
            g.add(&action_row(t("Import a key file"), Some(t("A public or secret key, armored (.asc) or binary (.gpg, .pgp)")), Some("document-open-symbolic"), move || import_file(&w2)));
            col.append(&g);
            let g = group(Some(t("Contacts' keys")), Some(t("Keys come from files, attachments, the Autocrypt header of a message, or a lookup. Compare the fingerprint with the person before you rely on a key.")));
            let contacts: Vec<_> = keys.iter().filter(|k| !k.info.secret).collect();
            if contacts.is_empty() {
                g.add(&row(t("No keys yet"), None, Some("mailctrl-key-symbolic")));
            }
            for k in contacts {
                g.add(&key_row(&w, &k.info));
            }
            if prefs::load().wkd_lookup {
                let w2 = w.clone();
                g.add(&action_row(t("Look up a key by address"), Some(t("Asks that address's mail domain (Web Key Directory)")), Some("system-search-symbolic"), move || ask_lookup(&w2)));
            }
            col.append(&g);
        }
    };
    build();
    let page = sub_page(t("OpenPGP keys"), &scrolled(&col));
    crate::events::listen_while(&page, move |_, e| {
        if matches!(e, Event::Keys | Event::Settings) {
            build();
        }
    });
    page
}

fn import_file(win: &Window) {
    crate::data::lock::expect_return();
    let d = gtk::FileDialog::new();
    let w = win.clone();
    d.open(Some(win.widget()), gio::Cancellable::NONE, move |r| {
        let Ok(file) = r else { return };
        let bytes = file.path().and_then(|p| std::fs::metadata(&p).ok().filter(|m| m.len() as usize <= pe::MAX_KEY_BYTES).and_then(|_| std::fs::read(p).ok()));
        let Some(bytes) = bytes else { return w.toast(t("Couldn't read that file")) };
        match pe::read_keys(&bytes) {
            Ok(keys) if !keys.is_empty() => import_dialog(&w, keys, false, || {}),
            _ => w.toast(t("No OpenPGP key in this file")),
        }
    });
}

fn ask_lookup(win: &Window) {
    let entry = adw::EntryRow::builder().title(t("Email address")).input_purpose(gtk::InputPurpose::Email).build();
    crate::ui::hint::fits(&entry);
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    list.append(&entry);
    let d = adw::AlertDialog::new(Some(t("Look up a key by address")), None);
    d.set_extra_child(Some(&list));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Look up"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    let w = win.clone();
    d.connect_response(None, move |_, r| {
        if r != "ok" {
            return;
        }
        let e = entry.text().trim().to_string();
        if e.contains('@') && !e.contains(char::is_whitespace) {
            wkd_lookup(&w, &e, || {});
        } else {
            w.toast(t("That isn't an email address"));
        }
    });
    d.present(Some(win.widget()));
}

pub fn key_page(win: &Window, fp: &str) -> adw::NavigationPage {
    let col = column();
    let Some(k) = pgpkeys::get(fp) else { return sub_page(t("OpenPGP keys"), &col) };
    let info = k.info.clone();
    let g = group(Some(t("Fingerprint")), Some(t("To be sure a key is really theirs, compare this with the fingerprint the person reads out to you.")));
    let l = label(&pe::pretty(&info.fingerprint), &["mono", "title-4"]);
    l.set_selectable(true);
    l.set_margin_start(6);
    g.add(&l);
    col.append(&g);
    if !info.user_ids.is_empty() {
        let g = group(None, None);
        for u in &info.user_ids {
            g.add(&row(u, None, Some("avatar-default-symbolic")));
        }
        col.append(&g);
    }
    let now = crate::mail::now_ms();
    let g = group(Some(t("Details")), None);
    g.add(&row(t("Created"), Some(&date(info.created)), None));
    let expires = if info.revoked {
        t("Revoked").to_string()
    } else {
        match info.expires {
            None => t("Never").into(),
            Some(e) if info.expired(now) => f("Expired {date}", &[("date", &date(e))]),
            Some(e) => date(e),
        }
    };
    g.add(&row(t("Expires"), Some(&expires), None));
    g.add(&row(t("Algorithm"), Some(&info.algorithm), None));
    let uses: Vec<&str> = [info.can_encrypt.then_some(t("Encrypt")), info.can_sign.then_some(t("Sign"))].into_iter().flatten().collect();
    g.add(&row(t("Can"), Some(&if uses.is_empty() { t("Can't be used").to_string() } else { uses.join(", ") }), None));
    if info.secret {
        g.add(&row(t("Secret key"), Some(if info.protected { t("Protected with a passphrase") } else { t("No passphrase: anyone with this phone unlocked can use it") }), None));
    }
    col.append(&g);
    if info.secret {
        let g = group(Some(t("Used by")), Some(t("An account signs with its key and is encrypted to it. One key per account.")));
        for a in accounts::all() {
            let (id, fp2) = (a.id.clone(), info.fingerprint.clone());
            g.add(&switch_row(&a.title(), (a.email != a.title()).then_some(a.email.as_str()), Some("avatar-default-symbolic"), a.pgp_key.as_deref() == Some(info.fingerprint.as_str()), move |on| {
                accounts::update(&id, |x| x.pgp_key = if on { Some(fp2.clone()) } else { None });
            }));
        }
        col.append(&g);
    }
    let g = group(None, None);
    let w = win.clone();
    let key = k.key.clone();
    let name = format!("{}.asc", info.primary_user_id().split(['<', '>', ' ']).find(|s| s.contains('@')).unwrap_or(&info.fingerprint[info.fingerprint.len().saturating_sub(8)..]).to_string());
    let (k2, w2) = (key.clone(), w.clone());
    g.add(&action_row(t("Share public key"), None, Some("edit-copy-symbolic"), move || {
        copy(&pe::armor_public(&k2));
        w2.toast(t("Copied"));
    }));
    let (k2, w2) = (key.clone(), w.clone());
    g.add(&action_row(t("Save public key"), None, Some("document-save-symbolic"), move || {
        let tmp = crate::mail::store::attachments_root().join(crate::mail::mime::uuid_v4());
        let _ = std::fs::create_dir_all(&tmp);
        let p = tmp.join("key.asc");
        if std::fs::write(&p, pe::armor_public(&k2)).is_ok() {
            crate::ui::message::save_file(&w2, &p, &name);
        }
    }));
    let (w2, fp2, secret) = (w.clone(), info.fingerprint.clone(), info.secret);
    g.add(&danger_row(t("Delete key"), None, "user-trash-symbolic", move || {
        let (w3, fp3) = (w2.clone(), fp2.clone());
        confirm(w2.widget(), t("Delete this key?"), if secret { t("This is your secret key. Without it, mail encrypted to it can't be read on this phone any more, and this can't be undone.") } else { t("You can't encrypt to this person or check their signatures until you import their key again.") }, t("Delete"), true, move || {
            crate::crypto::service::forget();
            pgpkeys::delete(&fp3);
            for a in accounts::all().into_iter().filter(|a| a.pgp_key.as_deref() == Some(fp3.as_str())) {
                accounts::update(&a.id, |x| {
                    x.pgp_key = None;
                    x.autocrypt = false;
                });
            }
            w3.pop();
        });
    }));
    col.append(&g);
    sub_page(if info.secret { t("Your key") } else { t("Contact's key") }, &scrolled(&col))
}

/// Making a new key, for [account] when given (it becomes that account's key when it has none).
pub fn generate_page(win: &Window, account: Option<String>) -> adw::NavigationPage {
    let col = column();
    col.append(&label(t("Your key is made on this phone and never leaves it; only its public part is shared. Curve25519 is small and fast, and what GnuPG, Thunderbird and Proton make too."), &["dim-label"]));
    let all = accounts::all();
    let chosen = std::rc::Rc::new(std::cell::RefCell::new(account.clone().or_else(|| all.first().map(|a| a.id.clone()))));
    let kind = std::rc::Rc::new(std::cell::Cell::new(KeyType::Curve25519));
    let years = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let g = group(None, None);
    if account.is_none() && all.len() > 1 {
        let c = chosen.clone();
        g.add(&choice_row(t("For"), all.iter().map(|a| (a.id.clone(), a.email.clone())).collect(), chosen.borrow().clone(), Some("avatar-default-symbolic"), move |v| {
            c.replace(Some(v));
        }));
    } else if let Some(a) = chosen.borrow().as_deref().and_then(accounts::get) {
        g.add(&row(t("For"), Some(&a.email), Some("avatar-default-symbolic")));
    }
    let k = kind.clone();
    g.add(&choice_row(t("Kind of key"), vec![(KeyType::Curve25519, t("Curve25519 (recommended)").to_string()), (KeyType::Rsa4096, t("RSA 4096 (for very old software)").to_string())], Some(KeyType::Curve25519), Some("mailctrl-key-symbolic"), move |v| k.set(v)));
    let y = years.clone();
    g.add(&choice_row(t("Valid for"), [0u32, 1, 2, 5].iter().map(|n| (*n, if *n == 0 { t("Never").to_string() } else { plural(*n as i64, "{n} year", "{n} years", &[]) })).collect(), Some(0), Some("mailctrl-schedule-symbolic"), move |v| y.set(v)));
    let default_name = chosen.borrow().as_deref().and_then(accounts::get).map(|a| a.sender_name).unwrap_or_default();
    let name = adw::EntryRow::builder().title(t("Your name in the key")).text(&default_name).build();
    crate::ui::hint::fits(&name);
    let pass = adw::PasswordEntryRow::builder().title(t("Passphrase")).build();
    crate::ui::hint::fits(&pass);
    let repeat = adw::PasswordEntryRow::builder().title(t("Passphrase again")).build();
    crate::ui::hint::fits(&repeat);
    g.add(&name);
    g.add(&pass);
    g.add(&repeat);
    col.append(&g);
    col.append(&label(t("The passphrase can't be recovered. Without it, mail encrypted to this key can't be read."), &["caption", "dim-label"]));
    let error = label("", &["error"]);
    col.append(&error);
    let busy = hbox(8);
    busy.append(&adw::Spinner::new());
    let busy_label = label("", &["dim-label", "caption"]);
    busy.append(&busy_label);
    busy.set_visible(false);
    let make = pill(t("Make key"), true, |_| {});
    col.append(&make);
    col.append(&busy);
    let w = win.clone();
    let (pass_c, repeat_c) = (pass.clone(), repeat.clone());
    make.connect_clicked(move |b| {
        let Some(a) = chosen.borrow().as_deref().and_then(accounts::get) else { return };
        let p = pass.text().to_string();
        if p.chars().count() < PASSPHRASE_MIN {
            error.set_label(&f("At least {n} characters", &[("n", &PASSPHRASE_MIN)]));
            return;
        }
        if p != repeat.text() {
            error.set_label(t("The passphrases don't match"));
            return;
        }
        error.set_label("");
        b.set_sensitive(false);
        busy.set_visible(true);
        busy_label.set_label(if kind.get() == KeyType::Rsa4096 { t("Making your key… An RSA key can take a minute.") } else { t("Making your key…") });
        let (w2, b2, busy2, error2) = (w.clone(), b.clone(), busy.clone(), error.clone());
        let (n, kt, yrs) = (name.text().trim().to_string(), kind.get(), years.get());
        rt::spawn_local(async move {
            let email = a.email.clone();
            let r = rt::run(async move { pe::generate(&n, &email, &p, kt, yrs as u64 * 365 * 24 * 3600) }).await;
            b2.set_sensitive(true);
            busy2.set_visible(false);
            match r {
                Ok(key) => {
                    let info = pgpkeys::import(vec![key]).into_iter().next();
                    if let Some(info) = info {
                        // The account's key, when it has none yet.
                        if a.pgp_key.is_none() {
                            accounts::update(&a.id, |x| x.pgp_key = Some(info.fingerprint.clone()));
                        }
                    }
                    w2.toast(t("Key made"));
                    w2.pop();
                }
                Err(e) => error2.set_label(&crate::crypto::pgp_friendly(e)),
            }
        });
    });
    // For checking on a device: MAILCTRL_PGPGEN=<passphrase> fills both fields and makes the key.
    if let Ok(v) = crate::hook!("MAILCTRL_PGPGEN") {
        crate::unhook!("MAILCTRL_PGPGEN");
        pass_c.set_text(&v);
        repeat_c.set_text(&v);
        let m = make.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || m.emit_clicked());
    }
    sub_page(t("Make a new key"), &scrolled(&col))
}

/// Asks for a key's passphrase and opens the key (remembered for as long as Settings says).
pub fn passphrase_dialog(win: &Window, info: &KeyInfo, on_ok: impl Fn(UnlockedKey) + 'static) {
    let b = vbox(8);
    b.append(&label(&info.primary_user_id(), &["heading"]));
    b.append(&label(&short_fingerprint(&info.fingerprint), &["data"]));
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    let pass = adw::PasswordEntryRow::builder().title(t("Passphrase")).build();
    crate::ui::hint::fits(&pass);
    list.append(&pass);
    b.append(&list);
    let wrong = label("", &["error", "caption"]);
    b.append(&wrong);
    let keep = prefs::load().pgp_passphrase;
    if keep != 0 {
        b.append(&label(&f("Remembered: {time} (change it in Settings)", &[("time", &crate::ui::settings::passphrase_label(keep))]), &["caption", "dim-label"]));
    }
    let d = adw::AlertDialog::new(Some(t("Unlock your key")), None);
    d.set_extra_child(Some(&b));
    let go = staying_buttons(&d, &b, t("Unlock"));
    let on_ok = Rc::new(on_ok);
    let fp = info.fingerprint.clone();
    let (d2, pass_c) = (d.downgrade(), pass.downgrade());
    go.connect_clicked(move |go| {
        let Some(pass) = pass_c.upgrade() else { return };
        go.set_sensitive(false);
        let p = pass.text().to_string();
        let (fp2, on_ok, wrong, d3, go) = (fp.clone(), on_ok.clone(), wrong.clone(), d2.clone(), go.clone());
        rt::spawn_local(async move {
            let r = rt::run(async move { crate::crypto::service::unlock(&fp2, &p) }).await;
            go.set_sensitive(true);
            // Cancelled meanwhile: nothing is opened any more.
            let Some(d) = d3.upgrade().filter(|_| go.root().is_some()) else { return };
            match r {
                Ok(k) => {
                    d.force_close();
                    on_ok(k);
                }
                Err(_) => {
                    wrong.set_label(t("Wrong passphrase"));
                    pass.set_text("");
                    pass.grab_focus();
                }
            }
        });
    });
    {
        let go = go.clone();
        pass.connect_entry_activated(move |_| go.emit_clicked());
    }
    d.present(Some(win.widget()));
    pass.grab_focus();
    if let Ok(v) = crate::hook!("MAILCTRL_PASSPHRASE") {
        pass.set_text(&v);
        go.emit_clicked();
    }
}

/// Shows the keys found (in a file, an attachment or a message's Autocrypt header) and imports them.
pub fn import_dialog(win: &Window, keys: Vec<Key>, replaces: bool, on_done: impl Fn() + 'static) {
    let b = vbox(8);
    for k in &keys {
        let info = pe::info(k);
        let c = vbox(2);
        c.add_css_class("ctrl-card");
        c.append(&label(&info.primary_user_id(), &["heading"]));
        c.append(&label(&pe::pretty(&info.fingerprint), &["data"]));
        c.append(&label(&format!("{} · {}", if info.secret { t("Secret key") } else { t("Public key") }, key_summary(&info)), &["caption", "dim-label"]));
        b.append(&c);
    }
    if replaces {
        b.append(&label(t("You already have a different key for this address. Only import this one if you know the person changed their key."), &["caption", "error"]));
    }
    b.append(&label(t("Compare the fingerprint with the person before you rely on this key."), &["caption", "dim-label"]));
    let d = adw::AlertDialog::new(Some(&plural(keys.len() as i64, "Import this key?", "Import these keys?", &[])), None);
    d.set_extra_child(Some(&b));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Import"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    let w = win.clone();
    d.connect_response(None, move |_, r| {
        if r != "ok" {
            return;
        }
        let done = pgpkeys::import(keys.clone());
        w.toast(&plural(done.len() as i64, "Key imported", "{n} keys imported", &[]));
        on_done();
    });
    d.present(Some(win.widget()));
}

/// Asks [email]'s own mail domain for their key, after saying which domain it will contact.
pub fn wkd_lookup(win: &Window, email: &str, on_done: impl Fn() + 'static) {
    let domain = pe::wkd_domain(email);
    let d = adw::AlertDialog::new(Some(t("Look up key")), Some(&f("MailCtrl will ask {domain} for the key of {email}, over HTTPS. That tells {domain} that someone looked this address up, from your connection.", &[("email", &email), ("domain", &domain)])));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Look up"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    let (w, e) = (win.clone(), email.to_string());
    let on_done = Rc::new(on_done);
    d.connect_response(None, move |_, r| {
        if r != "ok" {
            return;
        }
        let (w2, e2, dom, on_done) = (w.clone(), e.clone(), domain.clone(), on_done.clone());
        w.toast(&f("Asking {domain}…", &[("domain", &dom)]));
        rt::spawn_local(async move {
            let e3 = e2.clone();
            let r = rt::run(async move {
                let urls = pe::wkd_urls(&e3).unwrap_or_default();
                let mut answered = false;
                for u in urls {
                    // Never follows a redirect (it could lead anywhere).
                    match crate::http::fetch("GET", &u, &[("Accept", "application/octet-stream")], b"", 512 * 1024, 0).await {
                        Ok(resp) => {
                            answered = true;
                            if resp.status != 200 {
                                continue;
                            }
                            let wanted = e3.trim().to_lowercase();
                            let keys: Vec<Key> = pe::read_keys(&resp.body).unwrap_or_default().into_iter().map(|k| pe::public_of(&k)).filter(|k| pe::info(k).emails().contains(&wanted)).collect();
                            if !keys.is_empty() {
                                return Ok(keys);
                            }
                        }
                        Err(_) => {}
                    }
                }
                if answered { Ok(vec![]) } else { Err(()) }
            })
            .await;
            match r {
                Ok(keys) if !keys.is_empty() => {
                    let od = on_done.clone();
                    import_dialog(&w2, keys, !pgpkeys::any_for_email(&e2).is_empty(), move || od());
                }
                Ok(_) => w2.toast_long(&f("No key was found for {email}", &[("email", &e2)])),
                Err(()) => w2.toast_long(&f("Couldn't reach {domain}", &[("domain", &dom)])),
            }
        });
    });
    d.present(Some(win.widget()));
}
