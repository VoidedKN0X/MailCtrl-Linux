// SPDX-License-Identifier: GPL-3.0-only
//! Writing a message (ComposeScreen.kt): new, an answer or a forward, a saved draft, or a mailto: link or
//! files opened with MailCtrl. Unsent text is kept as a draft, encrypted on the phone.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::crypto::pgp_engine::UnlockedKey;
use crate::data::draft_files::{self, DraftFile};
use crate::data::drafts::{self, Draft};
use crate::data::{accounts, lists, pgpkeys, prefs, smimecerts};
use crate::i18n::{f, t};
use crate::mail::{Address, Attachment, MessageBody, OutgoingAttachment, PgpPayload, has_control_chars, without_control_chars};
use crate::rt;
use crate::ui::fmt;
use crate::ui::widgets::*;
use crate::ui::window::Window;

const MAX_TOTAL: u64 = draft_files::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Reply,
    ReplyAll,
    Forward,
}

pub enum Mode {
    New { account: Option<String>, to: Option<String> },
    Reply { kind: ReplyKind, account: String, folder: String, uid: u32 },
    Draft(String),
    /// A mailto: link or files opened with MailCtrl.
    Request(crate::ComposeRequest),
    /// A mailto: link tapped in a message of this account.
    Request2(crate::ComposeRequest, Option<String>),
}

/// Everything Compose starts with.
#[derive(Clone, Default)]
struct Start {
    account: String,
    draft_id: Option<String>,
    to: String,
    cc: String,
    bcc: String,
    subject: String,
    body: String,
    in_reply_to: Option<String>,
    references: Option<String>,
    reply_folder: Option<String>,
    reply_uid: Option<u32>,
    files: Vec<DraftFile>,
    /// Files to begin with, still to be copied.
    opened: Vec<std::path::PathBuf>,
    forwarded: Vec<Attachment>,
    forward_folder: Option<String>,
    forward_uid: Option<u32>,
    encrypt: bool,
    sign: bool,
    smime: bool,
    quotes_encrypted: bool,
    from: Option<String>,
}

/// A signature as it sits in a message: after the usual "-- " line.
fn signature_block(sig: &str) -> String {
    if sig.trim().is_empty() { String::new() } else { format!("\n\n-- \n{sig}") }
}

/// [body] with the signature of the address written from before replaced by the new one's.
fn swap_signature(body: &str, old: &str, new: &str) -> String {
    let (ob, nb) = (signature_block(old), signature_block(new));
    if ob == nb {
        body.to_string()
    } else if !ob.is_empty() && body.contains(&ob) {
        body.replacen(&ob, &nb, 1)
    } else if ob.is_empty() && body.trim().is_empty() {
        nb
    } else {
        body.to_string()
    }
}

fn prefixed(subject: &str, prefix: &str, existing: &[&str]) -> String {
    let s = subject.trim();
    if existing.iter().any(|e| s.to_lowercase().starts_with(e)) { s.to_string() } else { format!("{prefix}{s}") }
}

/// A name from a received message can hide a line break; it never goes into the recipient fields.
fn formatted(a: &Address) -> String {
    if a.name.trim().is_empty() { a.email.clone() } else { format!("{} <{}>", without_control_chars(&a.name.replace('"', "")), a.email) }
}

/// The message as plain text, for quoting: its text version, or the HTML version without the markup. What wasn't
/// encrypted next to what was is said to be that: who gets the answer can't see it any more.
fn plain_text(b: &MessageBody) -> String {
    let plain = |text: &Option<String>, html: &[String]| match text.as_ref().filter(|t| !t.trim().is_empty()) {
        Some(t) => t.trim_end().to_string(),
        None => html.iter().map(|h| crate::mail::html_doc::to_plain_text(h)).collect::<Vec<_>>().join("\n").trim_end().to_string(),
    };
    let Some(a) = &b.apart else { return plain(&b.text, &b.html) };
    let part = |title: &str, s: &crate::mail::mime::Shown| {
        let files: Vec<String> = crate::mail::files(&s.attachments, &s.inline_images, &s.html).iter().map(|a| without_control_chars(&a.name)).collect();
        let files = if files.is_empty() { String::new() } else { f("Attachments: {list}", &[("list", &files.join(", "))]) };
        [format!("[{title}]"), plain(&s.text, &s.html), files].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n")
    };
    format!("{}\n\n{}", part(t("This was not encrypted:"), &a.0), part(t("This was encrypted:"), &a.1))
}

fn valid_email(e: &str) -> bool {
    let Some((l, d)) = e.rsplit_once('@') else { return false };
    !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && !e.contains(char::is_whitespace) && !e.contains(['<', '>', ',', ';', '"'])
}

/// Reads "Name <a@b>, c@d" into addresses; None when one of them isn't an address.
pub fn parse_addresses(text: &str) -> Option<Vec<Address>> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut parts = vec![];
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ',' | ';' if !quoted => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    for p in parts {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        let (name, email) = match (p.rfind('<'), p.rfind('>')) {
            (Some(i), Some(j)) if j > i => (p[..i].trim().trim_matches('"').trim().to_string(), p[i + 1..j].trim().to_string()),
            _ => (String::new(), p.to_string()),
        };
        // A line break or other control character in an address or a name is never sent (header injection).
        if !valid_email(&email) || has_control_chars(&email) || has_control_chars(&name) {
            return None;
        }
        out.push(Address::new(&name, &email));
    }
    Some(out)
}

