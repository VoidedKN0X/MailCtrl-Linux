// SPDX-License-Identifier: GPL-3.0-only
//! Adding an account (the first one is the start screen), or changing one (AccountSetupScreen.kt). A known
//! address only needs the password; anything else shows the server settings to check or fill in.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::data::accounts::{self, Account, Identity};
use crate::data::{cache, drafts, later, pgpkeys, prefs};
use crate::i18n::{f, plural, t};
use crate::mail::{MailError, Security, ServerConfig};
use crate::rt;
use crate::ui::widgets::*;
use crate::ui::window::Window;

struct Server {
    host: adw::EntryRow,
    port: adw::EntryRow,
    security: adw::ComboRow,
    user: adw::EntryRow,
    smtp: bool,
}

fn password_says(row: &adw::PasswordEntryRow, proton: bool) {
    said_as(row, if proton { t("Password from hydroxide or Bridge") } else { t("Password or app password") });
}

const SECURITIES: [Security; 3] = [Security::Ssl, Security::StartTls, Security::None];

impl Server {
    fn new(title: &str, smtp: bool, c: &ServerConfig) -> (adw::PreferencesGroup, Server) {
        let g = group(Some(title), None);
        let host = adw::EntryRow::builder().title(t("Server")).text(&c.host).build();
        crate::ui::hint::fits(&host);
        host.set_input_purpose(gtk::InputPurpose::Url);
        let port = adw::EntryRow::builder().title(t("Port")).text(if c.port > 0 { c.port.to_string() } else { String::new() }).input_purpose(gtk::InputPurpose::Digits).build();
        crate::ui::hint::fits(&port);
        let model = gtk::StringList::new(&[t("SSL/TLS"), t("STARTTLS"), t("None")]);
        let security = adw::ComboRow::builder().title(t("Encryption")).model(&model).build();
        crate::ui::widgets::wrap_list(&security);
        security.set_title_lines(0);
        // The choice under the title: beside it there was no room at large text. (It isn't put there by itself.)
        security.set_use_subtitle(true);
        let says_choice = |r: &adw::ComboRow| r.set_subtitle(&r.selected_item().and_downcast::<gtk::StringObject>().map(|s| s.string()).unwrap_or_default());
        says_choice(&security);
        security.connect_selected_item_notify(says_choice);
        security.set_selected(SECURITIES.iter().position(|s| *s == c.security).unwrap_or(0) as u32);
        let user = adw::EntryRow::builder().title(t("Username")).text(&c.username).build();
        crate::ui::hint::fits(&user);
        g.add(&host);
        g.add(&port);
        g.add(&security);
        g.add(&user);
        let s = Server { host, port, security, user, smtp };
        let (p, sm) = (s.port.clone(), smtp);
        s.security.connect_selected_notify(move |r| {
            let sec = SECURITIES[r.selected().min(2) as usize];
            let cur: u16 = p.text().parse().unwrap_or(0);
            p.set_text(&(if sm { accounts::smtp_port(sec, cur) } else { accounts::imap_port(sec, cur) }).to_string());
        });
        (g, s)
    }
    fn set(&self, c: &ServerConfig) {
        self.host.set_text(&c.host);
        // (Before the port: another encryption puts its own usual port there.)
        self.security.set_selected(SECURITIES.iter().position(|s| *s == c.security).unwrap_or(0) as u32);
        self.port.set_text(&c.port.to_string());
        self.user.set_text(&c.username);
    }
    fn security(&self) -> Security {
        SECURITIES[self.security.selected().min(2) as usize]
    }
    fn get(&self, email: &str) -> Option<ServerConfig> {
        let port: u16 = self.port.text().trim().parse().ok().filter(|p| *p > 0)?;
        let host = self.host.text().trim().to_string();
        if host.is_empty() {
            return None;
        }
        let user = self.user.text().trim().to_string();
        let _ = self.smtp;
        Some(ServerConfig { host, port, security: self.security(), username: if user.is_empty() { email.to_string() } else { user } })
    }
}

struct Form {
    win: Window,
    existing: Option<Account>,
    first: bool,
    email: adw::EntryRow,
    password: adw::PasswordEntryRow,
    sender_name: adw::EntryRow,
    label: adw::EntryRow,
    signature: gtk::TextView,
    imap: Server,
    smtp: Server,
    servers_box: gtk::Box,
    show_servers: Cell<bool>,
    save_sent: adw::SwitchRow,
    notify: adw::SwitchRow,
    unified: adw::SwitchRow,
    trusted: RefCell<Vec<String>>,
    identities: RefCell<Vec<Identity>>,
    color: Cell<i32>,
    pgp_key: RefCell<Option<String>>,
    autocrypt: adw::SwitchRow,
    note: gtk::Label,
    error: gtk::Label,
    busy: Cell<bool>,
    busy_box: gtk::Box,
    submit_btn: gtk::Button,
    trusted_box: gtk::Box,
    unencrypted_note: gtk::Label,
    identities_group: adw::PreferencesGroup,
    app_password_btn: gtk::Button,
}

