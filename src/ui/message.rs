// SPDX-License-Identifier: GPL-3.0-only
//! One message (MessageScreen.kt, PgpBanners.kt): who it's from, its text and attachments, OpenPGP and
//! S/MIME status lines, and what you can do with it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::crypto::pgp_engine::{self as pe, SigStatus, UnlockedKey};
use crate::crypto::service::{self, PgpView, SmimeSigStatus};
use crate::data::prefs::{self, RemoteContent};
use crate::data::{cache, lists};
use crate::i18n::{f, plural, t};
use crate::mail::{Address, Attachment, MailError, MessageBody, MessageHeader, client};
use crate::rt;
use crate::ui::fmt;
use crate::ui::widgets::*;
use crate::ui::window::Window;

// The message open on screen, so answering or forwarding it doesn't download it again.
thread_local! {
    pub static LAST_OPENED: RefCell<Option<MessageBody>> = const { RefCell::new(None) };
}

pub fn last_opened(account: &str, folder: &str, uid: u32) -> Option<MessageBody> {
    LAST_OPENED.with(|l| l.borrow().clone()).filter(|b| b.header.as_ref().is_some_and(|h| h.account_id == account && h.folder == folder && h.uid == uid))
}

pub fn open(win: &Window, account: &str, folder: &str, uid: u32) {
    win.push(&page(win, account.to_string(), folder.to_string(), uid));
}

/// A key fingerprint's last 16 digits in groups of four, for reading at a glance.
pub fn short_fingerprint(fp: &str) -> String {
    let tail = &fp[fp.len().saturating_sub(16)..];
    pe::pretty(tail)
}

/// Whether an attachment may hold an OpenPGP key (by its type or file name).
fn looks_like_key(name: &str, mime: &str) -> bool {
    let n = name.to_lowercase();
    if n == "signature.asc" || n == "encrypted.asc" {
        return false;
    }
    mime.eq_ignore_ascii_case("application/pgp-keys") || [".asc", ".key", ".pub", ".gpg", ".pgp"].iter().any(|e| n.ends_with(e))
}

struct State {
    win: Window,
    account: String,
    folder: String,
    uid: u32,
    body: RefCell<Option<MessageBody>>,
    view: RefCell<Option<PgpView>>,
    /// Pictures from the internet may load by themselves: you chose that, for all mail or for this sender.
    auto_remote: Cell<bool>,
    /// "Load" was tapped for this message.
    remote: Cell<bool>,
    details: Cell<bool>,
    /// Of a message that is only partly signed, all of it is shown.
    everything: Cell<bool>,
    original_colours: Cell<bool>,
    opened_key: RefCell<Option<UnlockedKey>>,
    content: gtk::Box,
    flag_btn: gtk::Button,
}

fn leave(win: &Window) {
    win.pop();
}

pub fn page(win: &Window, account: String, folder: String, uid: u32) -> adw::NavigationPage {
    let h = BackBar::new("", None);
    let more_btn = gtk::Button::builder().icon_name("view-more-symbolic").tooltip_text(t("More")).css_classes(["flat"]).sensitive(false).build();
    let delete_btn = gtk::Button::builder().icon_name("user-trash-symbolic").tooltip_text(t("Delete")).css_classes(["flat"]).sensitive(false).build();
    let archive_btn = gtk::Button::builder().icon_name("mailctrl-archive-symbolic").tooltip_text(t("Archive")).css_classes(["flat"]).sensitive(false).visible(crate::actions::can_archive(&account, &folder)).build();
    let flag_btn = gtk::Button::builder().icon_name("mailctrl-flag-symbolic").tooltip_text(t("Flag")).css_classes(["flat"]).sensitive(false).build();
    h.pack_end(&more_btn);
    h.pack_end(&delete_btn);
    h.pack_end(&archive_btn);
    h.pack_end(&flag_btn);
    let content = column();
    content.set_spacing(10);
    let st = Rc::new(State {
        win: win.clone(),
        account: account.clone(),
        folder: folder.clone(),
        uid,
        body: RefCell::new(None),
        view: RefCell::new(None),
        auto_remote: Cell::new(false),
        remote: Cell::new(false),
        details: Cell::new(false),
        everything: Cell::new(false),
        original_colours: Cell::new(false),
        opened_key: RefCell::new(None),
        content: content.clone(),
        flag_btn: flag_btn.clone(),
    });
    {
        let st = st.clone();
        flag_btn.connect_clicked(move |_| {
            let Some(mut b) = st.body.borrow().clone() else { return };
            let now = !b.h().flagged;
            b.header.as_mut().unwrap().flagged = now;
            let h = b.h().clone();
            st.body.replace(Some(b));
            set_flag_icon(&st);
            run(&st.win, async move { crate::actions::set_flagged(vec![h], now).await });
        });
    }
    {
        let st = st.clone();
        archive_btn.connect_clicked(move |_| {
            let Some(h) = st.body.borrow().as_ref().map(|b| b.h().clone()) else { return };
            run(&st.win, async move { crate::actions::archive(vec![h]).await });
            leave(&st.win);
        });
    }
    {
        let st = st.clone();
        delete_btn.connect_clicked(move |_| {
            let Some(h) = st.body.borrow().as_ref().map(|b| b.h().clone()) else { return };
            let st2 = st.clone();
            let go = move || {
                let h = h.clone();
                let w = st2.win.clone();
                rt::spawn_local(async move {
                    match rt::run(async move { crate::actions::delete(vec![h]).await }).await {
                        Ok(left) => ask_for_good(&w, left),
                        Err(e) => w.toast(&e.message()),
                    }
                });
                leave(&st2.win);
            };
            if prefs::load().confirm_delete {
                confirm(st.win.widget(), t("Delete this message?"), t("It goes to the Trash folder, or is deleted for good if it's already there."), t("Delete"), true, go);
            } else {
                go();
            }
        });
    }
    {
        let st = st.clone();
        more_btn.connect_clicked(move |_| more(&st));
    }
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&h.hb);
    let page = scrolled(&content);
    stays(&page);
    tv.set_content(Some(&page));
    let page = adw::NavigationPage::builder().title(t("Message")).child(&tv).build();
    let buttons = [more_btn, delete_btn, archive_btn, flag_btn];
    load(&st, buttons);
    page
}

