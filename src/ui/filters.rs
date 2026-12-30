// SPDX-License-Identifier: GPL-3.0-only
//! Filters on the mail server: rules picked from choices, an answer while you're away, and the scripts that
//! another program made there.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;

use crate::actions::{self, OnServer};
use crate::data::accounts;
use crate::data::filters::{Away, Field, Filters, Op, Rule, When};
use crate::i18n::{f, t};
use crate::mail::{MailError, decode_mutf7};
use crate::rt;
use crate::ui::widgets::*;
use crate::ui::window::Window;
use crate::ui::you::sub_page;

struct Page {
    win: Window,
    account: String,
    col: gtk::Box,
    state: RefCell<OnServer>,
    /// Counts the times it was read, so a slow answer never replaces a later one.
    turn: Cell<u32>,
}

fn valid_address(a: &str) -> bool {
    a.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')) && !a.contains([' ', ',', ';', '<', '>', '"']) && !crate::mail::has_control_chars(a)
}

pub fn page(win: &Window, account: &str) -> adw::NavigationPage {
    let p = Rc::new(Page { win: win.clone(), account: account.into(), col: column(), state: Default::default(), turn: Cell::new(0) });
    p.load(None);
    sub_page(t("Filters"), &scrolled(&p.col))
}

impl Page {
    /// Reads what the server has; [note] is said above it.
    fn load(self: &Rc<Self>, note: Option<String>) {
        clear(&self.col);
        self.col.append(&spinner());
        self.turn.set(self.turn.get() + 1);
        let (me, turn, id) = (self.clone(), self.turn.get(), self.account.clone());
        rt::spawn_local(async move {
            let r = rt::run(async move { actions::filters(&id).await }).await;
            if me.turn.get() != turn {
                return;
            }
            clear(&me.col);
            match r {
                Ok(s) => {
                    if let Some(n) = note {
                        me.col.append(&label(&n, &["banner-error"]));
                    }
                    *me.state.borrow_mut() = s;
                    me.show();
                }
                Err(e) => me.failed(&e),
            }
        });
    }

    /// The filter service can't be reached: why, and the port to change.
    fn failed(self: &Rc<Self>, e: &MailError) {
        self.col.append(&label(&e.message(), &["banner-error"]));
        let Some(a) = accounts::get(&self.account) else { return };
        if matches!(e, MailError::PasswordNeeded | MailError::Locked) {
            return;
        }
        let g = group(None, Some(t("Filters need a mail server with ManageSieve. Your provider can tell whether it has that, and on which port.")));
        let port = adw::EntryRow::builder().title(t("Port for filters")).text(a.sieve_port.to_string()).input_purpose(gtk::InputPurpose::Digits).build();
        crate::ui::hint::fits(&port);
        g.add(&port);
        self.col.append(&g);
        let me = self.clone();
        let again = move || {
            let Some(n) = port.text().trim().parse::<u16>().ok().filter(|n| *n > 0) else {
                port.add_css_class("error");
                return;
            };
            accounts::update(&me.account, |x| x.sieve_port = n);
            me.load(None);
        };
        self.col.append(&pill(t("Try again"), true, move |_| again()));
    }

    fn folder(&self, name: &str) -> String {
        crate::data::cache::folders(&self.account).iter().find(|x| decode_mutf7(&x.full_name) == name).map(crate::ui::list::folder_name).unwrap_or_else(|| name.to_string())
    }