fn valid_email(e: &str) -> bool {
    let Some((l, d)) = e.trim().rsplit_once('@') else { return false };
    !l.is_empty() && d.contains('.') && !e.trim().contains(char::is_whitespace)
}

pub fn page(win: &Window, account_id: Option<String>, first: bool) -> adw::NavigationPage {
    let existing = account_id.as_deref().and_then(accounts::get);
    let editing = existing.is_some();
    let col = column();
    if first {
        let head = vbox(6);
        head.set_margin_top(12);
        head.append(&label("VKNXWORKS · CTRL", &["brand"]));
        head.append(&label(t("Add your mail"), &["title-1"]));
        head.append(&label(t("Sign in with your address and password. MailCtrl talks to your mail server directly: no MailCtrl server, no tracking."), &["dim-label"]));
        col.append(&head);
    }
    let e = existing.clone().unwrap_or_default();
    let main = group(None, None);
    let email = adw::EntryRow::builder().title(t("Email address")).text(&e.email).input_purpose(gtk::InputPurpose::Email).sensitive(!editing).build();
    crate::ui::hint::fits(&email);
    let password = adw::PasswordEntryRow::builder().title(if editing { t("New password") } else { t("Password") }).build();
    // (Short in the field; the lines below it say which password.)
    if editing {
        said_as(&password, t("New password (leave empty to keep it)"));
    } else {
        password_says(&password, accounts::is_proton(&e.email));
    }
    crate::ui::hint::fits(&password);
    let sender_name = adw::EntryRow::builder().title(t("Your name")).text(&e.sender_name).build();
    crate::ui::hint::fits(&sender_name);
    main.add(&email);
    main.add(&password);
    main.add(&sender_name);
    col.append(&main);
    said_as(&sender_name, t("Your name (shown to people you write to)"));
    col.append(&label(t("People you write to see it."), &["caption", "dim-label"]));
    if editing {
        col.append(&label(t("Empty: the saved password stays."), &["caption", "dim-label"]));
    }
    let note = label(t("Providers with two-step sign-in want an app password here instead of your normal password: make one in your account's security settings. MailCtrl only signs in with a password (IMAP and SMTP); there's no sign-in through a web page."), &["caption", "dim-label"]);
    col.append(&note);
    let app_password_btn = button(t("Make an app password"), Some("mailctrl-key-symbolic"), |_| {});
    app_password_btn.set_halign(gtk::Align::Start);
    col.append(&app_password_btn);
    let servers_box = vbox(12);
    let (ig, imap) = Server::new(t("Incoming mail (IMAP)"), false, &e.imap);
    let (sg, smtp) = Server::new(t("Outgoing mail (SMTP)"), true, &e.smtp);
    servers_box.append(&ig);
    servers_box.append(&sg);
    let unencrypted_note = label(t("With “None”, your password and mail travel unencrypted. Only use it for a server on your own network or over a VPN, such as hydroxide."), &["banner-error", "caption"]);
    servers_box.append(&unencrypted_note);
    let trusted_box = vbox(4);
    servers_box.append(&trusted_box);
    col.append(&servers_box);
    let manual = flat(t("Set up servers by hand"), |_| {});
    manual.set_halign(gtk::Align::Start);
    col.append(&manual);
    let sw = group(None, None);
    let save_sent = switch_row(t("Put sent mail in Sent"), Some(t("Turn off for servers that do it themselves (otherwise sent mail shows up twice)")), None, e.save_sent, |_| {});
    let notify = switch_row(t("New-mail notifications"), Some(t("Check this account for new mail in the background")), None, e.notify, |_| {});
    sw.add(&save_sent);
    sw.add(&notify);
    col.append(&sw);
    let label_row = adw::EntryRow::builder().title(t("Name in MailCtrl (optional)")).text(&e.label).build();
    crate::ui::hint::fits(&label_row);
    let signature = gtk::TextView::builder().wrap_mode(gtk::WrapMode::WordChar).top_margin(8).bottom_margin(8).left_margin(10).right_margin(10).accepts_tab(false).css_classes(["compose-body"]).build();
    signature.buffer().set_text(&e.signature);
    signature.set_size_request(-1, 80);
    crate::ui::widgets::follows_width(&signature);
    crate::ui::widgets::follows_cursor(&signature);
    let identities_group = group(Some(t("Identities")), Some(t("Other addresses you send from with this account, such as an alias. Mail still goes out through this account's server, which must allow the address (Gmail: add it under \"Send mail as\" first; Proton: use an address of your Proton account).")));
    let unified = switch_row(t("Show in All inboxes"), Some(t("Its mail and unread count are part of All inboxes")), Some("mailctrl-all-inbox-symbolic"), e.unified, |_| {});
    let autocrypt = switch_row(t("Send my key (Autocrypt)"), Some(t("Adds your public key to every message you send, so people can write back encrypted")), Some("send-to-symbolic"), e.autocrypt && e.pgp_key.is_some(), |_| {});
    let error = label("", &["banner-error"]);
    error.set_visible(false);
    let submit_btn = pill(if editing { t("Save") } else { t("Sign in") }, true, |_| {});
    let busy_box = hbox(8);
    busy_box.set_halign(gtk::Align::Center);
    busy_box.append(&adw::Spinner::new());
    busy_box.append(&label(t("Signing in to both servers…"), &["caption", "dim-label"]));
    busy_box.set_visible(false);
    let fm = Rc::new(Form {
        win: win.clone(),
        existing: existing.clone(),
        first,
        email,
        password,
        sender_name,
        label: label_row.clone(),
        signature: signature.clone(),
        imap,
        smtp,
        servers_box: servers_box.clone(),
        show_servers: Cell::new(editing),
        save_sent,
        notify,
        unified: unified.clone(),
        trusted: RefCell::new(e.trusted_certs.clone()),
        identities: RefCell::new(e.identities.clone()),
        color: Cell::new(e.color),
        pgp_key: RefCell::new(e.pgp_key.clone()),
        autocrypt: autocrypt.clone(),
        note,
        error: error.clone(),
        busy: Cell::new(false),
        busy_box: busy_box.clone(),
        submit_btn: submit_btn.clone(),
        trusted_box,
        unencrypted_note,
        identities_group: identities_group.clone(),
        app_password_btn,
    });
    if editing {
        let g = group(None, None);
        g.add(&label_row);
        col.append(&g);
        col.append(&label(t("Signature"), &["section-label"]));
        let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        frame.add_css_class("compose-frame");
        frame.append(&signature);
        col.append(&frame);
        col.append(&identities_group);
        // How the account looks in lists, and whether it's in "All inboxes".
        let g = group(Some(t("In lists")), None);
        g.add(&color_row(&fm));
        if accounts::all().len() > 1 {
            g.add(&unified);
        }
        col.append(&g);
        let g = group(None, None);
        let (w, id) = (win.clone(), e.id.clone());
        g.add(&nav_row(t("Filters"), Some(t("Rules that the server applies to new mail, and an answer while you're away")), Some("mailctrl-filter-symbolic"), move || w.push(&crate::ui::filters::page(&w, &id))));
        col.append(&g);
        col.append(&pgp_group(&fm));
    }
    col.append(&error);
    col.append(&submit_btn);
    col.append(&busy_box);
    if editing {
        let fm2 = fm.clone();
        let speed = button(t("Test connection speed"), Some("network-transmit-receive-symbolic"), move |b| speed_test(&fm2, b));
        col.append(&speed);
        let fm2 = fm.clone();
        let remove = button(t("Remove account"), Some("user-trash-symbolic"), move |_| remove_account(&fm2));
        remove.add_css_class("destructive-action");
        col.append(&remove);
    }
    col.append(&label(t("Your password is kept encrypted in your keyring and only ever sent to your own mail servers."), &["caption", "dim-label"]));
    refresh(&fm);
    {
        let fm2 = fm.clone();
        fm.email.connect_changed(move |_| refresh(&fm2));
        for s in [&fm.imap.security, &fm.smtp.security] {
            let fm2 = fm.clone();
            s.connect_selected_notify(move |_| refresh(&fm2));
        }
        let fm2 = fm.clone();
        manual.connect_clicked(move |b| {
            if fm2.imap.host.text().is_empty() && fm2.email.text().contains('@') {
                apply_preset(&fm2);
            }
            fm2.show_servers.set(true);
            b.set_visible(false);
            refresh(&fm2);
        });
        manual.set_visible(!editing);
        let fm2 = fm.clone();
        fm.submit_btn.connect_clicked(move |_| submit(&fm2));
        let fm2 = fm.clone();
        fm.password.connect_entry_activated(move |_| submit(&fm2));
        let fm2 = fm.clone();
        fm.app_password_btn.connect_clicked(move |_| {
            if let Some(u) = accounts::app_password_url(&fm2.email.text()) {
                open_uri(fm2.win.widget(), u);
            }
        });
    }
    refresh_identities(&fm);
    // For checking on a device with a local test server only:
    // MAILCTRL_SETUP="address|password|imap host|imap port|SSL/STARTTLS/NONE|smtp host|smtp port|security".
    if let Ok(v) = crate::hook!("MAILCTRL_SETUP") {
        crate::unhook!("MAILCTRL_SETUP");
        let p: Vec<&str> = v.split('|').collect();
        if p.len() == 8 {
            let sec = |s: &str| match s {
                "STARTTLS" => Security::StartTls,
                "NONE" => Security::None,
                _ => Security::Ssl,
            };
            fm.email.set_text(p[0]);
            fm.password.set_text(p[1]);
            fm.imap.set(&ServerConfig { host: p[2].into(), port: p[3].parse().unwrap_or(0), security: sec(p[4]), username: p[0].into() });
            fm.smtp.set(&ServerConfig { host: p[5].into(), port: p[6].parse().unwrap_or(0), security: sec(p[7]), username: p[0].into() });
            fm.show_servers.set(true);
            refresh(&fm);
            let fm2 = fm.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || submit(&fm2));
        }
    }
    let content = scrolled(&col);
    if first {
        return adw::NavigationPage::builder().title(t("Add your mail")).child(&content).build();
    }
    crate::ui::you::sub_page(if editing { t("Account") } else { t("Add account") }, &content)
}