fn run(win: &Window, fut: impl std::future::Future<Output = Result<(), MailError>> + Send + 'static) {
    let w = win.clone();
    rt::spawn_local(async move {
        if let Err(e) = rt::run(fut).await {
            w.toast(&e.message());
        }
    });
}

fn set_flag_icon(st: &State) {
    let flagged = st.body.borrow().as_ref().is_some_and(|b| b.h().flagged);
    st.flag_btn.set_icon_name(if flagged { "mailctrl-flag-filled-symbolic" } else { "mailctrl-flag-symbolic" });
    st.flag_btn.set_tooltip_text(Some(if flagged { t("Unflag") } else { t("Flag") }));
}

fn load(st: &Rc<State>, buttons: [gtk::Button; 4]) {
    clear(&st.content);
    let listed = cache::header(&st.account, &st.folder, st.uid);
    // Subject and sender straight away, from the list on the phone, while the message downloads.
    if let Some(h) = &listed {
        st.content.append(&subject_label(h));
        st.content.append(&sender_row(h, None));
    }
    st.content.append(&spinner());
    let st2 = st.clone();
    rt::spawn_local(async move {
        let p = prefs::load();
        let (a, f, u, l) = (st2.account.clone(), st2.folder.clone(), st2.uid, listed.clone());
        let r = rt::run(async move { client::open(&a, &f, u, p.mark_read_on_open, l).await }).await;
        match r {
            Ok(body) => {
                if body.h().seen {
                    cache::set_flags(&st2.account, &st2.folder, &[st2.uid], Some(true), None, None);
                }
                crate::bg::withdraw_message(body.h());
                // Pictures load by themselves only when you chose that: for all mail, or for this sender.
                st2.auto_remote.set(p.remote_content == RemoteContent::Always || (body.has_remote_content && lists::pictures_allowed(body.h().from.as_ref().map(|a| a.email.as_str()))));
                LAST_OPENED.with(|l| l.replace(Some(body.clone())));
                st2.body.replace(Some(body));
                for b in &buttons {
                    b.set_sensitive(true);
                }
                set_flag_icon(&st2);
                show(&st2);
                crypt(&st2);
            }
            Err(e) => {
                clear(&st2.content);
                let page = adw::StatusPage::builder().icon_name("dialog-warning-symbolic").title(t("Couldn't load this")).description(glib::markup_escape_text(&e.message())).build();
                let b = pill(t("Retry"), true, {
                    let st3 = st2.clone();
                    let bs = buttons.clone();
                    move |_| load(&st3, bs.clone())
                });
                b.set_halign(gtk::Align::Center);
                page.set_child(Some(&b));
                st2.content.append(&page);
            }
        }
    });
}

/// Decrypts and checks signatures once the message is there, and again after a key was unlocked or imported.
fn crypt(st: &Rc<State>) {
    let Some(body) = st.body.borrow().clone() else { return };
    if body.pgp.is_none() {
        return;
    }
    let working = hbox(10);
    working.append(&adw::Spinner::new());
    working.append(&label(t("Decrypting and checking…"), &["dim-label", "caption"]));
    st.content.insert_child_after(&working, st.content.first_child().and_then(|c| c.next_sibling()).as_ref());
    let key = st.opened_key.borrow().clone();
    let st2 = st.clone();
    rt::spawn_local(async move {
        let b2 = body.clone();
        let v = rt::run(async move { service::read(&b2, key.as_ref()) }).await;
        // S/MIME: the certificate of someone whose signature checks out, that the phone trusts and that's for
        // the sender's own address, is kept by itself (others only when you tap Keep).
        let mut v = v;
        if let Some(sig) = v.smime_signature.clone() {
            let from = body.h().from.as_ref().map(|a| a.email.trim().to_lowercase());
            if let (Some(cert), Some(signer)) = (sig.offer.clone(), sig.signer.clone()) {
                if sig.trusted && from.as_ref().is_some_and(|f| signer.emails.contains(f)) && !signer.expired(crate::mail::now_ms()) {
                    service::keep_cert(&cert);
                    if let Some(s) = v.smime_signature.as_mut() {
                        s.offer = None;
                    }
                }
            }
        }
        if let Some(inner) = v.inner.clone() {
            client::keep_decrypted(&st2.account, &st2.folder, st2.uid, inner);
        }
        if v.body.decrypted || v.unwrapped {
            // An encrypted subject: the list shows the real one from now on (kept encrypted on the phone).
            let real = v.body.h().subject.clone();
            if !real.trim().is_empty() && real != body.h().subject {
                cache::reveal_subject(&st2.account, &st2.folder, st2.uid, &real);
            }
        }
        let locked = v.locked.clone();
        st2.view.replace(Some(v));
        // (After a key was opened too: what else stands in the message is only shown when asked for.)
        st2.everything.set(false);
        st2.remote.set(false);
        remember(&st2);
        show(&st2);
        // For checking on a device: MAILCTRL_PASSPHRASE unlocks the key by itself.
        if let (Some(info), true) = (locked, crate::hook!("MAILCTRL_PASSPHRASE").ok().is_some()) {
            let st3 = st2.clone();
            crate::ui::pgp::passphrase_dialog(&st2.win, &info, move |k| {
                st3.opened_key.replace(Some(k));
                crypt(&st3);
            });
        }
    });
}