    fn show(self: &Rc<Self>) {
        let s = self.state.borrow().clone();
        if s.changed {
            self.col.append(&label(t("Another program changed the script that holds MailCtrl's rules. It's below, as text. Delete it to make rules here again."), &["banner-error"]));
        } else {
            let not_used = !s.active && !s.filters.rules.is_empty();
            let g = group(Some(t("Rules")), Some(t("The server goes through them from top to bottom for every new message, also when your phone is off.")));
            for (i, r) in s.filters.rules.iter().enumerate() {
                let (title, sub) = self.words(r);
                let sub = if r.on { sub } else { format!("{} · {sub}", t("Off")) };
                let me = self.clone();
                g.add(&nav_row(&title, Some(&sub), Some("mailctrl-filter-symbolic"), move || me.edit(Some(i))));
            }
            let me = self.clone();
            g.add(&nav_row(t("Add a rule"), None, Some("list-add-symbolic"), move || me.edit(None)));
            if not_used {
                let me = self.clone();
                g.add(&action_row(t("Use these rules"), Some(t("Now they aren't in use")), Some("object-select-symbolic"), move || {
                    let f = me.state.borrow().filters.clone();
                    me.save(f, None, None);
                }));
            }
            self.col.append(&g);
            let g = group(None, None);
            let me = self.clone();
            let on = s.active && s.filters.away.on;
            g.add(&nav_row(t("Answer while away"), Some(if on { t("On") } else { t("Off") }), Some("mailctrl-schedule-symbolic"), move || me.away()));
            self.col.append(&g);
        }
        if !s.others.is_empty() {
            let g = group(Some(t("Other scripts on the server")), None);
            for (n, on) in &s.others {
                let (me, n2) = (self.clone(), n.clone());
                g.add(&nav_row(n, Some(if *on { t("In use") } else { t("Not in use") }), Some("text-x-generic-symbolic"), move || me.script(&n2)));
            }
            self.col.append(&g);
        }
    }

    /// A rule in words: what it looks for, and what it does.
    fn words(&self, r: &Rule) -> (String, String) {
        let when: Vec<String> = r.when.iter().filter(|w| !w.text.trim().is_empty()).map(|w| format!("{} {} “{}”", field(w.field), op(w.op).to_lowercase(), w.text.trim())).collect();
        let mut then = vec![];
        if !r.folder.is_empty() {
            then.push(f("Move to {folder}", &[("folder", &self.folder(&r.folder))]));
        }
        if r.seen {
            then.push(t("Mark as read").to_string());
        }
        if r.flagged {
            then.push(t("Flag").to_string());
        }
        if !r.forward.is_empty() {
            then.push(f("Forward to {address}", &[("address", &r.forward)]));
        }
        (when.join(if r.any { t(" or ") } else { t(" and ") }), then.join(" · "))
    }

    /// Sends the rules to the server; the page that made them closes when it has them.
    fn save(self: &Rc<Self>, new: Filters, from: Option<(adw::NavigationPage, gtk::Button)>, error: Option<gtk::Label>) {
        let state = self.state.borrow().clone();
        // Without "include" only one script can be in use.
        if let Some((n, _)) = state.others.iter().find(|(_, on)| *on && !state.both()) {
            let me = self.clone();
            confirm(self.win.widget(), t("Use MailCtrl's rules?"), &f("“{name}” is in use now. This server can use only one script at a time, so that one is put out of use. It isn't deleted.", &[("name", n)]), t("Use them"), false, move || me.send(new.clone(), from.clone(), error.clone()));
            return;
        }
        self.send(new, from, error);
    }

    fn send(self: &Rc<Self>, new: Filters, from: Option<(adw::NavigationPage, gtk::Button)>, error: Option<gtk::Label>) {
        if let Some((_, b)) = &from {
            b.set_sensitive(false);
        }
        let (me, id, before) = (self.clone(), self.account.clone(), self.state.borrow().filters.clone());
        rt::spawn_local(async move {
            let r = rt::run(async move { actions::save_filters(&id, &before, new).await }).await;
            if let Some((_, b)) = &from {
                b.set_sensitive(true);
            }
            match (r, error, from) {
                (Ok(()), _, from) => {
                    if from.is_some_and(|(p, _)| p.is_mapped()) {
                        me.win.pop();
                    }
                    me.win.toast(t("Saved on the server"));
                    me.load(None);
                }
                (Err(e), Some(l), _) => {
                    l.set_label(&e.message());
                    l.set_visible(true);
                    // What was typed stays; the page under it shows what's there now.
                    me.load(None);
                }
                (Err(e), None, _) => me.load(Some(e.message())),
            }
        });
    }