pub fn open(win: &Window, mode: Mode) {
    let all = accounts::all();
    if all.is_empty() {
        return;
    }
    let p = prefs::load();
    let fallback = |id: Option<&str>| -> String {
        id.filter(|id| all.iter().any(|a| a.id == *id))
            .map(String::from)
            .or_else(|| Some(p.default_account.clone()).filter(|id| all.iter().any(|a| a.id == *id)))
            .unwrap_or_else(|| all[0].id.clone())
    };
    match mode {
        Mode::New { account, to } => {
            let a = accounts::get(&fallback(account.as_deref())).unwrap();
            let s = Start { account: a.id.clone(), to: to.unwrap_or_default(), body: signature_block(&a.sender(None).signature), ..Default::default() };
            win.push(&form(win, s));
        }
        Mode::Request(req) => open_request(win, req, fallback(None)),
        Mode::Request2(req, acc) => open_request(win, req, fallback(acc.as_deref())),
        Mode::Draft(id) => {
            let Some(d) = drafts::get(&id) else { return };
            let typed = |text: &Option<String>, list: &[crate::mail::Address]| text.clone().unwrap_or_else(|| list.iter().map(formatted).collect::<Vec<_>>().join(", "));
            let s = Start {
                account: fallback(Some(&d.account_id)),
                draft_id: Some(d.id.clone()),
                to: typed(&d.to_text, &d.to),
                cc: typed(&d.cc_text, &d.cc),
                bcc: typed(&d.bcc_text, &d.bcc),
                subject: d.subject.clone(),
                body: d.body.clone(),
                in_reply_to: d.in_reply_to.clone(),
                references: d.references.clone(),
                reply_folder: d.reply_folder.clone(),
                reply_uid: d.reply_uid,
                files: d.files.clone(),
                forwarded: d.forwarded.clone(),
                forward_folder: d.forward_folder.clone(),
                forward_uid: d.forward_uid,
                encrypt: d.encrypt,
                sign: d.sign,
                smime: d.smime,
                from: d.from.clone(),
                ..Default::default()
            };
            win.push(&form(win, s));
        }
        Mode::Reply { kind, account, folder, uid } => {
            let w = win.clone();
            let Some(a) = accounts::get(&account) else { return };
            rt::spawn_local(async move {
                let original = match crate::ui::message::last_opened(&account, &folder, uid) {
                    Some(b) => b,
                    None => {
                        let (a2, f2) = (account.clone(), folder.clone());
                        match rt::run(async move { crate::mail::client::open(&a2, &f2, uid, false, None).await }).await {
                            Ok(b) => b,
                            Err(e) => {
                                w.toast(&e.message());
                                return;
                            }
                        }
                    }
                };
                let s = reply_start(&a, &original, kind, &folder, uid);
                w.push(&form(&w, s));
            });
        }
    }
}

fn open_request(win: &Window, req: crate::ComposeRequest, account: String) {
    let a = accounts::get(&account).unwrap();
    let s = Start {
        account: a.id.clone(),
        to: req.to.join(", "),
        cc: req.cc.join(", "),
        bcc: req.bcc.join(", "),
        // From a "mailto:" link or another app: line breaks and the like become spaces.
        subject: without_control_chars(&req.subject),
        body: format!("{}{}", req.body, signature_block(&a.sender(None).signature)),
        opened: req.files,
        ..Default::default()
    };
    win.push(&form(win, s));
}

fn reply_start(a: &accounts::Account, original: &MessageBody, kind: ReplyKind, folder: &str, uid: u32) -> Start {
    let h = original.h();
    let quoted_text = plain_text(original);
    // An encrypted message is answered (and forwarded) encrypted, when the account has a key.
    let was_encrypted = original.decrypted || matches!(original.pgp, Some(PgpPayload::Encrypted(_)) | Some(PgpPayload::InlineEncrypted(_)) | Some(PgpPayload::SmimeEncrypted(_)));
    let was_smime = original.smime_encrypted || matches!(original.pgp, Some(PgpPayload::SmimeEncrypted(_)));
    let use_smime = was_smime && a.smime_cert.is_some();
    let secure = was_encrypted && (use_smime || (!was_smime && a.pgp_key.is_some()));
    // Written to one of your identities: answered (and forwarded) from that address, with its signature.
    let from = h.to.iter().chain(&original.cc).find(|x| a.is_own(&x.email)).map(|x| x.email.clone()).filter(|e| !e.eq_ignore_ascii_case(&a.email));
    let signature = signature_block(&a.sender(from.as_deref()).signature);
    if kind == ReplyKind::Forward {
        let mut head = format!("\n\n---------- {} ----------\n", t("Forwarded message"));
        head.push_str(&format!("{}: {}\n", t("From"), h.from.as_ref().map(formatted).unwrap_or_default()));
        head.push_str(&format!("{}: {}\n", t("Date"), fmt::full_time(h.date)));
        head.push_str(&format!("{}: {}\n", t("Subject"), h.subject));
        head.push_str(&format!("{}: {}\n", t("To"), h.to.iter().map(formatted).collect::<Vec<_>>().join(", ")));
        if !original.cc.is_empty() {
            head.push_str(&format!("{}: {}\n", t("Cc"), original.cc.iter().map(formatted).collect::<Vec<_>>().join(", ")));
        }
        head.push('\n');
        return Start {
            account: a.id.clone(),
            subject: prefixed(&without_control_chars(&h.subject), "Fwd: ", &["fwd:", "fw:"]),
            body: format!("{signature}{head}{quoted_text}"),
            forwarded: original.files(),
            forward_folder: Some(folder.to_string()),
            forward_uid: Some(uid),
            encrypt: secure,
            sign: secure,
            smime: use_smime,
            quotes_encrypted: was_encrypted,
            from,
            ..Default::default()
        };
    }
    let reply_to: Vec<Address> = if original.reply_to.is_empty() { h.from.clone().into_iter().collect() } else { original.reply_to.clone() };
    // Answering your own sent message goes to its recipients again.
    let to: Vec<Address> = if h.from.as_ref().is_some_and(|x| a.is_own(&x.email)) { h.to.clone() } else { reply_to };
    let cc: Vec<Address> = if kind == ReplyKind::ReplyAll {
        h.to.iter().chain(&original.cc).filter(|x| !a.is_own(&x.email) && !to.iter().any(|y| y.email.eq_ignore_ascii_case(&x.email))).cloned().collect()
    } else {
        vec![]
    };
    let intro = f("On {date}, {name} wrote:", &[("date", &fmt::full_time(h.date)), ("name", &h.from.as_ref().map(|x| x.display()).unwrap_or_else(|| t("Unknown sender").into()))]);
    let quoted = quoted_text.trim_end().lines().map(|l| if l.starts_with('>') { format!(">{l}") } else { format!("> {l}") }).collect::<Vec<_>>().join("\n");
    let refs = [original.references.clone(), original.message_id.clone()].into_iter().flatten().collect::<Vec<_>>().join(" ").trim().to_string();
    Start {
        account: a.id.clone(),
        to: to.iter().map(formatted).collect::<Vec<_>>().join(", "),
        cc: cc.iter().map(formatted).collect::<Vec<_>>().join(", "),
        subject: prefixed(&without_control_chars(&h.subject), "Re: ", &["re:"]),
        body: format!("{signature}\n\n{intro}\n{quoted}"),
        in_reply_to: original.message_id.clone(),
        references: if refs.is_empty() { None } else { Some(refs) },
        reply_folder: Some(folder.to_string()),
        reply_uid: Some(uid),
        encrypt: secure,
        sign: secure,
        smime: use_smime,
        quotes_encrypted: was_encrypted,
        from,
        ..Default::default()
    }
}