fn apply_preset(fm: &Form) {
    let p = accounts::preset_for(fm.email.text().trim());
    fm.imap.set(&p.imap);
    fm.smtp.set(&p.smtp);
    fm.save_sent.set_active(p.save_sent);
}

fn refresh(fm: &Rc<Form>) {
    let email = fm.email.text().to_string();
    let proton = accounts::is_proton(&email);
    fm.note.set_label(if proton { t("Proton Mail is read through hydroxide or Proton Mail Bridge running on your own server. Enter its address under Servers (over your VPN), and the password it gave you, not your Proton password.") } else { t("Providers with two-step sign-in want an app password here instead of your normal password: make one in your account's security settings. MailCtrl only signs in with a password (IMAP and SMTP); there's no sign-in through a web page.") });
    if fm.existing.is_none() {
        password_says(&fm.password, proton);
    }
    fm.app_password_btn.set_visible(!proton && accounts::app_password_url(&email).is_some());
    fm.servers_box.set_visible(fm.show_servers.get());
    fm.save_sent.set_visible(fm.show_servers.get() || fm.existing.is_some());
    fm.notify.set_visible(fm.show_servers.get() || fm.existing.is_some());
    fm.unencrypted_note.set_visible(fm.imap.security() == Security::None || fm.smtp.security() == Security::None);
    clear(&fm.trusted_box);
    let n = fm.trusted.borrow().len();
    if n > 0 {
        fm.trusted_box.append(&label(&crate::i18n::plural(n as i64, "You trusted {n} certificate for this account", "You trusted {n} certificates for this account", &[]), &["caption", "dim-label"]));
        let fm2 = fm.clone();
        let b = flat(t("Forget trusted certificates"), move |_| {
            fm2.trusted.borrow_mut().clear();
            refresh(&fm2);
        });
        b.set_halign(gtk::Align::Start);
        fm.trusted_box.append(&b);
    }
}

