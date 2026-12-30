// SPDX-License-Identifier: GPL-3.0-only
//! S/MIME screens (SmimeScreens.kt): your certificates and contacts' certificates, one certificate, and
//! importing a .p12/.pfx file (with its password) or a contact's .cer/.crt/.pem file.

use adw::prelude::*;
use gtk::{gio, glib};

use crate::crypto::smime_engine::{self as se, CertInfo};
use crate::data::{accounts, smimecerts};
use crate::events::Event;
use crate::i18n::{f, t};
use crate::rt;
use crate::ui::message::short_fingerprint;
use crate::ui::widgets::*;
use crate::ui::window::Window;
use crate::ui::you::sub_page;

fn date(ms: i64) -> String {
    glib::DateTime::from_unix_local(ms / 1000).ok().map(|d| crate::i18n::numeric_date(&d)).unwrap_or_default()
}

fn state(info: &CertInfo) -> String {
    if info.expired(crate::mail::now_ms()) { f("expired {date}", &[("date", &date(info.not_after))]) } else { f("valid until {date}", &[("date", &date(info.not_after))]) }
}

fn cert_row(w: &Window, info: &CertInfo) -> adw::ActionRow {
    let (w2, fp) = (w.clone(), info.fingerprint.clone());
    let sub = [info.emails.join(", "), format!("{} · {}", short_fingerprint(&info.fingerprint), state(info))].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    nav_row(&info.name, Some(&sub), Some("application-certificate-symbolic"), move || w2.push(&cert_page(&w2, &fp)))
}

pub fn certs_page(win: &Window) -> adw::NavigationPage {
    let col = column();
    let build = {
        let (w, col) = (win.clone(), col.clone());
        move || {
            clear(&col);
            let certs = smimecerts::certs();
            let g = group(Some(t("Your certificates")), Some(t("Your certificate with its private key, from your certificate provider as a .p12 or .pfx file. It's kept encrypted on the phone without the file's password, so signing and decrypting don't ask for it.")));
            for c in certs.iter().filter(|c| c.own()) {
                g.add(&cert_row(&w, &c.info));
            }
            let w2 = w.clone();
            g.add(&action_row(t("Import your certificate"), Some(t(".p12 or .pfx file with your private key")), Some("document-open-symbolic"), move || import_own(&w2)));
            col.append(&g);
            let g = group(Some(t("Contacts' certificates")), Some(t("Kept from signed messages (by themselves when your phone trusts who issued them), or imported from a .cer, .crt or .pem file. You need someone's certificate to encrypt to them.")));
            let contacts: Vec<_> = certs.iter().filter(|c| !c.own()).collect();
            if contacts.is_empty() {
                g.add(&row(t("No certificates yet"), None, Some("application-certificate-symbolic")));
            }
            for c in contacts {
                g.add(&cert_row(&w, &c.info));
            }
            let w2 = w.clone();
            g.add(&action_row(t("Import a contact's certificate"), Some(t(".cer, .crt or .pem file")), Some("document-open-symbolic"), move || import_contact(&w2)));
            col.append(&g);
        }
    };
    // For checking on a device: MAILCTRL_P12="file|password" imports your certificate.
    if let Ok(v) = crate::hook!("MAILCTRL_P12") {
        crate::unhook!("MAILCTRL_P12");
        if let Some((path, pw)) = v.split_once('|') {
            if let Ok(id) = std::fs::read(path).map_err(|_| ()).and_then(|b| se::read_pkcs12(&b, pw).map_err(|_| ())) {
                if let Some(info) = smimecerts::import_own(id) {
                    for a in accounts::all() {
                        if info.emails.contains(&a.email.trim().to_lowercase()) && a.smime_cert.is_none() {
                            accounts::update(&a.id, |x| x.smime_cert = Some(info.fingerprint.clone()));
                        }
                    }
                }
            }
        }
    }
    build();
    let page = sub_page(t("S/MIME certificates"), &scrolled(&col));
    crate::events::listen_while(&page, move |_, e| {
        if matches!(e, Event::Keys) {
            build();
        }
    });
    page
}