/// A tap on a message gives its text the focus, and GTK brings a text taller than the page into sight by its end. So the
/// page follows the focus for a keyboard only, not for a finger or a mouse.
fn stays(page: &gtk::ScrolledWindow) {
    use gtk::gdk::EventType as E;
    let Some(v) = page.child().and_downcast::<gtk::Viewport>() else { return };
    let c = gtk::EventControllerLegacy::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
    c.connect_event(move |_, e| {
        match e.event_type() {
            E::TouchBegin | E::ButtonPress => v.set_scroll_to_focus(false),
            // Once the tap has been dealt with.
            E::TouchEnd | E::TouchCancel | E::ButtonRelease => {
                let v = v.clone();
                glib::idle_add_local_once(move || v.set_scroll_to_focus(true));
            }
            _ => {}
        }
        glib::Propagation::Proceed
    });
    page.add_controller(c);
}

fn subject_label(h: &MessageHeader) -> gtk::Label {
    let s = if h.subject.trim().is_empty() { t("(no subject)").to_string() } else { h.subject.clone() };
    let l = label(&s, &["msg-subject"]);
    l.set_selectable(true);
    l
}

fn sender_row(h: &MessageHeader, on_toggle: Option<Rc<dyn Fn()>>) -> gtk::Widget {
    let row = hbox(12);
    let from = h.from.clone();
    let name = from.as_ref().map(|a| a.display()).unwrap_or_else(|| t("Unknown sender").into());
    row.append(&fmt::avatar(&name, from.as_ref().map(|a| a.email.as_str()).unwrap_or("?"), "big"));
    let col = vbox(2);
    col.set_hexpand(true);
    col.append(&gtk::Label::builder().label(&name).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).css_classes(["heading"]).build());
    col.append(&gtk::Label::builder().label(from.as_ref().map(|a| a.email.clone()).unwrap_or_default()).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::Char).css_classes(["data"]).build());
    row.append(&col);
    let date = || gtk::Label::builder().label(fmt::full_time(h.date)).css_classes(["caption", "inactive"]).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar);
    let beside = date().max_width_chars(14).justify(gtk::Justification::Right).build();
    row.append(&beside);
    // In large text the date stands under the sender, whose name and address would be cut beside it.
    let under = date().xalign(0.0).visible(false).build();
    col.append(&under);
    crate::ui::fit::when_sized(&row, move |_, width| {
        beside.set_visible(true); // (measured as 0 while hidden)
        // (110: the picture, the gaps and the page's margins.)
        let small = (width - 110 - beside.measure(gtk::Orientation::Horizontal, -1).1) * 5 < width * 2;
        beside.set_visible(!small);
        under.set_visible(small);
    });
    match on_toggle {
        Some(f) => {
            let b = gtk::Button::builder().child(&row).css_classes(["flat"]).build();
            b.connect_clicked(move |_| f());
            b.upcast()
        }
        None => row.upcast(),
    }
}

fn address_line(title: &str, list: &[Address]) -> gtk::Box {
    let r = hbox(8);
    r.append(&gtk::Label::builder().label(title.to_uppercase()).css_classes(["field-label"]).valign(gtk::Align::Start).xalign(0.0).build());
    let l = label(&list.iter().map(|a| a.full()).collect::<Vec<_>>().join("\n"), &["data"]);
    l.set_selectable(true);
    l.set_hexpand(true);
    r.append(&l);
    r
}

/// One status line (Banner in PgpBanners.kt): an icon, what it means, and an action when there's one.
fn banner(icon: &str, problem: bool, title: &str, detail: Option<&str>, action: Option<(&str, Rc<dyn Fn()>)>) -> gtk::Box {
    let b = hbox(12);
    b.add_css_class("sig-line");
    if problem {
        b.add_css_class("problem");
    }
    let i = gtk::Image::from_icon_name(icon);
    if !problem {
        i.add_css_class("accent-text");
    }
    i.set_valign(gtk::Align::Center);
    b.append(&i);
    let col = vbox(2);
    col.set_hexpand(true);
    col.append(&label(title, &[]));
    if let Some(d) = detail.filter(|d| !d.trim().is_empty()) {
        col.append(&label(d, if problem { &["caption"] } else { &["caption", "dim-label"] }));
    }
    b.append(&col);
    if let Some((text, f)) = action {
        let btn = gtk::Button::builder().label(text).css_classes(["flat", "accent-text"]).valign(gtk::Align::Center).build();
        btn.connect_clicked(move |_| f());
        b.append(&btn);
    }
    b
}