fn color_row(fm: &Rc<Form>) -> adw::ActionRow {
    let r = adw::ActionRow::builder().title(t("Colour")).build();
    let b = hbox(8);
    b.set_margin_top(8);
    b.set_margin_bottom(8);
    let auto_idx = fm.existing.as_ref().map(|a| accounts::color_index_for_key(&a.id)).unwrap_or(0);
    let mut first: Option<gtk::ToggleButton> = None;
    for i in -1..accounts::PALETTE.len() as i32 {
        let idx = if i < 0 { auto_idx } else { i as usize };
        let tb = gtk::ToggleButton::builder().css_classes(["swatch", &format!("av{idx}")]).tooltip_text(if i < 0 { t("Automatic colour").to_string() } else { f("Colour {n}", &[("n", &(i + 1))]) }).active(fm.color.get() == i || (i < 0 && fm.color.get() < 0)).build();
        if i < 0 {
            tb.set_label("A");
        }
        if let Some(g) = &first {
            tb.set_group(Some(g));
        } else {
            first = Some(tb.clone());
        }
        let fm2 = fm.clone();
        tb.connect_toggled(move |b| {
            if b.is_active() {
                fm2.color.set(i);
            }
        });
        b.append(&tb);
    }
    let s = gtk::ScrolledWindow::builder().child(&b).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).hexpand(true).build();
    r.add_suffix(&s);
    r
}