fn read_file(win: &Window, then: impl Fn(Vec<u8>) + 'static) {
    crate::data::lock::expect_return();
    let d = gtk::FileDialog::new();
    let w = win.clone();
    d.open(Some(win.widget()), gio::Cancellable::NONE, move |r| {
        let Ok(file) = r else { return };
        match file.path().and_then(|p| std::fs::metadata(&p).ok().filter(|m| m.len() <= 4 * 1024 * 1024).and_then(|_| std::fs::read(p).ok())) {
            Some(b) => then(b),
            None => w.toast(t("That file couldn't be read.")),
        }
    });
}

fn preview(info: &CertInfo) -> gtk::Box {
    let c = vbox(2);
    c.add_css_class("ctrl-card");
    c.append(&label(&info.name, &["heading"]));
    if !info.emails.is_empty() {
        c.append(&label(&info.emails.join(", "), &["caption"]));
    }
    c.append(&label(&f("Issued by {issuer}", &[("issuer", &info.issuer)]), &["caption", "dim-label"]));
    c.append(&label(&state(info), &["caption", "dim-label"]));
    c
}

fn import_own(win: &Window) {
    let w = win.clone();
    read_file(win, move |bytes| {
        // The password the file was saved with; MailCtrl doesn't keep it.
        let b = vbox(8);
        b.append(&label(t("The password the file was saved with. MailCtrl doesn't keep it."), &[]));
        let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
        let pass = adw::PasswordEntryRow::builder().title(t("Password")).build();
        crate::ui::hint::fits(&pass);
        list.append(&pass);
        b.append(&list);
        let err = label("", &["error", "caption"]);
        b.append(&err);
        let d = adw::AlertDialog::new(Some(t("Open the certificate file")), None);
        d.set_extra_child(Some(&b));
        let go = staying_buttons(&d, &b, t("Open"));
        {
            let go = go.clone();
            pass.connect_entry_activated(move |_| go.emit_clicked());
        }
        let (w2, d2, pass) = (w.clone(), d.downgrade(), pass.downgrade());
        go.connect_clicked(move |go| {
            let Some(pass2) = pass.upgrade() else { return };
            go.set_sensitive(false);
            let (bytes, p) = (bytes.clone(), pass2.text().to_string());
            let (w3, err, d3, go) = (w2.clone(), err.clone(), d2.clone(), go.clone());
            rt::spawn_local(async move {
                let r = rt::run(async move { se::read_pkcs12(&bytes, &p) }).await;
                go.set_sensitive(true);
                // Cancelled meanwhile: nothing is opened any more.
                let Some(d3) = d3.upgrade().filter(|_| go.root().is_some()) else { return };
                match r {
                    Ok(id) => {
                        d3.force_close();
                        let Ok(info) = se::info(id.cert()) else { return w3.toast(&crate::crypto::smime_friendly(se::SmimeFailure::NotSmime)) };
                        let c = vbox(8);
                        c.append(&preview(&info));
                        let confirm_d = adw::AlertDialog::new(Some(t("Import your certificate?")), None);
                        confirm_d.set_extra_child(Some(&c));
                        confirm_d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Import"))]);
                        confirm_d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
                        let w4 = w3.clone();
                        confirm_d.connect_response(None, move |_, r| {
                            if r != "ok" {
                                return;
                            }
                            if let Some(info) = smimecerts::import_own(id.clone()) {
                                // It becomes the S/MIME certificate of every account whose address it's for.
                                for a in accounts::all() {
                                    if info.emails.contains(&a.email.trim().to_lowercase()) && a.smime_cert.is_none() {
                                        accounts::update(&a.id, |x| x.smime_cert = Some(info.fingerprint.clone()));
                                    }
                                }
                                w4.toast(t("Imported"));
                            }
                        });
                        confirm_d.present(Some(w3.widget()));
                    }
                    Err(e) => {
                        err.set_label(&if e == se::SmimeFailure::BadPassword { t("Wrong password.").to_string() } else { crate::crypto::smime_friendly(e) });
                        pass2.set_text("");
                        pass2.grab_focus();
                    }
                }
            });
        });
        d.present(Some(w.widget()));
    });
}