struct Form {
    win: Window,
    start: Start,
    draft_id: String,
    account: RefCell<String>,
    from: RefCell<Option<String>>,
    to: gtk::Entry,
    cc: gtk::Entry,
    bcc: gtk::Entry,
    subject: gtk::Entry,
    body: gtk::TextView,
    files: RefCell<Vec<DraftFile>>,
    /// The attachments it began with.
    first_files: RefCell<Vec<DraftFile>>,
    /// Files that are being copied right now.
    adding: Cell<usize>,
    /// Where the files came from: the same one picked twice is added once.
    picked: RefCell<Vec<(std::path::PathBuf, String)>>,
    forwarded: RefCell<Vec<Attachment>>,
    encrypt: Cell<bool>,
    sign: Cell<bool>,
    smime_chosen: Cell<bool>,
    /// Sent or thrown away: nothing to keep as a draft when the screen closes.
    finished: Cell<bool>,
    /// A draft was kept from this screen, so it goes again when what was typed is taken back.
    kept: Cell<bool>,
    /// Keeps the draft a moment after the last key, in case MailCtrl is stopped or the phone goes off.
    keep_soon: RefCell<Option<glib::SourceId>>,
    files_box: gtk::Box,
    crypto_box: gtk::Box,
    from_label: gtk::Label,
    from_row: gtk::Widget,
    unencrypted_note: gtk::Label,
}

impl Form {
    fn body_text(&self) -> String {
        let b = self.body.buffer();
        b.text(&b.start_iter(), &b.end_iter(), false).to_string()
    }

    fn account(&self) -> Option<accounts::Account> {
        accounts::get(&self.account.borrow())
    }

    fn own_key(&self) -> Option<pgpkeys::StoredKey> {
        self.account().and_then(|a| a.pgp_key).and_then(|fp| pgpkeys::get(&fp)).filter(|k| k.info.secret)
    }

    fn own_cert(&self) -> Option<smimecerts::StoredCert> {
        self.account().and_then(|a| a.smime_cert).and_then(|fp| smimecerts::get(&fp)).filter(|c| c.own())
    }

    /// An account with only an S/MIME certificate uses S/MIME; with both, the S/MIME chip picks it.
    fn use_smime(&self) -> bool {
        match (self.own_cert().is_some(), self.own_key().is_some()) {
            (true, true) => self.smime_chosen.get(),
            (true, false) => true,
            (false, true) => false,
            _ => self.smime_chosen.get(),
        }
    }

    fn recipients(&self) -> Vec<String> {
        let mut v: Vec<String> = [&self.to, &self.cc, &self.bcc].iter().flat_map(|e| parse_addresses(&e.text()).unwrap_or_default()).map(|a| a.email.trim().to_lowercase()).collect();
        let mut seen = std::collections::HashSet::new();
        v.retain(|x| seen.insert(x.clone()));
        v
    }

    fn missing(&self) -> Vec<String> {
        if !self.encrypt.get() {
            return vec![];
        }
        let smime = self.use_smime();
        self.recipients().into_iter().filter(|e| if smime { smimecerts::for_email(e).is_empty() } else { pgpkeys::for_email(e).is_empty() }).collect()
    }

    fn draft(&self) -> Draft {
        let a = self.account();
        let smime = self.use_smime() && (self.encrypt.get() || self.sign.get());
        Draft {
            id: self.draft_id.clone(),
            account_id: self.account.borrow().clone(),
            to: parse_addresses(&self.to.text()).unwrap_or_default(),
            cc: parse_addresses(&self.cc.text()).unwrap_or_default(),
            bcc: parse_addresses(&self.bcc.text()).unwrap_or_default(),
            subject: self.subject.text().to_string(),
            body: self.body_text(),
            in_reply_to: self.start.in_reply_to.clone(),
            references: self.start.references.clone(),
            reply_folder: self.start.reply_folder.clone(),
            reply_uid: self.start.reply_uid,
            encrypt: self.encrypt.get(),
            sign: self.sign.get(),
            smime,
            from: a.map(|a| a.sender(self.from.borrow().as_deref()).email).filter(|e| !self.account().is_some_and(|a| a.email.eq_ignore_ascii_case(e))),
            updated: crate::mail::now_ms(),
            // An address that isn't finished stays as it was typed.
            to_text: unfinished(&self.to),
            cc_text: unfinished(&self.cc),
            bcc_text: unfinished(&self.bcc),
            files: self.files.borrow().clone(),
            files_kept: true,
            forwarded: self.forwarded.borrow().clone(),
            forward_folder: self.start.forward_folder.clone(),
            forward_uid: self.start.forward_uid,
        }
    }

    /// Unsent text is kept as a draft, once you've written something (not just opened a reply).
    fn typed(self: &Rc<Self>) {
        if let Some(id) = self.keep_soon.take() {
            id.remove();
        }
        let me = Rc::downgrade(self);
        self.keep_soon.replace(Some(glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
            if let Some(me) = me.upgrade() {
                me.keep_soon.take();
                me.keep();
            }
        })));
    }

    fn keep(&self) {
        if self.finished.get() {
            return;
        }
        let s = &self.start;
        let changed = self.to.text() != s.to || self.cc.text() != s.cc || self.bcc.text() != s.bcc || self.subject.text() != s.subject || self.body_text() != s.body
            || *self.files.borrow() != *self.first_files.borrow() || *self.forwarded.borrow() != s.forwarded;
        if changed || s.draft_id.is_some() {
            let before = drafts::is_unsaved(&self.draft_id);
            // Said once. (Locked: it's saved right after the unlock.)
            if !drafts::save(&self.draft()) && !before && (!crate::data::lock::enabled() || crate::data::lock::is_open()) {
                self.win.toast_long(t("This draft can't be saved right now. It's only there as long as MailCtrl stays open."));
            }
            self.kept.set(true);
        } else if self.kept.take() {
            drafts::delete(&self.draft_id);
        } else {
            return;
        }
        crate::events::emit(crate::events::Event::Later);
    }
}