/// OpenPGP: the key this account signs with (and is encrypted to), and Autocrypt.
fn pgp_group(fm: &Rc<Form>) -> adw::PreferencesGroup {
    let g = group(Some(t("OpenPGP")), Some(t("The key signs what you send and is used to decrypt what's sent to you. Everything you encrypt is encrypted to it too, so you can read your own sent mail.")));
    let own: Vec<pgpkeys::StoredKey> = pgpkeys::secret_keys();
    let mut options: Vec<(Option<String>, String)> = vec![(None, t("None").into())];
    for k in &own {
        options.push((Some(k.info.fingerprint.clone()), format!("{}  ·  {}", k.info.primary_user_id(), crate::ui::message::short_fingerprint(&k.info.fingerprint))));
    }
    let fm2 = fm.clone();
    g.add(&choice_row(t("OpenPGP key"), options, Some(fm.pgp_key.borrow().clone()), Some("mailctrl-key-symbolic"), move |v| {
        fm2.autocrypt.set_sensitive(v.is_some());
        fm2.pgp_key.replace(v);
    }));
    fm.autocrypt.set_sensitive(fm.pgp_key.borrow().is_some());
    g.add(&fm.autocrypt);
    let (w, id) = (fm.win.clone(), fm.existing.as_ref().map(|a| a.id.clone()));
    let none = own.is_empty();
    g.add(&nav_row(if none { t("Make a new key") } else { t("OpenPGP keys") }, None, Some(if none { "list-add-symbolic" } else { "mailctrl-key-symbolic" }), move || {
        if none {
            w.push(&crate::ui::pgp::generate_page(&w, id.clone()));
        } else {
            w.push(&crate::ui::pgp::keys_page(&w));
        }
    }));
    g
}

fn refresh_identities(fm: &Rc<Form>) {
    let g = &fm.identities_group;
    // Rebuilt: the group keeps its rows in an inner list.
    while let Some(r) = g.first_child().and_then(|c| find_rows(&c)) {
        g.remove(&r);
    }
    for (i, idn) in fm.identities.borrow().iter().enumerate() {
        let (fm2, idn2) = (fm.clone(), idn.clone());
        let r = nav_row(&idn.email, (!idn.name.is_empty()).then_some(idn.name.as_str()), Some("mail-send-symbolic"), move || identity_dialog(&fm2, Some(i), idn2.clone()));
        let x = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Remove")).css_classes(["flat"]).valign(gtk::Align::Center).build();
        let fm2 = fm.clone();
        x.connect_clicked(move |_| {
            fm2.identities.borrow_mut().remove(i);
            refresh_identities(&fm2);
        });
        r.add_suffix(&x);
        r.set_widget_name("identity-row");
        g.add(&r);
    }
    let fm2 = fm.clone();
    let add = nav_row(t("Add an identity"), None, Some("list-add-symbolic"), move || identity_dialog(&fm2, None, Identity::default()));
    add.set_widget_name("identity-row");
    g.add(&add);
}

fn find_rows(w: &gtk::Widget) -> Option<gtk::Widget> {
    if w.widget_name() == "identity-row" {
        return Some(w.clone());
    }
    let mut c = w.first_child();
    while let Some(x) = c {
        if let Some(f) = find_rows(&x) {
            return Some(f);
        }
        c = x.next_sibling();
    }
    None
}