fn import_contact(win: &Window) {
    let w = win.clone();
    read_file(win, move |bytes| {
        let certs = se::read_certs(&bytes).unwrap_or_default();
        let infos: Vec<CertInfo> = certs.iter().filter_map(|c| se::info(c).ok()).collect();
        if infos.is_empty() {
            return w.toast(t("That file couldn't be read."));
        }
        let b = vbox(8);
        for i in &infos {
            b.append(&preview(i));
        }
        let d = adw::AlertDialog::new(Some(t("Import these certificates?")), None);
        d.set_extra_child(Some(&b));
        d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Import"))]);
        d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        let w2 = w.clone();
        d.connect_response(None, move |_, r| {
            if r == "ok" {
                smimecerts::import_contacts(&certs);
                w2.toast(t("Imported"));
            }
        });
        d.present(Some(w.widget()));
    });
}

pub fn cert_page(win: &Window, fp: &str) -> adw::NavigationPage {
    let col = column();
    let Some(c) = smimecerts::get(fp) else { return sub_page(t("S/MIME certificates"), &col) };
    let info = c.info.clone();
    let head = vbox(2);
    head.append(&label(&info.name, &["title-2"]));
    if !info.emails.is_empty() {
        head.append(&label(&info.emails.join(", "), &["dim-label"]));
    }
    col.append(&head);
    let g = group(Some(t("Fingerprint (SHA-256)")), Some(t("Compare it with the one the other person or your certificate provider sees, to be sure it's the right certificate.")));
    let l = label(&crate::crypto::pgp_engine::pretty(&info.fingerprint), &["mono"]);
    l.set_selectable(true);
    l.set_margin_start(6);
    g.add(&l);
    col.append(&g);
    let g = group(Some(t("Details")), None);
    g.add(&row(t("Issued by"), Some(if info.self_signed { t("Itself (self-signed)") } else { &info.issuer }), None));
    g.add(&row(t("Valid from"), Some(&date(info.not_before)), None));
    let exp = if info.expired(crate::mail::now_ms()) { f("expired {date}", &[("date", &date(info.not_after))]) } else { date(info.not_after) };
    g.add(&row(t("Expires"), Some(&exp), None));
    g.add(&row(t("Algorithm"), Some(&info.algorithm), None));
    let uses: Vec<&str> = [info.can_encrypt.then_some(t("Encrypt")), info.can_sign.then_some(t("Sign"))].into_iter().flatten().collect();
    g.add(&row(t("Can"), Some(&if uses.is_empty() { t("Can't be used").to_string() } else { uses.join(", ") }), None));
    col.append(&g);
    if c.own() {
        let g = group(Some(t("Used by")), Some(t("The certificate these accounts sign with, and that mail to them is encrypted to as well, so you can read it in Sent.")));
        for a in accounts::all() {
            let (id, fp2) = (a.id.clone(), info.fingerprint.clone());
            g.add(&switch_row(&a.title(), (a.email != a.title()).then_some(a.email.as_str()), Some("avatar-default-symbolic"), a.smime_cert.as_deref() == Some(info.fingerprint.as_str()), move |on| {
                accounts::update(&id, |x| x.smime_cert = if on { Some(fp2.clone()) } else { None });
            }));
        }
        col.append(&g);
    }
    let g = group(None, None);
    let (w, der) = (win.clone(), c.cert.clone());
    g.add(&action_row(t("Share certificate"), None, Some("edit-copy-symbolic"), move || {
        copy(&se::pem(&der));
        w.toast(t("Copied"));
    }));
    let (w, fp2, own) = (win.clone(), info.fingerprint.clone(), c.own());
    g.add(&danger_row(t("Delete certificate"), None, "user-trash-symbolic", move || {
        let (w2, fp3) = (w.clone(), fp2.clone());
        confirm(w.widget(), t("Delete this certificate?"), if own { t("Your private key goes with it. Mail encrypted to this certificate can't be read on this phone any more unless you import the .p12 file again.") } else { t("MailCtrl can't encrypt to this person with S/MIME any more until it has their certificate again.") }, t("Delete"), true, move || {
            smimecerts::delete(&fp3);
            for a in accounts::all().into_iter().filter(|a| a.smime_cert.as_deref() == Some(fp3.as_str())) {
                accounts::update(&a.id, |x| x.smime_cert = None);
            }
            w2.pop();
        });
    }));
    col.append(&g);
    sub_page(if c.own() { t("Your certificate") } else { t("Contact's certificate") }, &scrolled(&col))
}