    fn edit(self: &Rc<Self>, index: Option<usize>) {
        let old = index.and_then(|i| self.state.borrow().filters.rules.get(i).cloned());
        let rule = Rc::new(RefCell::new(old.clone().unwrap_or_default()));
        let col = column();
        let on = switch_row(t("Use this rule"), None, None, rule.borrow().on, {
            let r = rule.clone();
            move |v| r.borrow_mut().on = v
        });
        if index.is_some() {
            let g = group(None, None);
            g.add(&on);
            col.append(&g);
        }
        let conditions = vbox(12);
        col.append(&conditions);
        show_conditions(&conditions, &rule);

        let g = group(Some(t("Then")), None);
        let folder = action_row(t("Move to…"), None, Some("folder-symbolic"), || {});
        let stay = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Leave it in the Inbox")).css_classes(["flat", "circular"]).valign(gtk::Align::Center).build();
        folder.add_suffix(&stay);
        let tell = {
            let (me, folder, stay, rule) = (Rc::downgrade(self), folder.downgrade(), stay.downgrade(), rule.clone());
            move || {
                let (Some(me), Some(folder), Some(stay)) = (me.upgrade(), folder.upgrade(), stay.upgrade()) else { return };
                let name = rule.borrow().folder.clone();
                folder.set_subtitle(&gtk::glib::markup_escape_text(&if name.is_empty() { t("It stays in the Inbox").to_string() } else { me.folder(&name) }));
                stay.set_visible(!name.is_empty());
            }
        };
        tell();
        let (me, r, t2) = (self.clone(), rule.clone(), tell.clone());
        folder.connect_activated(move |_| {
            let (r, t2) = (r.clone(), t2.clone());
            crate::ui::list::folder_picker(&me.win, &me.account, [actions::INBOX.to_string()].into(), move |x| {
                r.borrow_mut().folder = decode_mutf7(&x.full_name);
                t2();
            });
        });
        let r = rule.clone();
        stay.connect_clicked(move |_| {
            r.borrow_mut().folder.clear();
            tell();
        });
        g.add(&folder);
        let r = rule.clone();
        g.add(&switch_row(t("Mark as read"), None, Some("mailctrl-mark-read-symbolic"), rule.borrow().seen, move |v| r.borrow_mut().seen = v));
        let r = rule.clone();
        g.add(&switch_row(t("Flag"), None, Some("mailctrl-flag-symbolic"), rule.borrow().flagged, move |v| r.borrow_mut().flagged = v));
        let forward = adw::EntryRow::builder().title(t("Forward to (optional)")).text(&rule.borrow().forward).input_purpose(gtk::InputPurpose::Email).build();
        crate::ui::hint::fits(&forward);
        g.add(&forward);
        let r = rule.clone();
        g.add(&switch_row(t("Then stop"), Some(t("The rules below this one don't look at the message any more")), None, rule.borrow().stop, move |v| r.borrow_mut().stop = v));
        col.append(&g);

        let error = label("", &["banner-error"]);
        error.set_visible(false);
        col.append(&error);
        let save = pill(t("Save"), true, |_| {});
        col.append(&save);
        let page = sub_page(if index.is_some() { t("Change rule") } else { t("Add a rule") }, &scrolled(&col));
        {
            let (me, page, error, rule, old) = (self.clone(), page.downgrade(), error.clone(), rule.clone(), old.clone());
            save.connect_clicked(move |b| {
                let Some(page) = page.upgrade() else { return };
                let address = forward.text().trim().to_string();
                let mut r = rule.borrow().clone();
                r.forward = address.clone();
                r.when.retain(|w| !w.text.trim().is_empty());
                let problem = if !address.is_empty() && !valid_address(&address) {
                    Some(t("That isn't a valid address or name."))
                } else if r.when.is_empty() {
                    Some(t("Type what to look for."))
                } else if !r.complete() {
                    Some(t("Pick what has to happen with the message."))
                } else {
                    None
                };
                error.set_visible(problem.is_some());
                if let Some(p) = problem {
                    error.set_label(p);
                    return;
                }
                let mut f = me.state.borrow().filters.clone();
                // Found again by what it was: the rules may have been read anew since.
                match f.rules.iter().position(|x| Some(x) == old.as_ref()) {
                    Some(i) => f.rules[i] = r,
                    None => f.rules.push(r),
                }
                me.save(f, Some((page, b.clone())), Some(error.clone()));
            });
        }
        if let (Some(i), Some(old)) = (index, old) {
            let change = |what: fn(&mut Vec<Rule>, usize)| {
                let (me, page, error, old) = (self.clone(), page.downgrade(), error.clone(), old.clone());
                move |b: &gtk::Button| {
                    let Some(page) = page.upgrade() else { return };
                    let mut f = me.state.borrow().filters.clone();
                    if let Some(i) = f.rules.iter().position(|x| *x == old) {
                        what(&mut f.rules, i);
                        me.save(f, Some((page, b.clone())), Some(error.clone()));
                    }
                }
            };
            if i > 0 {
                col.append(&button(t("Move up"), Some("go-up-symbolic"), change(|r, i| r.swap(i, i.saturating_sub(1)))));
            }
            let del = change(|r, i| {
                r.remove(i);
            });
            let w = self.win.clone();
            let b = button(t("Delete rule"), Some("user-trash-symbolic"), move |b| {
                let (del, b) = (del.clone(), b.clone());
                confirm(w.widget(), t("Delete this rule?"), t("New mail isn't sorted by it any more. Mail that was moved stays where it is."), t("Delete"), true, move || del(&b));
            });
            b.add_css_class("destructive-action");
            col.append(&b);
        }
        self.win.push(&page);
    }