/// Adds or changes one identity: the address, and optionally its own name and signature.
fn identity_dialog(fm: &Rc<Form>, index: Option<usize>, initial: Identity) {
    let b = vbox(8);
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    let address = adw::EntryRow::builder().title(t("Address")).text(&initial.email).input_purpose(gtk::InputPurpose::Email).build();
    crate::ui::hint::fits(&address);
    let name = adw::EntryRow::builder().title(t("Name (optional)")).text(&initial.name).build();
    crate::ui::hint::fits(&name);
    let sig = adw::EntryRow::builder().title(t("Signature (optional)")).text(&initial.signature).build();
    crate::ui::hint::fits(&sig);
    list.append(&address);
    list.append(&name);
    list.append(&sig);
    b.append(&list);
    let problem = label("", &["error", "caption"]);
    b.append(&problem);
    let d = adw::AlertDialog::new(Some(if index.is_none() { t("Add an identity") } else { t("Change identity") }), None);
    d.set_extra_child(Some(&b));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("OK"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_response_enabled("ok", !initial.email.is_empty());
    let check = {
        let (address, name, problem, d, fm) = (address.clone(), name.clone(), problem.clone(), d.clone(), fm.clone());
        move || {
            let clean = address.text().trim().to_string();
            let taken: Vec<String> = std::iter::once(fm.email.text().to_string()).chain(fm.identities.borrow().iter().enumerate().filter(|(i, _)| Some(*i) != index).map(|(_, x)| x.email.clone())).collect();
            let p = if clean.is_empty() {
                None
            } else if !valid_email(&clean) || crate::mail::has_control_chars(&clean) || crate::mail::has_control_chars(&name.text()) {
                Some(t("That isn't a valid address or name."))
            } else if taken.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
                Some(t("This account already sends from that address."))
            } else {
                None
            };
            problem.set_label(p.unwrap_or(""));
            d.set_response_enabled("ok", !clean.is_empty() && p.is_none());
        }
    };
    let c = check.clone();
    address.connect_changed(move |_| c());
    let c = check.clone();
    name.connect_changed(move |_| c());
    let fm2 = fm.clone();
    d.connect_response(None, move |_, r| {
        if r != "ok" {
            return;
        }
        let saved = Identity { email: address.text().trim().to_string(), name: name.text().trim().to_string(), signature: sig.text().trim_end().to_string() };
        match index {
            Some(i) => fm2.identities.borrow_mut()[i] = saved,
            None => fm2.identities.borrow_mut().push(saved),
        }
        refresh_identities(&fm2);
    });
    d.present(Some(fm.win.widget()));
}

fn build(fm: &Form) -> Option<Account> {
    let email = fm.email.text().trim().to_string();
    let (Some(imap), Some(smtp)) = (fm.imap.get(&email), fm.smtp.get(&email)) else {
        show_error(fm, t("Fill in both servers and their ports"));
        fm.show_servers.set(true);
        fm.servers_box.set_visible(true);
        return None;
    };
    let mut a = fm.existing.clone().unwrap_or_default();
    a.email = email;
    a.sender_name = fm.sender_name.text().trim().to_string();
    a.label = fm.label.text().trim().to_string();
    let b = fm.signature.buffer();
    a.signature = b.text(&b.start_iter(), &b.end_iter(), false).trim_end().to_string();
    a.notify = fm.notify.is_active();
    a.save_sent = fm.save_sent.is_active();
    a.imap = imap;
    a.smtp = smtp;
    a.trusted_certs = fm.trusted.borrow().clone();
    a.pgp_key = fm.pgp_key.borrow().clone();
    a.autocrypt = fm.autocrypt.is_active() && a.pgp_key.is_some();
    a.unified = fm.unified.is_active();
    a.identities = fm.identities.borrow().clone();
    a.color = fm.color.get();
    // Changed on the filters page, which opens from this one.
    if let Some(now) = accounts::get(&a.id) {
        a.sieve_port = now.sieve_port;
    }
    Some(a)
}

fn show_error(fm: &Form, e: &str) {
    fm.error.set_label(e);
    fm.error.set_visible(!e.is_empty());
    if e.is_empty() {
        return;
    }
    // The button that was off while signing in lost the focus, and the page moved along with it: back to where the error is.
    fm.submit_btn.grab_focus();
    let weak = fm.error.downgrade();
    glib::timeout_add_local_once(std::time::Duration::from_millis(60), move || {
        if let Some(e) = weak.upgrade()
            && let Some(v) = e.ancestor(gtk::Viewport::static_type()).and_downcast::<gtk::Viewport>()
        {
            v.scroll_to(&e, None);
        }
    });
}

fn not_saved() -> &'static str {
    t("This couldn't be saved on this phone, so nothing changed. Is its storage full?")
}