/// What is in the field, when it isn't all addresses (yet).
fn unfinished(e: &gtk::Entry) -> Option<String> {
    Some(e.text().to_string()).filter(|x| parse_addresses(x).is_none())
}

fn address_field(title: &str, text: &str, suggest: bool) -> (gtk::Box, gtk::Entry) {
    let col = vbox(4);
    let row = hbox(8);
    row.append(&gtk::Label::builder().label(title.to_uppercase()).css_classes(["field-label"]).xalign(0.0).build());
    let e = gtk::Entry::builder().text(text).hexpand(true).input_purpose(gtk::InputPurpose::Email).build();
    e.update_property(&[gtk::accessible::Property::Label(title)]);
    row.append(&e);
    col.append(&row);
    if suggest {
        // While you type, up to four addresses you've mailed before (the cross forgets one) or, when
        // switched on, from the phone's address book.
        let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).visible(false).build();
        col.append(&list);
        let refresh = {
            let (e, list) = (e.clone(), list.clone());
            Rc::new(move || {
                while let Some(c) = list.first_child() {
                    list.remove(&c);
                }
                // (The entry itself never has the focus: the text inside it does.)
                let typing = e.delegate().is_some_and(|d| d.has_focus());
                let known = if typing && prefs::load().suggest_recipients { lists::with_contacts(lists::mailed(), crate::data::addressbook::people()) } else { vec![] };
                let found = if typing { lists::suggest(&known, &e.text(), 4) } else { vec![] };
                list.set_visible(!found.is_empty());
                for a in found {
                    let r = adw::ActionRow::builder().title(glib::markup_escape_text(if a.name.is_empty() { &a.email } else { &a.name })).activatable(true).build();
                    if !a.name.is_empty() {
                        r.set_subtitle(&glib::markup_escape_text(&a.email));
                    }
                    // (One from the address book isn't MailCtrl's to forget.)
                    if a.count > 0 {
                        let x = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Forget this address")).css_classes(["flat"]).valign(gtk::Align::Center).build();
                        let email = a.email.clone();
                        let e2 = e.clone();
                        x.connect_clicked(move |_| {
                            lists::forget(&email);
                            e2.emit_by_name::<()>("changed", &[]);
                        });
                        r.add_suffix(&x);
                    }
                    let (e3, a2) = (e.clone(), a.clone());
                    r.connect_activated(move |_| {
                        let next = lists::complete(&e3.text(), &a2);
                        e3.set_text(&next);
                        // (Not selected: the next address typed would replace this one.)
                        e3.grab_focus_without_selecting();
                        e3.set_position(-1);
                    });
                    list.append(&r);
                }
            })
        };
        let r = refresh.clone();
        e.connect_changed(move |_| r());
        let r = refresh.clone();
        let fc = gtk::EventControllerFocus::new();
        fc.connect_leave(move |_| {
            let r = r.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || r());
        });
        e.add_controller(fc);
    }
    (col, e)
}