fn banners(st: &Rc<State>, v: &PgpView, from: Option<&Address>) -> Vec<gtk::Box> {
    let mut out = vec![];
    if v.encrypted {
        if let Some(locked) = &v.locked {
            let (st2, info) = (st.clone(), locked.clone());
            out.push(banner(
                "channel-secure-symbolic",
                false,
                t("Encrypted"),
                Some(&f("Encrypted to your key {key}. Unlock it with its passphrase to read the message.", &[("key", &locked.primary_user_id())])),
                Some((t("Unlock"), Rc::new(move || {
                    let st3 = st2.clone();
                    crate::ui::pgp::passphrase_dialog(&st2.win, &info, move |k| {
                        st3.opened_key.replace(Some(k));
                        crypt(&st3);
                    });
                }))),
            ));
        } else if let Some(e) = &v.error {
            out.push(banner("channel-secure-symbolic", true, t("Encrypted"), Some(e), None));
        } else if !(v.part_encrypted && v.whole.is_some() && st.everything.get()) {
            // (With what stood around it on screen too, "only you can read it" isn't true of all of it.)
            out.push(banner("channel-secure-symbolic", false, t("Encrypted"), Some(if v.smime { t("Decrypted with your S/MIME certificate. The subject was not encrypted.") } else { t("Decrypted on this phone. Only you and the recipients can read it.") }), None));
        }
    } else if let Some(e) = &v.error {
        out.push(banner("dialog-error-symbolic", true, t("OpenPGP problem"), Some(e), None));
    }
    if v.whole.is_some() && st.everything.get() {
        if !v.good() {
            out.push(banner("dialog-warning-symbolic", false, t("Not encrypted as a whole"), Some(t("Only a part of this message was encrypted. What you see now is all of it, also what anyone on the way could read or change.")), everything(st, t("Encrypted part only"), false)));
            return out;
        }
        if v.part_encrypted {
            out.push(banner("dialog-warning-symbolic", false, t("Not encrypted as a whole"), Some(t("Only a part of this message was encrypted. What you see now is all of it, also what anyone on the way could read or change.")), None));
        }
        out.push(banner("dialog-warning-symbolic", false, t("Not signed as a whole"), Some(t("Only a part of this message is signed. What you see now is all of it, also what nobody signed.")), everything(st, t("Signed part only"), false)));
        return out;
    }
    let from_email = from.map(|a| a.email.trim().to_lowercase());
    if let Some(sig) = &v.signature {
        let (title, detail, problem) = service::describe(sig, from_email.as_deref());
        let mut detail = detail;
        if sig.status == SigStatus::Valid {
            let fp = sig.signer_fingerprint.as_deref().map(short_fingerprint);
            detail = match (fp, detail) {
                (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
                (a, b) => a.or(b),
            };
        }
        let lookup: Option<(&str, Rc<dyn Fn()>)> = if sig.status == SigStatus::UnknownKey && prefs::load().wkd_lookup {
            from_email.clone().map(|e| {
                let st2 = st.clone();
                (t("Look up"), Rc::new(move || {
                    let st3 = st2.clone();
                    crate::ui::pgp::wkd_lookup(&st2.win, &e, move || crypt(&st3));
                }) as Rc<dyn Fn()>)
            })
        } else {
            None
        };
        let icon = match (sig.status, problem) {
            (SigStatus::Valid, false) => "object-select-symbolic",
            (SigStatus::UnknownKey, _) => "dialog-question-symbolic",
            _ => "dialog-warning-symbolic",
        };
        out.push(banner(icon, problem && sig.status != SigStatus::UnknownKey, &title, detail.as_deref(), lookup));
    }
    if let Some(sig) = &v.smime_signature {
        match sig.status {
            SmimeSigStatus::Valid => {
                let info = sig.signer.as_ref();
                let other = info.is_some_and(|i| from_email.as_ref().is_some_and(|f| !i.emails.contains(f)));
                let expired = info.is_some_and(|i| i.expired(crate::mail::now_ms()));
                let warn = !sig.trusted || other || expired;
                let mut detail = vec![];
                if let Some(i) = info {
                    if !i.emails.is_empty() {
                        detail.push(i.emails.join(", "));
                    }
                    detail.push(f("Issued by {issuer}", &[("issuer", &i.issuer)]));
                }
                if !sig.trusted {
                    detail.push(t("Your phone doesn't trust who issued this certificate, so it can't confirm who signed.").into());
                }
                if other {
                    detail.push(f("The key is for {address}, not the sender's address", &[("address", &info.map(|i| i.emails.join(", ")).unwrap_or_default())]));
                }
                if expired {
                    detail.push(t("The certificate has expired.").into());
                }
                let keep: Option<(&str, Rc<dyn Fn()>)> = sig.offer.clone().filter(|_| !other).map(|cert| {
                    let st2 = st.clone();
                    (t("Keep"), Rc::new(move || {
                        service::keep_cert(&cert);
                        if let Some(v) = st2.view.borrow_mut().as_mut() {
                            if let Some(s) = v.smime_signature.as_mut() {
                                s.offer = None;
                            }
                        }
                        st2.win.toast(t("Certificate kept"));
                        show(&st2);
                    }) as Rc<dyn Fn()>)
                });
                out.push(banner(if warn { "dialog-warning-symbolic" } else { "object-select-symbolic" }, warn, &f("S/MIME signed by {name}", &[("name", &info.map(|i| i.name.clone()).unwrap_or_default())]), Some(&detail.join("\n")), keep));
            }
            SmimeSigStatus::NoCert => out.push(banner("dialog-question-symbolic", false, t("Signed with S/MIME, not checked"), Some(t("The signer's certificate isn't in the message, so it can't be checked.")), None)),
            SmimeSigStatus::Unsupported => out.push(banner("dialog-question-symbolic", false, t("Signed with S/MIME, not checked"), Some(t("It's signed in a way MailCtrl can't check.")), None)),
            SmimeSigStatus::Bad => out.push(banner("dialog-error-symbolic", true, t("Bad signature"), Some(t("This message was changed after it was signed, or the signature is forged")), None)),
        }
    }
    if v.part_signed {
        out.push(banner("dialog-warning-symbolic", false, t("Not signed as a whole"), Some(t("Only a part of this message is signed. What you see now is all of it, also what nobody signed.")), None));
    }
    if v.whole.is_some() && !v.good() {
        out.push(banner("dialog-information-symbolic", false, t("Only the encrypted part is shown"), Some(t("There is more in this message that wasn't encrypted.")), everything(st, t("Show everything"), true)));
    } else if v.whole.is_some() {
        out.push(banner("dialog-information-symbolic", false, t("Only the signed part is shown"), Some(t("There is more in this message that nobody signed.")), everything(st, t("Show everything"), true)));
    }
    out
}

/// Switches between the signed part of a message and all of it.
fn everything<'a>(st: &Rc<State>, text: &'a str, on: bool) -> Option<(&'a str, Rc<dyn Fn()>)> {
    let st = st.clone();
    Some((text, Rc::new(move || {
        st.everything.set(on);
        remember(&st);
        show(&st);
    })))
}