    fn away(self: &Rc<Self>) {
        let away = self.state.borrow().filters.away.clone();
        let col = column();
        let g = group(None, Some(t("The server sends this to people who write to you, at most once a week to each. Mailing lists don't get it.")));
        let on = switch_row(t("Answer while away"), None, None, away.on, |_| {});
        let subject = adw::EntryRow::builder().title(t("Subject (optional)")).text(&away.subject).build();
        crate::ui::hint::fits(&subject);
        g.add(&on);
        g.add(&subject);
        col.append(&g);
        col.append(&label(t("Message"), &["section-label"]));
        let text = text_box(&col, &away.text, 140);
        let error = label("", &["banner-error"]);
        error.set_visible(false);
        col.append(&error);
        let save = pill(t("Save"), true, |_| {});
        col.append(&save);
        let page = sub_page(t("Answer while away"), &scrolled(&col));
        let (me, p) = (self.clone(), page.downgrade());
        save.connect_clicked(move |b| {
            let Some(page) = p.upgrade() else { return };
            let new = Away { on: on.is_active(), subject: subject.text().trim().to_string(), text: typed(&text) };
            error.set_visible(new.on && new.text.trim().is_empty());
            if error.is_visible() {
                error.set_label(t("Type the answer first."));
                return;
            }
            let mut f = me.state.borrow().filters.clone();
            f.away = new;
            me.save(f, Some((page, b.clone())), Some(error.clone()));
        });
        self.win.push(&page);
    }

    /// A script another program made, as text.
    fn script(self: &Rc<Self>, name: &str) {
        let col = column();
        col.append(&spinner());
        let page = sub_page(name, &scrolled(&col));
        self.win.push(&page);
        let (me, name, page) = (self.clone(), name.to_string(), page.downgrade());
        rt::spawn_local(async move {
            let (id, n) = (me.account.clone(), name.clone());
            let r = rt::run(async move { actions::filter_script(&id, &n).await }).await;
            clear(&col);
            let error = label("", &["banner-error"]);
            let text = match r {
                Ok(s) => s,
                Err(e) => {
                    error.set_label(&e.message());
                    col.append(&error);
                    return;
                }
            };
            error.set_visible(false);
            let used = me.state.borrow().others.iter().any(|(n, on)| *n == name && *on);
            let view = text_box(&col, &text, 260);
            view.set_monospace(true);
            col.append(&error);
            // One action on the server; then this page closes, or says what's wrong.
            let act = Rc::new(move |b: &gtk::Button, what: What| {
                b.set_sensitive(false);
                error.set_visible(false);
                let (me, b, page, error, id, name) = (me.clone(), b.clone(), page.clone(), error.clone(), me.account.clone(), name.clone());
                rt::spawn_local(async move {
                    let r = rt::run(async move {
                        match what {
                            What::Save(text) => actions::save_filter_script(&id, &name, &text).await,
                            What::Use(on) => actions::use_filter_script(&id, &name, on).await,
                            What::Delete => actions::delete_filter_script(&id, &name).await,
                        }
                    })
                    .await;
                    b.set_sensitive(true);
                    match r {
                        Ok(()) => {
                            if page.upgrade().is_some_and(|p| p.is_mapped()) {
                                me.win.pop();
                            }
                            me.load(None);
                        }
                        Err(e) => {
                            error.set_label(&e.message());
                            error.set_visible(true);
                        }
                    }
                });
            });
            let (a, v) = (act.clone(), view.clone());
            col.append(&pill(t("Save"), true, move |b| a(b, What::Save(typed(&v)))));
            let a = act.clone();
            col.append(&button(if used { t("Stop using it") } else { t("Use it") }, None, move |b| a(b, What::Use(!used))));
            let del = button(t("Delete"), Some("user-trash-symbolic"), move |b| {
                let (a, b2) = (act.clone(), b.clone());
                confirm(b, t("Delete this script?"), t("It's deleted from the server and can't be brought back."), t("Delete"), true, move || a(&b2, What::Delete));
            });
            del.add_css_class("destructive-action");
            col.append(&del);
        });
    }
}