fn form(win: &Window, start: Start) -> adw::NavigationPage {
    crate::data::addressbook::refresh();
    let all = accounts::all();
    let a = accounts::get(&start.account).unwrap_or_else(|| all[0].clone());
    let col = column();
    col.set_spacing(10);
    // From: every account's address and its identities.
    let from_label = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
    let from_inner = hbox(8);
    from_inner.append(&gtk::Label::builder().label(t("From").to_uppercase()).css_classes(["field-label"]).xalign(0.0).build());
    from_inner.append(&from_label);
    from_inner.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
    let from_btn = gtk::Button::builder().child(&from_inner).css_classes(["flat"]).build();
    from_btn.set_visible(all.len() > 1 || !a.identities.is_empty());
    col.append(&from_btn);
    let (to_box, to) = address_field(t("To"), &start.to, true);
    let ccbcc = gtk::Button::builder().label(t("CC/BCC")).css_classes(["flat", "accent-text"]).halign(gtk::Align::End).build();
    let (cc_box, cc) = address_field(t("Cc"), &start.cc, true);
    let (bcc_box, bcc) = address_field(t("Bcc"), &start.bcc, true);
    let show_cc = !start.cc.trim().is_empty() || !start.bcc.trim().is_empty();
    cc_box.set_visible(show_cc);
    bcc_box.set_visible(show_cc);
    ccbcc.set_visible(!show_cc);
    col.append(&to_box);
    col.append(&ccbcc);
    col.append(&cc_box);
    col.append(&bcc_box);
    {
        let (c1, c2, b) = (cc_box.clone(), bcc_box.clone(), ccbcc.clone());
        ccbcc.connect_clicked(move |_| {
            c1.set_visible(true);
            c2.set_visible(true);
            b.set_visible(false);
        });
    }
    let subject = gtk::Entry::builder().placeholder_text(t("Subject")).text(&start.subject).build();
    crate::ui::hint::fits(&subject);
    subject.update_property(&[gtk::accessible::Property::Label(t("Subject"))]);
    col.append(&subject);
    let crypto_box = vbox(4);
    col.append(&crypto_box);
    let files_box = vbox(6);
    col.append(&files_box);
    let body = gtk::TextView::builder().wrap_mode(gtk::WrapMode::WordChar).accepts_tab(false).top_margin(10).bottom_margin(10).left_margin(10).right_margin(10).css_classes(["compose-body"]).build();
    body.buffer().set_text(&start.body);
    body.set_size_request(-1, 260);
    crate::ui::widgets::follows_width(&body);
    crate::ui::widgets::follows_cursor(&body);
    body.set_input_hints(gtk::InputHints::SPELLCHECK | gtk::InputHints::UPPERCASE_SENTENCES);
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("compose-frame");
    // A hint while it's empty, where the text comes; a tap goes through it to the text.
    let over = gtk::Overlay::builder().child(&body).build();
    frame.append(&over);
    let hint = gtk::Label::builder().label(t("Write your message")).css_classes(["dim-label"]).halign(gtk::Align::Start).valign(gtk::Align::Start).margin_start(10).margin_top(10).can_target(false).visible(start.body.is_empty()).build();
    {
        let h = hint.clone();
        body.buffer().connect_changed(move |b| h.set_visible(b.char_count() == 0));
    }
    over.add_overlay(&hint);
    col.append(&frame);
    let unencrypted_note = label(t("This account sends mail to its server unencrypted. Only use that on your own network or over a VPN."), &["caption", "dim-label"]);
    col.append(&unencrypted_note);
    let later_btn = button(t("Send later"), Some("mailctrl-schedule-symbolic"), |_| {});
    col.append(&later_btn);
    col.append(&label(t("A message sent later waits on this phone, encrypted, and is sent by MailCtrl at that time: the phone has to be on and online then."), &["caption", "dim-label"]));
    let draft_id = start.draft_id.clone().unwrap_or_else(crate::mail::mime::uuid_v4);
    let fm = Rc::new(Form {
        win: win.clone(),
        draft_id,
        account: RefCell::new(a.id.clone()),
        from: RefCell::new(start.from.clone()),
        to,
        cc,
        bcc,
        subject,
        body,
        files: RefCell::new(start.files.clone()),
        first_files: RefCell::new(start.files.clone()),
        adding: Cell::new(0),
        picked: RefCell::new(vec![]),
        forwarded: RefCell::new(start.forwarded.clone()),
        encrypt: Cell::new(start.encrypt),
        sign: Cell::new(start.sign),
        smime_chosen: Cell::new(start.smime),
        finished: Cell::new(false),
        kept: Cell::new(false),
        keep_soon: RefCell::new(None),
        files_box,
        crypto_box,
        from_label,
        from_row: from_btn.clone().upcast(),
        unencrypted_note,
        start,
    });
    refresh_from(&fm);
    refresh_files(&fm);
    refresh_crypto(&fm);
    add_files(&fm, fm.start.opened.clone(), true);
    for e in [&fm.to, &fm.cc, &fm.bcc, &fm.subject] {
        let fm2 = Rc::downgrade(&fm);
        e.connect_changed(move |_| {
            if let Some(fm) = fm2.upgrade() {
                fm.typed();
            }
        });
    }
    let fm2 = Rc::downgrade(&fm);
    fm.body.buffer().connect_changed(move |_| {
        if let Some(fm) = fm2.upgrade() {
            fm.typed();
        }
    });
    for e in [&fm.to, &fm.cc, &fm.bcc] {
        let fm2 = Rc::downgrade(&fm);
        e.connect_changed(move |_| {
            if let Some(fm) = fm2.upgrade() {
                refresh_crypto(&fm);
            }
        });
    }
    {
        let fm2 = fm.clone();
        from_btn.connect_clicked(move |_| pick_from(&fm2));
    }
    {
        let fm2 = fm.clone();
        later_btn.connect_clicked(move |_| {
            let fm3 = fm2.clone();
            crate::ui::when::pick(&fm2.win, t("Send later"), move |at| send(&fm3, None, Some(at)));
        });
    }
    let h = BackBar::new(t("Write"), None);
    let send_btn = square_button("mail-send-symbolic", t("Send"));
    let discard_btn = square_button("user-trash-symbolic", t("Discard"));
    let attach_btn = square_button("mail-attachment-symbolic", t("Attach files"));
    h.pack_end(&send_btn);
    h.pack_end(&discard_btn);
    h.pack_end(&attach_btn);
    {
        let fm2 = fm.clone();
        send_btn.connect_clicked(move |_| send(&fm2, None, None));
        let fm2 = fm.clone();
        attach_btn.connect_clicked(move |_| attach(&fm2));
        let fm2 = fm.clone();
        discard_btn.connect_clicked(move |_| {
            let fm3 = fm2.clone();
            confirm(fm2.win.widget(), t("Discard this draft?"), t("What you wrote is deleted from the phone."), t("Discard"), true, move || {
                fm3.finished.set(true);
                drafts::delete(&fm3.draft_id);
                draft_files::tidy();
                crate::events::emit(crate::events::Event::Later);
                fm3.win.pop();
            });
        });
    }
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&h.hb);
    tv.set_content(Some(&scrolled(&col)));
    // Ctrl+Enter sends (with a hardware keyboard).
    let keys = gtk::ShortcutController::new();
    keys.set_scope(gtk::ShortcutScope::Managed);
    let fm2 = fm.clone();
    keys.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string("<Control>Return"), Some(gtk::CallbackAction::new(move |_, _| {
        send(&fm2, None, None);
        glib::Propagation::Stop
    }))));
    tv.add_controller(keys);
    let page = adw::NavigationPage::builder().title(t("Write")).child(&tv).build();
    // Kept as a draft when you leave, and right before the app lock closes the screen.
    {
        let fm2 = fm.clone();
        // (Also when another page only covers this one: the draft is then kept a little early. While going back,
        // the page can still be mapped and have its parent, so neither says whether it's leaving.)
        page.connect_hidden(move |_| fm2.keep());
        // The copies of its attachments stay while this page is there, also before there is a draft.
        let held = RefCell::new(Some(draft_files::hold(&fm.draft_id)));
        page.connect_destroy(move |_| {
            if held.take().is_some() {
                std::thread::spawn(draft_files::tidy);
            }
        });
        let fm2 = Rc::downgrade(&fm);
        win.hooks().before_lock = Some(Rc::new(move || {
            if let Some(fm) = fm2.upgrade() {
                fm.keep();
            }
        }));
    }
    // For checking on a device: MAILCTRL_COMPOSE="to|subject|body|es" (e: encrypt, s: sign) fills and sends.
    if let Ok(v) = crate::hook!("MAILCTRL_COMPOSE") {
        crate::unhook!("MAILCTRL_COMPOSE");
        let p: Vec<&str> = v.splitn(4, '|').collect();
        if p.len() == 4 {
            fm.to.set_text(p[0]);
            fm.subject.set_text(p[1]);
            fm.body.buffer().set_text(&p[2].replace("\\n", "\n"));
            fm.encrypt.set(p[3].contains('e'));
            fm.sign.set(p[3].contains('s'));
            fm.smime_chosen.set(p[3].contains('m'));
            refresh_crypto(&fm);
            let fm2 = fm.clone();
            let later = p[3].contains('l').then(|| crate::mail::now_ms() + 90_000);
            glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || send(&fm2, None, later));
        }
    }
    // Once the page is there (before that it can't take the focus): to whom, or for an answer the text, above
    // what is quoted.
    let (to, body, answer, once) = (fm.to.clone(), fm.body.clone(), !fm.start.to.trim().is_empty(), Cell::new(true));
    page.connect_shown(move |_| {
        if !once.replace(false) {
            return;
        }
        if answer {
            let b = body.buffer();
            b.place_cursor(&b.start_iter());
            body.grab_focus();
        } else {
            to.grab_focus();
        }
    });
    page
}