/// What is on screen of the checked message is also what is answered and forwarded.
fn remember(st: &State) {
    if let Some(v) = st.view.borrow().as_ref().filter(|v| v.error.is_none() && v.locked.is_none()) {
        let b = v.whole.as_ref().filter(|_| st.everything.get()).map_or(&v.body, |w| w);
        LAST_OPENED.with(|l| l.replace(Some(b.clone())));
    }
}

/// Asks before leaving the app for a link, and shows where it really goes (links in mail can lie about that).
pub fn link_dialog(win: &Window, url: &str, account: Option<String>) {
    let lower = url.to_lowercase();
    let mail = lower.starts_with("mailto:");
    let web = lower.starts_with("http://") || lower.starts_with("https://");
    let host = if web { url.split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("").rsplit('@').next().unwrap_or("").to_string() } else { String::new() };
    let b = vbox(8);
    if web {
        b.append(&label(&host, &["heading"]));
    }
    let u = label(&url.chars().take(600).collect::<String>(), &["data"]);
    u.set_selectable(true);
    b.append(&u);
    if lower.starts_with("http://") {
        b.append(&label(t("This link isn't encrypted (http)."), &["error", "caption"]));
    }
    let d = adw::AlertDialog::new(Some(if mail { t("Write to this address?") } else { t("Open this link?") }), None);
    d.set_extra_child(Some(&b));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", if mail { t("Write") } else { t("Open") })]);
    d.set_response_enabled("ok", web || mail);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    let (w, url) = (win.clone(), url.to_string());
    d.connect_response(None, move |_, r| {
        if r != "ok" {
            return;
        }
        if mail {
            let mut req = crate::parse_mailto(&url);
            req.subject = crate::mail::without_control_chars(&req.subject);
            crate::ui::compose::open(&w, crate::ui::compose::Mode::Request2(req, account.clone()));
        } else {
            open_uri(w.widget(), &url);
        }
    });
    // (Else the focus goes back to the message when this closes, and the page jumps to the message's top.)
    gtk::prelude::GtkWindowExt::set_focus(win.widget(), gtk::Widget::NONE);
    d.present(Some(win.widget()));
}

fn section(title: &str) -> gtk::Label {
    gtk::Label::builder().label(title).css_classes(["section-label"]).xalign(0.0).margin_top(8).build()
}

/// Whether pictures from the internet load in [body]. The From of a mail proves nothing, so in one that was
/// encrypted only a tap counts, and where they could carry away what was encrypted, nothing does.
pub fn remote_allowed(body: &MessageBody, auto: bool, tapped: bool) -> bool {
    !body.no_remote && (tapped || auto && !body.decrypted)
}

/// When the button that had the focus goes, the focus goes to the first text and puts a text cursor in it: not here.
/// [untouched]: only when it is on a text of which nothing is selected.
fn no_text_cursor(c: &gtk::Box, untouched: bool) {
    let Some(r) = c.root() else { return };
    let Some(f) = r.focus().filter(|f| f.is_ancestor(c)) else { return };
    if !untouched || f.downcast_ref::<gtk::Label>().is_some_and(|l| l.selection_bounds().is_none()) {
        r.set_focus(None::<&gtk::Widget>);
    }
}