enum What {
    Save(String),
    Use(bool),
    Delete,
}

fn field(f: Field) -> &'static str {
    match f {
        Field::From => t("From"),
        Field::To => t("To or Cc"),
        Field::Subject => t("Subject"),
        Field::List => t("Mailing list"),
    }
}

fn op(o: Op) -> &'static str {
    match o {
        Op::Contains => t("Contains"),
        Op::Is => t("Is exactly"),
        Op::Not => t("Doesn't contain"),
    }
}

/// What the rule looks for: one group for each condition.
fn show_conditions(b: &gtk::Box, rule: &Rc<RefCell<Rule>>) {
    clear(b);
    let count = rule.borrow().when.len();
    if count > 1 {
        let g = group(None, None);
        let r = rule.clone();
        g.add(&choice_row(t("When"), vec![(false, t("All of these are so").to_string()), (true, t("One of these is so").to_string())], Some(rule.borrow().any), None, move |v| r.borrow_mut().any = v));
        b.append(&g);
    }
    for i in 0..count {
        let w = rule.borrow().when[i].clone();
        let g = group((i == 0).then_some(t("If")), None);
        let r = rule.clone();
        g.add(&choice_row(t("Look in"), [Field::From, Field::To, Field::Subject, Field::List].map(|x| (x, field(x).to_string())).to_vec(), Some(w.field), None, move |v| r.borrow_mut().when[i].field = v));
        let r = rule.clone();
        g.add(&choice_row(t("The text"), [Op::Contains, Op::Is, Op::Not].map(|x| (x, op(x).to_string())).to_vec(), Some(w.op), None, move |v| r.borrow_mut().when[i].op = v));
        let e = adw::EntryRow::builder().title(t("Text to look for")).text(&w.text).build();
        crate::ui::hint::fits(&e);
        let r = rule.clone();
        e.connect_changed(move |e| r.borrow_mut().when[i].text = e.text().to_string());
        if count > 1 {
            let x = gtk::Button::builder().icon_name("user-trash-symbolic").tooltip_text(t("Remove")).css_classes(["flat", "circular"]).valign(gtk::Align::Center).build();
            let (b, r) = (b.clone(), rule.clone());
            x.connect_clicked(move |_| {
                r.borrow_mut().when.remove(i);
                let (b, r) = (b.clone(), r.clone());
                gtk::glib::idle_add_local_once(move || show_conditions(&b, &r));
            });
            e.add_suffix(&x);
        }
        g.add(&e);
        b.append(&g);
    }
    let (b2, r) = (b.clone(), rule.clone());
    let add = flat(t("Add another condition"), move |_| {
        r.borrow_mut().when.push(When::default());
        let (b, r) = (b2.clone(), r.clone());
        gtk::glib::idle_add_local_once(move || show_conditions(&b, &r));
    });
    add.set_halign(gtk::Align::Start);
    b.append(&add);
}

fn text_box(col: &gtk::Box, text: &str, height: i32) -> gtk::TextView {
    let v = gtk::TextView::builder().wrap_mode(gtk::WrapMode::WordChar).top_margin(8).bottom_margin(8).left_margin(10).right_margin(10).accepts_tab(false).css_classes(["compose-body"]).build();
    v.buffer().set_text(&text.replace("\r\n", "\n"));
    v.set_size_request(-1, height);
    crate::ui::widgets::follows_width(&v);
    crate::ui::widgets::follows_cursor(&v);
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("compose-frame");
    frame.append(&v);
    col.append(&frame);
    v
}

fn typed(v: &gtk::TextView) -> String {
    let b = v.buffer();
    b.text(&b.start_iter(), &b.end_iter(), false).to_string()
}