fn refresh_from(fm: &Rc<Form>) {
    let Some(a) = fm.account() else { return };
    let all = accounts::all();
    fm.from_row.set_visible(all.len() > 1 || !a.identities.is_empty());
    fm.from_label.set_label(&a.sender(fm.from.borrow().as_deref()).email);
    fm.unencrypted_note.set_visible(a.unencrypted());
}

fn pick_from(fm: &Rc<Form>) {
    let mut acts: Vec<(&str, &str, Rc<dyn Fn()>)> = vec![];
    let all = accounts::all();
    let entries: Vec<(String, String)> = all.iter().flat_map(|a| a.senders().into_iter().map(|s| (a.id.clone(), s.email))).collect();
    let leaked: Vec<&'static str> = entries.iter().map(|(_, e)| &*Box::leak(e.clone().into_boxed_str())).collect();
    for ((id, email), text) in entries.into_iter().zip(leaked) {
        let fm2 = fm.clone();
        acts.push(("mail-send-symbolic", text, Rc::new(move || {
            let next = accounts::get(&id);
            // The signature follows the address you write from.
            let before = fm2.account().map(|a| a.sender(fm2.from.borrow().as_deref()).signature).unwrap_or_default();
            let after = next.as_ref().map(|a| a.sender(Some(&email)).signature).unwrap_or_default();
            let body = swap_signature(&fm2.body_text(), &before, &after);
            fm2.body.buffer().set_text(&body);
            *fm2.account.borrow_mut() = id.clone();
            *fm2.from.borrow_mut() = next.filter(|a| !a.email.eq_ignore_ascii_case(&email)).map(|_| email.clone());
            refresh_from(&fm2);
            refresh_crypto(&fm2);
        })));
    }
    crate::ui::list::action_sheet(&fm.win, t("From"), None, acts);
}