fn show(st: &Rc<State>) {
    let Some(orig) = st.body.borrow().clone() else { return };
    let view = st.view.borrow().clone();
    // The decrypted content, with the flags as they are now.
    let body = match &view {
        Some(v) => {
            let mut b = v.whole.as_ref().filter(|_| st.everything.get()).map_or_else(|| v.body.clone(), |w| (**w).clone());
            let mut h = orig.h().clone();
            h.subject = v.body.h().subject.clone();
            b.header = Some(h);
            b
        }
        None => orig.clone(),
    };
    let h = body.h().clone();
    let c = &st.content;
    no_text_cursor(c, false);
    clear(c);
    // Once more when a dialog that is closing now (a passphrase) has given the focus back.
    let c2 = c.clone();
    gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || no_text_cursor(&c2, true));
    c.append(&subject_label(&h));
    let st2 = st.clone();
    c.append(&sender_row(&h, Some(Rc::new(move || {
        st2.details.set(!st2.details.get());
        show(&st2);
    }))));
    if st.details.get() {
        let d = vbox(4);
        d.append(&address_line(t("To"), &h.to));
        if !body.cc.is_empty() {
            d.append(&address_line(t("Cc"), &body.cc));
        }
        if !body.bcc.is_empty() {
            d.append(&address_line(t("Bcc"), &body.bcc));
        }
        if !body.reply_to.is_empty() {
            d.append(&address_line(t("Reply-to"), &body.reply_to));
        }
        c.append(&d);
    } else {
        let to: Vec<String> = h.to.iter().chain(&body.cc).map(|a| a.display()).collect();
        c.append(&label(&f("to {list}", &[("list", &if to.is_empty() { "—".to_string() } else { to.join(", ") })]), &["caption", "dim-label"]));
    }
    if body.pgp.is_some() && view.is_none() {
        let working = hbox(10);
        working.append(&adw::Spinner::new());
        working.append(&label(t("Decrypting and checking…"), &["dim-label", "caption"]));
        c.append(&working);
    }
    if let Some(v) = &view {
        for b in banners(st, v, orig.h().from.as_ref()) {
            c.append(&b);
        }
    }
    if let Some(offer) = service::autocrypt_offer(&orig) {
        let st2 = st.clone();
        let mut detail = vec![offer.info.primary_user_id(), short_fingerprint(&offer.info.fingerprint)];
        if offer.replaces {
            detail.push(t("You have a different key for this address").into());
        }
        let o2 = offer.clone();
        c.append(&banner("mailctrl-key-symbolic", false, t("The sender's key is in this message"), Some(&detail.join("\n")), Some((t("Import"), Rc::new(move || {
            let st3 = st2.clone();
            crate::ui::pgp::import_dialog(&st2.win, vec![o2.key.clone()], o2.replaces, move || crypt(&st3));
        })))));
    }
    let remote = remote_allowed(&body, st.auto_remote.get(), st.remote.get());
    if body.has_remote_content && body.no_remote {
        let row = hbox(10);
        row.add_css_class("remote-banner");
        let i = gtk::Image::from_icon_name("image-x-generic-symbolic");
        i.add_css_class("dim-label");
        row.append(&i);
        let l = label(t("Pictures from the internet stay blocked here: loading them could give away what was encrypted."), &["caption", "dim-label"]);
        l.set_hexpand(true);
        row.append(&l);
        c.append(&row);
    } else if body.has_remote_content && !remote {
        let rb = vbox(4);
        rb.add_css_class("remote-banner");
        let row = hbox(10);
        let i = gtk::Image::from_icon_name("image-x-generic-symbolic");
        i.add_css_class("dim-label");
        row.append(&i);
        let l = label(t("Pictures and content from the internet are blocked, so the sender can't see that you opened this."), &["caption", "dim-label"]);
        l.set_hexpand(true);
        row.append(&l);
        let st2 = st.clone();
        let load_btn = gtk::Button::builder().label(t("Load")).css_classes(["flat", "accent-text"]).valign(gtk::Align::Center).build();
        load_btn.connect_clicked(move |_| {
            st2.remote.set(true);
            show(&st2);
        });
        row.append(&load_btn);
        rb.append(&row);
        // Opt-in, per sender: nothing loads by itself until you tap this for someone.
        if let Some(email) = h.from.as_ref().map(|a| a.email.clone()).filter(|e| !e.is_empty() && !body.decrypted) {
            let st2 = st.clone();
            let always = gtk::Button::builder().label(t("Always from this sender")).css_classes(["flat", "accent-text"]).halign(gtk::Align::End).build();
            always.connect_clicked(move |_| {
                lists::set_picture_sender(&email, true);
                st2.remote.set(true);
                show(&st2);
            });
            rb.append(&always);
        }
        c.append(&rb);
    }
    let on_link: Rc<dyn Fn(String)> = {
        let (w, a) = (st.win.clone(), st.account.clone());
        Rc::new(move |u: String| link_dialog(&w, &u, Some(a.clone())))
    };
    let dark_mode = adw::StyleManager::default().is_dark();
    let p = prefs::load();
    let dark = p.dark_messages && !st.original_colours.get() && dark_mode;
    let width = st.win.widget().width();
    // One part of the message: each page of it is a view of its own.
    let part = |text: Option<&str>, html: &[String], images: &std::collections::HashMap<String, (String, Vec<u8>)>, files: Vec<Attachment>| {
        for page in html {
            let opts = crate::ui::htmlview::RenderOpts { dark, remote, inline_images: images.clone() };
            c.append(&crate::ui::htmlview::render(&crate::mail::html_doc::convert(page), &opts, width, on_link.clone()));
        }
        if html.is_empty() && (text.is_some() || files.is_empty()) {
            c.append(&crate::ui::htmlview::render_text(text.unwrap_or_default().trim_end(), on_link.clone()));
        }
        if !files.is_empty() {
            c.append(&section(&plural(files.len() as i64, "{n} attachment", "{n} attachments", &[]).to_uppercase()));
            for a in files {
                c.append(&attachment_row(st, a));
            }
        }
    };
    match &body.apart {
        // What wasn't encrypted and what was, each under its own title.
        Some(a) => {
            for (title, s) in [(t("Not encrypted"), &a.0), (t("Encrypted"), &a.1)] {
                if !s.is_empty() {
                    c.append(&section(&title.to_uppercase()));
                    part(s.text.as_deref(), &s.html, &s.inline_images, crate::mail::files(&s.attachments, &s.inline_images, &s.html));
                }
            }
        }
        None => part(body.text.as_deref(), &body.html, &body.inline_images, body.files()),
    }
    let buttons = hbox(8);
    buttons.set_homogeneous(true);
    buttons.set_margin_top(12);
    let mk = |text: &str, icon: &str, mode: &'static str| {
        let st2 = st.clone();
        let b = button(text, Some(icon), move |_| {
            use crate::ui::compose::{Mode, ReplyKind};
            let kind = match mode {
                "reply" => ReplyKind::Reply,
                "all" => ReplyKind::ReplyAll,
                _ => ReplyKind::Forward,
            };
            crate::ui::compose::open(&st2.win, Mode::Reply { kind, account: st2.account.clone(), folder: st2.folder.clone(), uid: st2.uid });
        });
        b
    };
    buttons.append(&mk(t("Reply"), "mail-reply-sender-symbolic", "reply"));
    if h.to.len() + body.cc.len() > 1 {
        buttons.append(&mk(t("Reply all"), "mail-reply-all-symbolic", "all"));
    }
    buttons.append(&mk(t("Forward"), "mail-forward-symbolic", "fwd"));
    // (Below each other, their words whole, where they don't fit side by side: large text.)
    let mut b = buttons.first_child();
    while let Some(x) = b {
        if let Some(c) = x.downcast_ref::<gtk::Button>().and_then(|b| b.child()).and_downcast::<adw::ButtonContent>() {
            c.set_can_shrink(false);
        }
        b = x.next_sibling();
    }
    crate::ui::fit::row(&buttons);
    c.append(&buttons);
}