fn submit(fm: &Rc<Form>) {
    if fm.busy.get() {
        return;
    }
    show_error(fm, "");
    let email = fm.email.text().trim().to_string();
    if !valid_email(&email) {
        return show_error(fm, t("That isn't an email address"));
    }
    if accounts::unsupported(&email) {
        return show_error(fm, t("This provider doesn't let mail apps in (it has no IMAP), so it can't be added."));
    }
    // Settings shown on screen are what you see; otherwise they come from the address each time.
    if fm.existing.is_none() && !fm.show_servers.get() {
        apply_preset(fm);
    }
    let preset = accounts::preset_for(&email);
    if fm.existing.is_none() && preset.needs_host && fm.imap.host.text().trim().is_empty() {
        fm.show_servers.set(true);
        refresh(fm);
        return show_error(fm, t("Enter the address of your hydroxide or Proton Mail Bridge server below."));
    }
    let Some(a) = build(fm) else { return };
    if let Some(host) = accounts::refused_unencrypted(&a, fm.existing.as_ref()) {
        fm.show_servers.set(true);
        refresh(fm);
        return show_error(fm, &crate::i18n::f("“None” is only allowed for a server on your own network or VPN (a private address). Choose SSL/TLS or STARTTLS for {host}.", &[("host", &host)]));
    }
    let password = fm.password.text().to_string();
    let needs_test = match &fm.existing {
        None => true,
        Some(old) => !password.is_empty() || a.imap != old.imap || a.smtp != old.smtp || a.trusted_certs != old.trusted_certs || old.needs_password,
    };
    if needs_test && password.is_empty() {
        return show_error(fm, t("Enter the password"));
    }
    if !needs_test {
        // Only names, signature or switches changed: no need to sign in again.
        if !accounts::put(a) {
            return show_error(fm, not_saved());
        }
        finish(fm);
        return;
    }
    fm.busy.set(true);
    fm.busy_box.set_visible(true);
    fm.submit_btn.set_sensitive(false);
    let fm2 = fm.clone();
    rt::spawn_local(async move {
        let pw = accounts::clean_password(&a.email, &password);
        let (a2, pw2) = (a.clone(), pw.clone());
        let r = rt::run(async move {
            let tested = crate::mail::client::test(&a2, &pw2).await?;
            let mut stored = tested.clone();
            stored.needs_password = false;
            stored.password_no = accounts::new_id();
            if !accounts::save_password(&stored.id, &pw2).await {
                return Err(MailError::other(t("Something went wrong")));
            }
            Ok(stored)
        })
        .await;
        fm2.busy.set(false);
        fm2.busy_box.set_visible(false);
        fm2.submit_btn.set_sensitive(true);
        match r {
            Ok(stored) => {
                let id = stored.id.clone();
                let new = fm2.existing.is_none();
                crate::mail::client::close(&id);
                if !accounts::put(stored) {
                    if new {
                        rt::rt().spawn(async move { accounts::delete_password(&id).await });
                    }
                    return show_error(&fm2, not_saved());
                }
                if new {
                    crate::bg::forget_account(&id);
                }
                rt::spawn_local(async move {
                    let _ = rt::run(async move { crate::actions::refresh_folders(&id).await }).await;
                });
                finish(&fm2);
            }
            Err(MailError::Untrusted(cert)) => cert_dialog(&fm2, cert),
            Err(e) => {
                show_error(&fm2, &e.message());
                // A known address that didn't sign in: show what was tried, so it can be checked.
                if !matches!(e, MailError::Auth(_) | MailError::Refused(_)) {
                    fm2.show_servers.set(true);
                    refresh(&fm2);
                }
            }
        }
    });
}

fn finish(fm: &Form) {
    if fm.first {
        fm.win.show_main();
    } else {
        fm.win.pop();
        if fm.existing.is_none() {
            fm.win.show_main();
        }
    }
}

/// A certificate the phone doesn't trust: shown so you can decide to trust exactly this one.
fn cert_dialog(fm: &Rc<Form>, cert: crate::mail::UntrustedCert) {
    let b = vbox(6);
    b.append(&label(&f("{host} uses a certificate the phone doesn't trust: self-signed (like Proton Mail Bridge's) or from a private authority.", &[("host", &cert.host)]), &[]));
    for (title, value) in [
        (t("SHA-256 fingerprint"), crate::mail::net::pretty(&cert.fingerprint)),
        (t("Issued to"), cert.subject.clone()),
        (t("Issued by"), cert.issuer.clone()),
        (t("Valid until"), glib::DateTime::from_unix_local(cert.valid_until / 1000).ok().map(|d| crate::i18n::numeric_date(&d)).unwrap_or_default()),
    ] {
        b.append(&label(&title.to_uppercase(), &["section-label"]));
        let v = label(&value, &["data"]);
        v.set_selectable(true);
        b.append(&v);
    }
    b.append(&label(t("Only trust it if you know this is your own server. MailCtrl then accepts exactly this certificate for the account, and nothing else."), &["caption", "dim-label"]));
    let d = adw::AlertDialog::new(Some(t("Trust this server?")), None);
    d.set_extra_child(Some(&b));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Trust it"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
    // Enter doesn't trust a server.
    d.set_default_response(Some("cancel"));
    let fm2 = fm.clone();
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            let fp = cert.fingerprint.clone();
            if !fm2.trusted.borrow().contains(&fp) {
                fm2.trusted.borrow_mut().push(fp);
            }
            refresh(&fm2);
            submit(&fm2);
        }
    });
    d.present(Some(fm.win.widget()));
    auto_respond(&d);
}