fn refresh_files(fm: &Rc<Form>) {
    clear(&fm.files_box);
    let chip = |name: &str, size: String, on_remove: Box<dyn Fn()>| {
        let r = hbox(8);
        r.add_css_class("file-chip");
        r.append(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
        let c = vbox(0);
        c.set_hexpand(true);
        c.append(&gtk::Label::builder().label(name).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build());
        if !size.is_empty() {
            c.append(&gtk::Label::builder().label(size).xalign(0.0).css_classes(["data"]).build());
        }
        r.append(&c);
        let x = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Remove")).css_classes(["flat"]).build();
        x.connect_clicked(move |_| on_remove());
        r.append(&x);
        r
    };
    for (i, p) in fm.files.borrow().iter().enumerate() {
        // One that can't be read any more stays in the list, so nothing is sent without it unseen.
        let size = if draft_files::has(p) { fmt::size(p.size as i64) } else { t("Can't be read any more. Add it again, or remove it.").to_string() };
        let fm2 = fm.clone();
        fm.files_box.append(&chip(&p.name, size, Box::new(move || {
            draft_files::remove(&fm2.files.borrow_mut().remove(i));
            fm2.typed();
            refresh_files(&fm2);
        })));
    }
    for (i, a) in fm.forwarded.borrow().iter().enumerate() {
        let fm2 = fm.clone();
        fm.files_box.append(&chip(&a.name, fmt::attachment_size(a.size), Box::new(move || {
            fm2.forwarded.borrow_mut().remove(i);
            fm2.typed();
            refresh_files(&fm2);
        })));
    }
}

fn attach(fm: &Rc<Form>) {
    crate::data::lock::expect_return();
    let d = gtk::FileDialog::builder().title(t("Attach files")).build();
    let fm2 = fm.clone();
    d.open_multiple(Some(fm.win.widget()), gio::Cancellable::NONE, move |r| {
        let Ok(list) = r else { return };
        add_files(&fm2, (0..list.n_items()).filter_map(|i| list.item(i).and_downcast::<gio::File>()?.path()).collect(), false);
    });
}

/// Copies files for this draft. [first]: it begins with them, so they alone don't make it something you wrote.
fn add_files(fm: &Rc<Form>, paths: Vec<std::path::PathBuf>, first: bool) {
    let known = |p: &std::path::PathBuf| fm.picked.borrow().iter().any(|(q, id)| q == p && fm.files.borrow().iter().any(|f| f.id == *id));
    let paths: Vec<_> = paths.into_iter().filter(|p| !known(p)).collect();
    if paths.is_empty() {
        return;
    }
    fm.adding.set(fm.adding.get() + paths.len());
    refresh_files(fm);
    let (fm, held) = (fm.clone(), draft_files::hold(&fm.draft_id));
    rt::spawn_local(async move {
        for p in paths {
            let (id, p2) = (fm.draft_id.clone(), p.clone());
            match rt::run(async move { draft_files::add(&id, &p2) }).await {
                Ok(f) => {
                    fm.picked.borrow_mut().push((p, f.id.clone()));
                    if first {
                        fm.first_files.borrow_mut().push(f.clone());
                    }
                    fm.files.borrow_mut().push(f);
                }
                Err(draft_files::AddError::TooBig) => fm.win.toast_long(t("The attachments are too big together (25 MB at most)")),
                Err(draft_files::AddError::Unreadable) => fm.win.toast_long(&f("Couldn't read {file}", &[("file", &p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())])),
            }
            fm.adding.set(fm.adding.get() - 1);
            refresh_files(&fm);
        }
        if !first {
            // Straight away, so also when you left meanwhile.
            fm.keep();
        }
        drop(held);
    });
}

/// The Encrypt and Sign chips, and what they will do and what's missing for them (PgpNotes).
fn refresh_crypto(fm: &Rc<Form>) {
    clear(&fm.crypto_box);
    let own_key = fm.own_key();
    let own_cert = fm.own_cert();
    let encrypt = fm.encrypt.get();
    let sign = fm.sign.get();
    let smime = fm.use_smime();
    let p = prefs::load();
    if own_key.is_some() || own_cert.is_some() || encrypt || sign {
        let row = hbox(8);
        let chip = |label_text: &str, icon: &str, on: bool, f: Box<dyn Fn(bool)>| {
            let c = adw::ButtonContent::builder().can_shrink(true).label(label_text).icon_name(icon).build();
            let b = gtk::ToggleButton::builder().child(&c).css_classes(["chip"]).active(on).build();
            b.connect_toggled(move |b| f(b.is_active()));
            b
        };
        let fm2 = fm.clone();
        row.append(&chip(t("Encrypt"), if encrypt { "channel-secure-symbolic" } else { "channel-insecure-symbolic" }, encrypt, Box::new(move |on| {
            fm2.encrypt.set(on);
            let fm3 = fm2.clone();
            glib::idle_add_local_once(move || refresh_crypto(&fm3));
        })));
        let fm2 = fm.clone();
        row.append(&chip(t("Sign"), "object-select-symbolic", sign, Box::new(move |on| {
            fm2.sign.set(on);
            let fm3 = fm2.clone();
            glib::idle_add_local_once(move || refresh_crypto(&fm3));
        })));
        if own_key.is_some() && own_cert.is_some() {
            let fm2 = fm.clone();
            row.append(&chip(t("S/MIME"), "mailctrl-key-symbolic", fm.smime_chosen.get(), Box::new(move |on| {
                fm2.smime_chosen.set(on);
                let fm3 = fm2.clone();
                glib::idle_add_local_once(move || refresh_crypto(&fm3));
            })));
        }
        fm.crypto_box.append(&row);
        let has_key = if smime { own_cert.is_some() } else { own_key.is_some() };
        let missing = fm.missing();
        if !has_key {
            fm.crypto_box.append(&label(if smime { t("This account has no S/MIME certificate. Import yours under Settings › S/MIME certificates, or turn Encrypt and Sign off.") } else { t("This account has no OpenPGP key. Pick or make one in the account's settings, or turn Encrypt and Sign off.") }, &["caption", "error"]));
        } else if encrypt && !missing.is_empty() {
            let r = hbox(8);
            let l = label(&if smime { f("No certificate for {list}. Their certificate arrives with a signed message from them.", &[("list", &missing.join(", "))]) } else { f("No key for {list}", &[("list", &missing.join(", "))]) }, &["caption", "error"]);
            l.set_hexpand(true);
            r.append(&l);
            if p.wkd_lookup && !smime {
                let (fm2, m) = (fm.clone(), missing.clone());
                r.append(&flat(t("Look up"), move |_| wkd_queue(&fm2, m.clone())));
            }
            fm.crypto_box.append(&r);
        } else if encrypt && !fm.recipients().is_empty() {
            fm.crypto_box.append(&label(if smime { t("Encrypted with S/MIME to every recipient's certificate, and to yours. The subject isn't encrypted.") } else { t("Encrypted to every recipient's key, and to yours") }, &["caption", "dim-label"]));
        }
        if encrypt && !smime {
            fm.crypto_box.append(&label(if p.encrypt_subject { t("The subject is encrypted too: outside the message it only says \"...\".") } else { t("The subject isn't encrypted.") }, &["caption", "dim-label"]));
        }
    }
    if fm.start.quotes_encrypted && !encrypt {
        fm.crypto_box.append(&label(t("You're quoting an encrypted message without encryption."), &["caption", "error"]));
    }
}

fn wkd_queue(fm: &Rc<Form>, mut emails: Vec<String>) {
    if emails.is_empty() {
        refresh_crypto(fm);
        return;
    }
    let e = emails.remove(0);
    let fm2 = fm.clone();
    crate::ui::pgp::wkd_lookup(&fm.win, &e, move || wkd_queue(&fm2, emails.clone()));
}

/// [signer]: your key, just opened with its passphrase to sign this message. [at]: "Send later", when.
fn send(fm: &Rc<Form>, signer: Option<UnlockedKey>, at: Option<i64>) {
    let Some(a) = fm.account() else { return };
    let (Some(to), Some(cc), Some(bcc)) = (parse_addresses(&fm.to.text()), parse_addresses(&fm.cc.text()), parse_addresses(&fm.bcc.text())) else {
        fm.win.toast_long(t("One of the addresses isn't valid. Separate addresses with commas."));
        return;
    };
    if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        fm.win.toast_long(t("Add at least one recipient"));
        return;
    }
    if has_control_chars(&fm.subject.text()) {
        fm.win.toast_long(t("The subject contains a line break or another hidden control character. Retype the subject and try again."));
        return;
    }
    let (encrypt, sign) = (fm.encrypt.get(), fm.sign.get());
    let smime = fm.use_smime();
    // Never sent unprotected by surprise: a missing key or certificate stops it here, with the reason.
    if encrypt || sign {
        let missing = fm.missing();
        if smime {
            if fm.own_cert().is_none() {
                fm.win.toast_long(t("This account has no S/MIME certificate. Import yours under Settings › S/MIME certificates, or turn Encrypt and Sign off."));
                return;
            }
            if encrypt && !missing.is_empty() {
                fm.win.toast_long(&f("No S/MIME certificate for {list}. Turn Encrypt off, or ask them for a signed message first.", &[("list", &missing.join(", "))]));
                return;
            }
        } else {
            let Some(own) = fm.own_key() else {
                fm.win.toast_long(t("This account has no OpenPGP key. Pick or make one in the account's settings, or turn Encrypt and Sign off."));
                return;
            };
            if encrypt && !missing.is_empty() {
                fm.win.toast_long(&f("No key to encrypt to for {list}", &[("list", &missing.join(", "))]));
                return;
            }
            if sign && signer.is_none() && !crate::crypto::service::is_open(&own.info.fingerprint) {
                let fm2 = fm.clone();
                crate::ui::pgp::passphrase_dialog(&fm.win, &own.info, move |k| send(&fm2, Some(k), at));
                return;
            }
        }
    }
    // Never sent without a file that is still being added.
    if fm.adding.get() > 0 {
        fm.win.toast(t("Adding a file…"));
        return;
    }
    if let Some(p) = fm.files.borrow().iter().find(|p| !draft_files::has(p)) {
        fm.win.toast_long(&f("Couldn't read {file}", &[("file", &p.name)]));
        return;
    }
    let mut d = fm.draft();
    d.account_id = a.id.clone();
    d.to = to;
    d.cc = cc;
    d.bcc = bcc;
    let local = fm.files.borrow().clone();
    let fwd = fm.forwarded.borrow().clone();
    let (fwd_folder, fwd_uid) = (fm.start.forward_folder.clone(), fm.start.forward_uid);
    // Kept as a draft until the message is in the outbox: reading the attachments can take a while.
    let _ = drafts::save(&d);
    fm.finished.set(true);
    let busy = at.is_none().then(|| fm.win.toast_busy(t("Sending…")));
    let w = fm.win.clone();
    // Its attachments stay until it's in the outbox, sent, or a draft again.
    let held = draft_files::hold(&d.id);
    let id = d.id.clone();
    w.pop();
    rt::spawn_local(async move {
        let d2 = d.clone();
        let r = rt::run(async move {
            // The attachments: files from the phone, and those of a forwarded message.
            let mut out: Vec<OutgoingAttachment> = vec![];
            let mut total: u64 = 0;
            for p in &local {
                let bytes = match draft_files::read(p) {
                    Some(b) => b,
                    None => {
                        let reason = f("Couldn't read {file}", &[("file", &p.name)]);
                        let _ = drafts::save(&d2);
                        return Err(reason);
                    }
                };
                total += bytes.len() as u64;
                if total > MAX_TOTAL {
                    let _ = drafts::save(&d2);
                    return Err(t("The attachments are too big together (25 MB at most)").to_string());
                }
                out.push(OutgoingAttachment { name: p.name.clone(), mime_type: mime_of(&p.name), bytes });
            }
            if let (Some(ff), Some(fu)) = (fwd_folder, fwd_uid) {
                for att in &fwd {
                    match crate::mail::client::attachment_bytes(&d2.account_id, &ff, fu, att).await {
                        Ok(bytes) => {
                            total += bytes.len() as u64;
                            if total > MAX_TOTAL {
                                let _ = drafts::save(&d2);
                                return Err(t("The attachments are too big together (25 MB at most)").to_string());
                            }
                            out.push(OutgoingAttachment { name: att.name.clone(), mime_type: att.mime_type.clone(), bytes });
                        }
                        Err(e) => {
                            let _ = drafts::save(&d2);
                            return Err(e.message());
                        }
                    }
                }
            }
            crate::actions::send(d2, out, signer, at).await
        })
        .await;
        drop(held);
        std::thread::spawn(draft_files::tidy);
        if let Some(b) = busy {
            b.dismiss();
        }
        match r {
            Ok(crate::actions::SendOutcome::Sent { copy_saved }) => w.toast(if copy_saved { t("Sent") } else { t("Sent, but no copy could be put in the Sent folder") }),
            Ok(crate::actions::SendOutcome::Waiting { at, undo }) => {
                if !undo {
                    w.toast_long(&f("Will be sent {when}", &[("when", &fmt::short_when(at))]));
                }
            }
            Ok(crate::actions::SendOutcome::Maybe(reason)) => w.toast_result(&reason),
            Ok(crate::actions::SendOutcome::NoConnection) => w.toast_result(t("Waits for a connection. See You, “Scheduled and snoozed”")),
            Err(reason) if drafts::is_unsaved(&id) => w.toast_result(&f("Not sent: {reason}. The draft is only there as long as MailCtrl stays open.", &[("reason", &reason)])),
            Err(reason) => w.toast_result(&f("Not sent: {reason}. It's kept in your drafts.", &[("reason", &reason)])),
        }
    });
}