/// An attachment: tap opens it in another app; open with (share) or save it with the buttons.
fn attachment_row(st: &Rc<State>, a: Attachment) -> gtk::Widget {
    let row = hbox(8);
    row.add_css_class("attachment");
    let icon = gtk::Image::from_icon_name("mail-attachment-symbolic");
    icon.add_css_class("dim-label");
    row.append(&icon);
    let col = vbox(0);
    col.set_hexpand(true);
    col.append(&gtk::Label::builder().label(&a.name).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build());
    let meta: Vec<String> = [a.mime_type.clone(), fmt::attachment_size(a.size)].into_iter().filter(|s| !s.is_empty()).collect();
    col.append(&gtk::Label::builder().label(meta.join(" · ")).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["data"]).build());
    let open_btn = gtk::Button::builder().child(&col).css_classes(["flat"]).hexpand(true).build();
    row.append(&open_btn);
    let busy = Rc::new(Cell::new(false));
    let with_file = {
        let (st, a, busy, icon) = (st.clone(), a.clone(), busy.clone(), icon.clone());
        Rc::new(move |f: Box<dyn Fn(std::path::PathBuf)>| {
            if busy.replace(true) {
                return;
            }
            icon.set_icon_name(Some("content-loading-symbolic"));
            let (st2, a2, busy, icon) = (st.clone(), a.clone(), busy.clone(), icon.clone());
            rt::spawn_local(async move {
                let (acc, fol, uid) = (st2.account.clone(), st2.folder.clone(), st2.uid);
                let r = rt::run(async move { client::download(&acc, &fol, uid, &a2).await }).await;
                busy.set(false);
                icon.set_icon_name(Some("mail-attachment-symbolic"));
                match r {
                    Ok(p) => f(p),
                    Err(e) => st2.win.toast_long(&e.message()),
                }
            });
        })
    };
    {
        let (wf, w) = (with_file.clone(), st.win.clone());
        open_btn.connect_clicked(move |_| {
            let w = w.clone();
            wf(Box::new(move |p| {
                crate::data::lock::expect_return();
                let file = gio::File::for_path(&p);
                let w2 = w.clone();
                gtk::FileLauncher::new(Some(&file)).launch(Some(w.widget()), gio::Cancellable::NONE, move |r| {
                    if r.is_err() {
                        w2.toast(t("No app on this phone can open this file"));
                    }
                });
            }));
        });
    }
    if looks_like_key(&a.name, &a.mime_type) {
        let (wf, w) = (with_file.clone(), st.win.clone());
        let st2 = st.clone();
        let b = gtk::Button::builder().icon_name("mailctrl-key-symbolic").tooltip_text(t("Import key")).css_classes(["flat", "accent-text"]).valign(gtk::Align::Center).build();
        b.connect_clicked(move |_| {
            let (w, st3) = (w.clone(), st2.clone());
            wf(Box::new(move |p| {
                let bytes = std::fs::read(&p).unwrap_or_default();
                if let Some(d) = p.parent() {
                    let _ = std::fs::remove_dir_all(d);
                }
                match pe::read_keys(&bytes) {
                    Ok(keys) if !keys.is_empty() => {
                        let st4 = st3.clone();
                        crate::ui::pgp::import_dialog(&w, keys, false, move || crypt(&st4));
                    }
                    _ => w.toast_long(t("No OpenPGP key in this file")),
                }
            }));
        });
        row.append(&b);
    }
    // Share: there's no share sheet on Phosh; "Open with" lets you hand it to any app.
    let (wf, w) = (with_file.clone(), st.win.clone());
    let share = gtk::Button::builder().icon_name("send-to-symbolic").tooltip_text(t("Share")).css_classes(["flat"]).valign(gtk::Align::Center).build();
    share.connect_clicked(move |_| {
        let w = w.clone();
        wf(Box::new(move |p| {
            crate::data::lock::expect_return();
            let file = gio::File::for_path(&p);
            let l = gtk::FileLauncher::new(Some(&file));
            l.set_always_ask(true);
            let w2 = w.clone();
            l.launch(Some(w.widget()), gio::Cancellable::NONE, move |r| {
                if r.is_err() {
                    w2.toast(t("No app on this phone can open this file"));
                }
            });
        }));
    });
    row.append(&share);
    let (wf, w, name) = (with_file.clone(), st.win.clone(), a.name.clone());
    let save = gtk::Button::builder().icon_name("document-save-symbolic").tooltip_text(t("Save")).css_classes(["flat"]).valign(gtk::Align::Center).build();
    save.connect_clicked(move |_| {
        let (w, name) = (w.clone(), name.clone());
        wf(Box::new(move |p| save_file(&w, &p, &name)));
    });
    row.append(&save);
    row.upcast()
}