fn speed_test(fm: &Rc<Form>, b: &gtk::Button) {
    let Some(a) = fm.existing.clone() else { return };
    b.set_sensitive(false);
    let (fm2, b2) = (fm.clone(), b.clone());
    rt::spawn_local(async move {
        let r = rt::run(async move { crate::mail::client::speed_test(&a.id).await }).await;
        b2.set_sensitive(true);
        let body = vbox(4);
        match r {
            Ok(r) => {
                let line = |l: &str, ms: u64| {
                    let row = hbox(8);
                    let a = label(l, &[]);
                    a.set_hexpand(true);
                    row.append(&a);
                    row.append(&gtk::Label::builder().label(f("{n} ms", &[("n", &ms)])).css_classes(["dim-label"]).build());
                    row
                };
                body.append(&line(t("Finding the server"), r.lookup_ms));
                body.append(&line(t("Signing in"), r.sign_in_ms));
                body.append(&line(t("Round trip"), r.round_trip_ms));
                body.append(&line(t("Opening the inbox"), r.open_inbox_ms));
                body.append(&line(&plural(r.listed as i64, "Listing {n} message", "Listing {n} messages", &[]), r.list_ms));
                if let (Some(ms), Some(kb)) = (r.open_ms, r.open_kb) {
                    body.append(&line(&f("Downloading the newest message ({n} KB)", &[("n", &kb)]), ms));
                }
                let mut notes = vec![if r.compressed { t("Compression is on: the server sends less data.") } else { t("The server doesn't offer compression.") }];
                if !r.encrypted {
                    notes.push(t("This connection isn't encrypted, so it should only be used inside a VPN."));
                }
                notes.push(if r.round_trip_ms > 150 {
                    t("The round trip is slow: every request waits on the network. If you reach this server through a VPN, check that it connects directly (with Tailscale, \"tailscale ping\" shows \"via DERP\" when traffic goes through a relay).")
                } else if r.list_ms > 2000 || r.open_ms.unwrap_or(0) > 2000 {
                    t("The network is quick, but the server is slow to answer. hydroxide fetches and decrypts every message from Proton when it's asked for it; Proton Mail Bridge keeps a local copy and answers faster.")
                } else {
                    t("The network and the server both answer quickly.")
                });
                for n in notes {
                    let l = label(n, &["caption", "dim-label"]);
                    l.set_margin_top(6);
                    body.append(&l);
                }
            }
            Err(e) => body.append(&label(&e.message(), &[])),
        }
        let d = adw::AlertDialog::new(Some(t("Connection speed")), None);
        d.set_extra_child(Some(&body));
        d.add_response("close", t("Close"));
        d.present(Some(fm2.win.widget()));
    });
}

fn remove_account(fm: &Rc<Form>) {
    let Some(a) = fm.existing.clone() else { return };
    let fm2 = fm.clone();
    let mut body = t("MailCtrl forgets this account, its password, its drafts and its message list. Your mail stays on the server.").to_string();
    if accounts::has_kept() {
        body += &format!("\n\n{}", t("A damaged list of accounts that MailCtrl kept is removed too, because this sign-in may be in it."));
    }
    confirm(fm.win.widget(), &f("Remove {account}?", &[("account", &a.title())]), &body, t("Remove account"), true, move || {
        let id = a.id.clone();
        // From the disk first: an account that comes back at the next start isn't removed.
        if !accounts::remove(&id) {
            return fm2.win.toast_long(not_saved());
        }
        crate::mail::client::close(&id);
        crate::bg::forget_account(&id);
        drafts::delete_for_account(&id);
        later::forget_account(&id);
        crate::data::draft_files::tidy();
        later::forget_snoozed(|z| z.account_id == id);
        crate::data::pending::forget_account(&id);
        cache::clear_account(&id);
        crate::mail::store::clear_account(&id);
        if accounts::all().is_empty() {
            crate::data::forget_unreadable();
        }
        if prefs::load().default_account == id {
            prefs::update(|p| p.default_account.clear());
        }
        let id2 = id.clone();
        accounts::ask_again(&id);
        rt::rt().spawn(async move { accounts::delete_password(&id2).await });
        fm2.win.show_main();
    });
}