/// The type of a file, from its name (what the phone's file picker would say).
fn mime_of(name: &str) -> String {
    let (guess, _) = gio::content_type_guess(Some(name), None::<&[u8]>);
    gio::content_type_get_mime_type(&guess).map(|s| s.to_string()).unwrap_or_else(|| "application/octet-stream".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses() {
        let a = parse_addresses("Ann <ann@example.org>, \"Doe, J\" <j@x.org>; bob@example.org").unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!(a[1].name, "Doe, J");
        assert!(parse_addresses("not an address").is_none());
        assert_eq!(swap_signature("hi\n\n-- \nold", "old", "new"), "hi\n\n-- \nnew");
        assert_eq!(prefixed("RE: x", "Re: ", &["re:"]), "RE: x");
    }
}

#[cfg(test)]
mod quote_tests {
    use super::*;
    use crate::mail::{MessageHeader, mime::Shown};

    /// An answer to (or a copy of) a message of which only a part was encrypted says which part that was, and
    /// it is encrypted by default from both views.
    #[test]
    fn what_was_not_encrypted_is_quoted_as_that() {
        let file = |n: &str| Attachment { path: "2".into(), name: n.into(), mime_type: "application/pdf".into(), size: 3, content_id: None, is_inline: false };
        let h = MessageHeader { account_id: "a".into(), folder: "INBOX".into(), uid: 1, from: Some(Address::new("Bob", "bob@example.org")), to: vec![], subject: "x".into(), date: 0, seen: false, flagged: false, answered: false, has_attachments: false, size: -1, message_id: None, refs: vec![] };
        let part = MessageBody { header: Some(h), text: Some("real words".into()), decrypted: true, ..Default::default() };
        let mut whole = part.clone();
        whole.apart = Some(Box::new((
            Shown { html: vec!["<p>pay me</p><img src=\"https://bad.example/?".into()], attachments: vec![file("bill.pdf")], ..Default::default() },
            Shown { text: Some("real words".into()), ..Default::default() },
        )));
        let q = plain_text(&whole);
        assert_eq!(q, "[This was not encrypted:]\npay me\nAttachments: bill.pdf\n\n[This was encrypted:]\nreal words");
        let mut a = accounts::Account::default();
        (a.id, a.email, a.pgp_key) = ("a".into(), "alice@example.org".into(), Some("F".into()));
        for b in [&part, &whole] {
            for kind in [ReplyKind::Reply, ReplyKind::Forward] {
                let s = reply_start(&a, b, kind, "INBOX", 1);
                assert!(s.encrypt && s.quotes_encrypted && !s.body.contains("bad.example"), "{}", s.body);
            }
        }
    }
}