/// Lets you pick where to save a file, and copies it there.
pub fn save_file(w: &Window, from: &std::path::Path, name: &str) {
    crate::data::lock::expect_return();
    let d = gtk::FileDialog::builder().initial_name(name).build();
    let (w2, from) = (w.clone(), from.to_path_buf());
    d.save(Some(w.widget()), gio::Cancellable::NONE, move |r| {
        if let Ok(f) = r {
            if let Some(dest) = f.path() {
                // (An older file there stays whole until the new one is.)
                let ok = std::fs::read(&from).and_then(|b| crate::data::save_as::write(&dest, &b)).is_ok();
                w2.toast(if ok { t("Saved") } else { t("Couldn't save the file") });
            }
        }
    });
}

fn more(st: &Rc<State>) {
    let Some(body) = st.body.borrow().clone() else { return };
    let h = body.h().clone();
    let mut acts: Vec<(&str, &str, Rc<dyn Fn()>)> = vec![];
    {
        let (st2, h2) = (st.clone(), h.clone());
        acts.push(("mailctrl-mark-unread-symbolic", t("Mark as unread"), Rc::new(move || {
            let h3 = h2.clone();
            run(&st2.win, async move { crate::actions::set_seen(vec![h3], false).await });
            leave(&st2.win);
        })));
    }
    {
        let (st2, h2) = (st.clone(), h.clone());
        acts.push(("folder-symbolic", t("Move to…"), Rc::new(move || {
            let (st3, h3) = (st2.clone(), h2.clone());
            crate::ui::list::folder_picker(&st2.win, &h2.account_id, [h2.folder.clone()].into_iter().collect(), move |target| {
                let h4 = h3.clone();
                run(&st3.win, async move { crate::actions::move_to(vec![h4], target.full_name).await });
                leave(&st3.win);
            });
        })));
    }
    {
        let (st2, h2) = (st.clone(), h.clone());
        acts.push(("mailctrl-snooze-symbolic", t("Snooze"), Rc::new(move || {
            let (st3, h3) = (st2.clone(), h2.clone());
            crate::ui::when::pick(&st2.win, t("Snooze"), move |until| {
                match crate::actions::snooze(std::slice::from_ref(&h3), until) {
                    Ok(()) => leave(&st3.win),
                    Err(why) => st3.win.toast_long(why),
                }
            });
        })));
    }
    if crate::actions::can_junk(&h.account_id, &h.folder) {
        let (st2, h2) = (st.clone(), h.clone());
        acts.push(("mail-mark-junk-symbolic", t("Move to Junk"), Rc::new(move || {
            let h3 = h2.clone();
            run(&st2.win, async move { crate::actions::junk(vec![h3]).await });
            leave(&st2.win);
        })));
    }
    if let Some(link) = body.unsubscribe.clone() {
        let st2 = st.clone();
        acts.push(("mail-mark-junk-symbolic", t("Unsubscribe"), Rc::new(move || link_dialog(&st2.win, &link, Some(st2.account.clone())))));
    }
    if let Some(sender) = h.from.as_ref().map(|a| a.email.trim().to_lowercase()).filter(|s| lists::picture_senders().contains(s)) {
        acts.push(("image-x-generic-symbolic", t("Stop always loading this sender's pictures"), Rc::new(move || lists::set_picture_sender(&sender, false))));
    }
    if !body.html.is_empty() && prefs::load().dark_messages && adw::StyleManager::default().is_dark() {
        let st2 = st.clone();
        let orig = st.original_colours.get();
        acts.push(("mailctrl-contrast-symbolic", if orig { t("Show dark") } else { t("Show original colours") }, Rc::new(move || {
            st2.original_colours.set(!orig);
            show(&st2);
        })));
    }
    let subject = if h.subject.trim().is_empty() { t("(no subject)").to_string() } else { h.subject.clone() };
    crate::ui::list::action_sheet(&st.win, &subject, h.from.as_ref().map(|a| a.display()).as_deref(), acts);
}
