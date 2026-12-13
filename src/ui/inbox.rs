// SPDX-License-Identifier: GPL-3.0-only
//! The Inbox tab (InboxScreen.kt): every account's inbox together ("All inboxes"), or one account's; one
//! folder of one account; and a conversation.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::actions::INBOX;
use crate::data::{accounts, cache, prefs};
use crate::events::Event;
use crate::i18n::{f, t};
use crate::mail::{FolderRole, MailError, MessageHeader};
use crate::rt;
use crate::ui::list::{ListConfig, MessageList, selection_title};
use crate::ui::widgets::*;
use crate::ui::window::Window;

/// Which inboxes the Inbox tab shows: the chosen account, or "All inboxes" made of the accounts in it (all
/// of them when none is). With one account, or "All inboxes" off, the first account.
fn selection(chosen: Option<&str>) -> (bool, Option<String>, Vec<String>) {
    let all = accounts::all();
    let unified = prefs::load().unified_inbox && all.len() > 1;
    let selected = chosen.filter(|id| all.iter().any(|a| a.id == *id)).map(String::from).or_else(|| if unified { None } else { all.first().map(|a| a.id.clone()) });
    let mut in_all: Vec<String> = all.iter().filter(|a| a.unified).map(|a| a.id.clone()).collect();
    if in_all.is_empty() {
        in_all = all.iter().map(|a| a.id.clone()).collect();
    }
    let ids = match &selected {
        Some(id) => vec![id.clone()],
        None => in_all,
    };
    (unified, selected, ids)
}

/// The tab's big title with a button or two at the end (TabTitle).
pub fn tab_title(h: &adw::HeaderBar, title: &str) -> gtk::Stack {
    let st = gtk::Stack::new();
    st.add_named(&gtk::Label::builder().label(title).css_classes(["tab-title"]).margin_start(6).build(), Some("title"));
    h.pack_start(&st);
    st
}

/// The unread count as one glowing ring, lit for its share of the messages shown (PulseRingHero).
fn hero() -> (gtk::Box, Rc<Cell<(i64, f64)>>, gtk::Label) {
    let state = Rc::new(Cell::new((0i64, 0.0f64)));
    let b = hbox(18);
    b.add_css_class("hero");
    let area = gtk::DrawingArea::builder().content_width(76).content_height(76).build();
    let st = state.clone();
    area.set_draw_func(move |a, cr, w, h| {
        let (n, frac) = st.get();
        let (w, h) = (w as f64, h as f64);
        let r = w.min(h) / 2.0 - 5.0;
        let accent = a.color();
        cr.set_line_width(6.0);
        cr.set_source_rgba(accent.red() as f64, accent.green() as f64, accent.blue() as f64, 0.15);
        cr.arc(w / 2.0, h / 2.0, r, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
        let style = adw::StyleManager::default();
        let (ar, ag, ab) = if style.is_dark() { (0x81 as f64 / 255.0, 0x8C as f64 / 255.0, 0xF8 as f64 / 255.0) } else { (0x43 as f64 / 255.0, 0x38 as f64 / 255.0, 0xCA as f64 / 255.0) };
        cr.set_source_rgb(ar, ag, ab);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        let start = -std::f64::consts::FRAC_PI_2;
        if frac > 0.0 {
            cr.arc(w / 2.0, h / 2.0, r, start, start + std::f64::consts::TAU * frac.min(1.0));
            let _ = cr.stroke();
        }
        let _ = n;
    });
    let number = gtk::Label::builder().css_classes(["hero-number"]).build();
    let ov = gtk::Overlay::new();
    ov.set_child(Some(&area));
    ov.add_overlay(&number);
    b.append(&ov);
    let col = vbox(2);
    col.set_valign(gtk::Align::Center);
    col.append(&gtk::Label::builder().label(t("Unread").to_uppercase()).css_classes(["hero-label"]).xalign(0.0).build());
    let line = gtk::Label::builder().xalign(0.0).css_classes(["title-4"]).ellipsize(gtk::pango::EllipsizeMode::End).build();
    col.append(&line);
    b.append(&col);
    let (num2, area2) = (number.clone(), area.clone());
    let st2 = state.clone();
    // Redrawn by whoever changes the state (set_hero below).
    number.set_widget_name("hero-number");
    let _ = (num2, area2, st2);
    (b, state, line)
}

fn set_hero(b: &gtk::Box, state: &Rc<Cell<(i64, f64)>>, line: &gtk::Label, unread: i64, shown: usize, title: &str) {
    let frac = if shown > 0 { (unread as f64 / shown as f64).min(1.0) } else { 0.0 };
    state.set((unread, frac));
    line.set_label(title);
    // The overlay's label and the ring.
    if let Some(ov) = b.first_child().and_downcast::<gtk::Overlay>() {
        if let Some(area) = ov.child() {
            area.queue_draw();
        }
        let mut c = ov.first_child();
        while let Some(w) = c {
            if let Ok(l) = w.clone().downcast::<gtk::Label>() {
                l.set_label(&unread.to_string());
            }
            c = w.next_sibling();
        }
    }
}

/// Easter egg: an empty inbox is inbox zero, with a small bobbing island.
fn inbox_zero() -> gtk::Box {
    let b = vbox(10);
    b.set_valign(gtk::Align::Center);
    b.set_margin_top(48);
    b.set_margin_start(32);
    b.set_margin_end(32);
    let island = gtk::Label::builder().label("🏝️").css_classes(["island"]).build();
    b.append(&island);
    let title = gtk::Label::builder().label(t("Inbox zero 🎉")).css_classes(["title-2"]).justify(gtk::Justification::Center).wrap(true).build();
    b.append(&title);
    let body = gtk::Label::builder().label(t("Nothing left to read. Go outside, the sun misses you.")).css_classes(["dim-label"]).justify(gtk::Justification::Center).wrap(true).build();
    b.append(&body);
    let start = glib::monotonic_time();
    island.add_tick_callback(move |w, _| {
        let s = (glib::monotonic_time() - start) as f64 / 1_000_000.0;
        let bob = (s * std::f64::consts::PI / 1.8).sin() * 6.0;
        w.set_margin_top((6.0 + bob) as i32);
        w.set_margin_bottom((6.0 - bob) as i32);
        glib::ControlFlow::Continue
    });
    b
}

/// "Couldn't refresh …": tap to try again, or to type the password again when it's needed.
fn problem_banner(win: &Window, account_id: &str, e: &MailError, retry: Rc<dyn Fn()>) -> gtk::Widget {
    let title = accounts::get(account_id).map(|a| a.title()).unwrap_or_default();
    let needs_password = matches!(e, MailError::PasswordNeeded);
    let body = match e {
        MailError::PasswordNeeded => t("The password is needed again. Tap to enter it.").to_string(),
        MailError::Locked => t("MailCtrl is locked. Unlock it to check this account.").to_string(),
        _ => format!("{} · {}", e.message(), t("Tap to try again")),
    };
    let r = adw::ActionRow::builder().title(glib::markup_escape_text(&f("Couldn't refresh {account}", &[("account", &title)]))).subtitle(glib::markup_escape_text(&body)).activatable(true).build();
    r.set_subtitle_lines(3);
    let icon = gtk::Image::from_icon_name(if needs_password { "mailctrl-key-symbolic" } else { "dialog-warning-symbolic" });
    icon.add_css_class("error");
    r.add_prefix(&icon);
    let (w, id) = (win.clone(), account_id.to_string());
    r.connect_activated(move |_| {
        if needs_password {
            w.push(&crate::ui::setup::page(&w, Some(id.clone()), false));
        } else {
            retry();
        }
    });
    let l = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).margin_start(12).margin_end(12).margin_top(6).margin_bottom(6).build();
    l.append(&r);
    l.upcast()
}

/// The floating "Write" button.
fn write_button(win: &Window, account: Option<String>) -> gtk::Button {
    let c = adw::ButtonContent::builder().label(t("Write")).icon_name("mailctrl-write-symbolic").build();
    let b = gtk::Button::builder().child(&c).css_classes(["suggested-action", "pill"]).halign(gtk::Align::End).valign(gtk::Align::End).margin_end(20).margin_bottom(96).build();
    let w = win.clone();
    b.connect_clicked(move |_| crate::ui::compose::open(&w, crate::ui::compose::Mode::New { account: account.clone(), to: None }));
    b
}

pub fn tab(win: &Window, h: &adw::HeaderBar) -> gtk::Widget {
    let title_stack = tab_title(h, t("Inbox"));
    let mark_all = gtk::Button::builder().icon_name("mailctrl-done-all-symbolic").tooltip_text(t("Mark all as read")).css_classes(["flat"]).visible(false).build();
    h.pack_end(&mark_all);
    let chosen: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let col = vbox(0);
    let chips_holder = vbox(0);
    let problems_box = vbox(0);
    col.append(&chips_holder);
    col.append(&problems_box);
    let (hero_box, hero_state, hero_line) = hero();
    let list = MessageList::new(win, ListConfig { account_names: true, show_recipients: false, threaded: true, hide_snoozed: true }, Some(hero_box.upcast_ref()), &inbox_zero());
    col.append(&list.widget());
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&col));
    let write = write_button(win, None);
    overlay.add_overlay(&write);
    let problems: Rc<RefCell<HashMap<String, MailError>>> = Rc::new(RefCell::new(HashMap::new()));
    let refreshing = Rc::new(Cell::new(false));
    let has_more: Rc<RefCell<HashMap<String, bool>>> = Rc::new(RefCell::new(HashMap::new()));

    struct Ctx {
        win: Window,
        list: Rc<MessageList>,
        chosen: Rc<RefCell<Option<String>>>,
        chips_holder: gtk::Box,
        problems_box: gtk::Box,
        problems: Rc<RefCell<HashMap<String, MailError>>>,
        refreshing: Rc<Cell<bool>>,
        has_more: Rc<RefCell<HashMap<String, bool>>>,
        hero_box: gtk::Box,
        hero_state: Rc<Cell<(i64, f64)>>,
        hero_line: gtk::Label,
        mark_all: gtk::Button,
    }
    let ctx = Rc::new(Ctx { win: win.clone(), list: list.clone(), chosen, chips_holder, problems_box, problems, refreshing, has_more, hero_box, hero_state, hero_line, mark_all: mark_all.clone() });

    fn show(c: &Rc<Ctx>) {
        let (unified, selected, ids) = selection(c.chosen.borrow().as_deref());
        let headers: Vec<MessageHeader> = match &selected {
            Some(id) => cache::messages(id, INBOX),
            None => cache::unified_inbox(&ids, 600),
        };
        let unread_by = cache::inbox_unread_by_account();
        let unread: i64 = match &selected {
            Some(id) => *unread_by.get(id).unwrap_or(&0) as i64,
            None => headers.iter().filter(|h| !h.seen).count() as i64,
        };
        let all = accounts::all();
        let title = selected.as_ref().and_then(|id| all.iter().find(|a| a.id == *id)).map(|a| a.title()).unwrap_or_else(|| t("All inboxes").into());
        set_hero(&c.hero_box, &c.hero_state, &c.hero_line, unread, headers.len(), &title);
        c.mark_all.set_visible(unread > 0);
        // Account chips.
        clear(&c.chips_holder);
        if all.len() > 1 {
            let with_count = |label: &str, n: usize| if n > 0 { format!("{label} · {n}") } else { label.to_string() };
            let mut items: Vec<(Option<String>, String)> = vec![];
            if unified {
                let (_, _, in_all) = selection(None);
                let n: usize = in_all.iter().map(|id| unread_by.get(id).copied().unwrap_or(0)).sum();
                items.push((None, with_count(t("All inboxes"), n)));
            }
            for a in &all {
                items.push((Some(a.id.clone()), with_count(&a.title(), unread_by.get(&a.id).copied().unwrap_or(0))));
            }
            let c2 = c.clone();
            let chips = chips(items, Some(selected.clone()), move |v| {
                c2.chosen.replace(v);
                show(&c2);
                refresh(&c2, false);
            });
            chips.set_margin_start(12);
            chips.set_margin_end(12);
            chips.set_margin_bottom(6);
            c.chips_holder.append(&chips);
        }
        clear(&c.problems_box);
        for (id, e) in c.problems.borrow().iter().filter(|(id, _)| ids.contains(id)) {
            let c2 = c.clone();
            c.problems_box.append(&problem_banner(&c.win, id, e, Rc::new(move || refresh(&c2, true))));
        }
        c.list.set_account_names(selected.is_none() && all.len() > 1);
        c.list.has_more.set(ids.iter().any(|id| c.has_more.borrow().get(id) != Some(&false)));
        c.list.set_headers(headers);
    }

    /// [force]: pulled down or retried. Otherwise inboxes refreshed a moment ago are left as they are.
    fn refresh(c: &Rc<Ctx>, force: bool) {
        if c.refreshing.get() {
            return;
        }
        let (_, _, ids) = selection(c.chosen.borrow().as_deref());
        c.refreshing.set(true);
        c.list.set_refreshing(true);
        let c2 = c.clone();
        rt::spawn_local(async move {
            let ids2 = ids.clone();
            let errors = rt::run(crate::actions::refresh_inboxes(ids2, force)).await;
            {
                let mut p = c2.problems.borrow_mut();
                p.retain(|id, _| !ids.contains(id) || errors.contains_key(id));
                for (id, e) in errors {
                    p.insert(id, e);
                }
            }
            c2.refreshing.set(false);
            c2.list.set_refreshing(false);
            show(&c2);
        });
    }

    fn load_more(c: &Rc<Ctx>) {
        let (_, _, ids) = selection(c.chosen.borrow().as_deref());
        let more: Vec<String> = ids.into_iter().filter(|id| c.has_more.borrow().get(id) != Some(&false)).collect();
        if more.is_empty() {
            return;
        }
        c.list.set_loading_more(true);
        let c2 = c.clone();
        rt::spawn_local(async move {
            for id in more {
                let id2 = id.clone();
                let r = rt::run(async move { crate::actions::load_more(&id2, INBOX).await }).await;
                c2.has_more.borrow_mut().insert(id, r.unwrap_or(false));
            }
            c2.list.set_loading_more(false);
            show(&c2);
        });
    }

    {
        let c = ctx.clone();
        list.on_refresh(move || refresh(&c, true));
        let c = ctx.clone();
        list.on_load_more(move || load_more(&c));
        let (ts, w, l, wr) = (title_stack.clone(), win.clone(), list.clone(), write.clone());
        list.on_selection(move |n| {
            wr.set_visible(n == 0);
            if let Some(old) = ts.child_by_name("sel") {
                ts.remove(&old);
            }
            if n > 0 {
                let l2 = l.clone();
                ts.add_named(&selection_title(n, move || l2.clear_selection()), Some("sel"));
                ts.set_visible_child_name("sel");
            } else {
                ts.set_visible_child_name("title");
            }
            let _ = &w;
        });
    }
    {
        let c = ctx.clone();
        mark_all.connect_clicked(move |_| {
            let (_, _, ids) = selection(c.chosen.borrow().as_deref());
            for id in &ids {
                for h in cache::messages(id, INBOX).iter().filter(|h| !h.seen) {
                    crate::bg::withdraw_message(h);
                }
            }
            let w = c.win.clone();
            rt::spawn_local(async move {
                for id in ids {
                    if let Err(e) = rt::run(async move { crate::actions::mark_all_read(&id, INBOX).await }).await {
                        w.toast(&e.message());
                    }
                }
            });
        });
    }
    // "All inboxes" in the Folders tab opens this view.
    {
        let c = ctx.clone();
        win.hooks().show_all_inboxes = Some(Rc::new(move || {
            c.chosen.replace(None);
            show(&c);
        }));
    }
    {
        let c = ctx.clone();
        let weak = Rc::downgrade(&list);
        crate::events::listen(move |e| {
            if weak.upgrade().is_none() {
                return false;
            }
            match e {
                Event::List { folder, .. } if folder == INBOX => show(&c),
                Event::Accounts | Event::Settings => show(&c),
                _ => {}
            }
            true
        });
    }
    show(&ctx);
    // Fresh from the servers every time the tab opens (the list on the phone shows meanwhile).
    let c = ctx.clone();
    glib::idle_add_local_once(move || refresh(&c, false));
    let c = ctx.clone();
    overlay.connect_map(move |_| refresh(&c, false));
    overlay.upcast()
}

/// One folder of one account (FolderScreen in InboxScreen.kt).
pub fn folder_page(win: &Window, account: &str, folder: &str) -> adw::NavigationPage {
    let info = cache::folders(account).into_iter().find(|f| f.full_name == folder);
    let title = info.as_ref().map(crate::ui::list::folder_name).unwrap_or_else(|| crate::mail::decode_mutf7(folder.rsplit('/').next().unwrap_or(folder)));
    let role = info.as_ref().map(|f| f.role).unwrap_or(FolderRole::Other);
    let h = adw::HeaderBar::new();
    let title_stack = gtk::Stack::new();
    title_stack.add_named(&adw::WindowTitle::new(&title, ""), Some("title"));
    h.set_title_widget(Some(&title_stack));
    let empty = adw::StatusPage::builder().icon_name("mailctrl-inbox-symbolic").title(t("Nothing in this folder")).build();
    let list = MessageList::new(win, ListConfig { account_names: false, show_recipients: role == FolderRole::Sent || role == FolderRole::Drafts, threaded: true, hide_snoozed: true }, None, &empty);
    let problem = vbox(0);
    let mark_all = gtk::Button::builder().icon_name("mailctrl-done-all-symbolic").tooltip_text(t("Mark all as read")).css_classes(["flat"]).build();
    h.pack_end(&mark_all);
    let empty_btn = gtk::Button::builder().icon_name("mailctrl-delete-sweep-symbolic").tooltip_text(t("Empty folder")).css_classes(["flat"]).visible(false).build();
    h.pack_end(&empty_btn);
    let (a, f) = (account.to_string(), folder.to_string());
    let refreshing = Rc::new(Cell::new(false));
    let show = {
        let (list, a, f, mark_all, empty_btn) = (list.clone(), a.clone(), f.clone(), mark_all.clone(), empty_btn.clone());
        Rc::new(move || {
            let hs = cache::messages(&a, &f);
            mark_all.set_visible(hs.iter().any(|h| !h.seen));
            empty_btn.set_visible((role == FolderRole::Trash || role == FolderRole::Junk) && !hs.is_empty());
            list.set_headers(hs);
        })
    };
    let refresh: Rc<dyn Fn(bool)> = {
        let (list, a, f, show, problem, w, refreshing) = (list.clone(), a.clone(), f.clone(), show.clone(), problem.clone(), win.clone(), refreshing.clone());
        Rc::new(move |force: bool| {
            if refreshing.get() || (!force && crate::actions::is_fresh(&a, &f)) {
                return;
            }
            refreshing.set(true);
            list.set_refreshing(true);
            let (list, a, f, show, problem, w, refreshing) = (list.clone(), a.clone(), f.clone(), show.clone(), problem.clone(), w.clone(), refreshing.clone());
            rt::spawn_local(async move {
                let (a2, f2) = (a.clone(), f.clone());
                let r = rt::run(async move { crate::actions::refresh(&a2, &f2).await }).await;
                refreshing.set(false);
                list.set_refreshing(false);
                clear(&problem);
                if let Err(e) = r {
                    let (a3, f3) = (a.clone(), f.clone());
                    let _ = (a3, f3);
                    problem.append(&problem_banner(&w, &a, &e, Rc::new(|| {})));
                } else {
                    list.has_more.set(true);
                }
                show();
            });
        })
    };
    {
        let r = refresh.clone();
        list.on_refresh(move || r(true));
        let (l, a, f, show) = (list.clone(), a.clone(), f.clone(), show.clone());
        list.on_load_more(move || {
            l.set_loading_more(true);
            let (l, a, f, show) = (l.clone(), a.clone(), f.clone(), show.clone());
            rt::spawn_local(async move {
                let r = rt::run(async move { crate::actions::load_more(&a, &f).await }).await;
                l.has_more.set(r.unwrap_or(false));
                l.set_loading_more(false);
                show();
            });
        });
        let (ts, l) = (title_stack.clone(), list.clone());
        list.on_selection(move |n| {
            if let Some(old) = ts.child_by_name("sel") {
                ts.remove(&old);
            }
            if n > 0 {
                let l2 = l.clone();
                ts.add_named(&selection_title(n, move || l2.clear_selection()), Some("sel"));
                ts.set_visible_child_name("sel");
            } else {
                ts.set_visible_child_name("title");
            }
        });
    }
    {
        let (w, a2, f2) = (win.clone(), a.clone(), f.clone());
        let (a, f) = (a2, f2);
        mark_all.connect_clicked(move |_| {
            let (w, a, f) = (w.clone(), a.clone(), f.clone());
            rt::spawn_local(async move {
                if let Err(e) = rt::run(async move { crate::actions::mark_all_read(&a, &f).await }).await {
                    w.toast(&e.message());
                }
            });
        });
        let (w, a, f, title) = (win.clone(), account.to_string(), folder.to_string(), title.clone());
        empty_btn.connect_clicked(move |_| {
            let (w2, a, f) = (w.clone(), a.clone(), f.clone());
            confirm(w.widget(), &crate::i18n::f("Empty {folder}?", &[("folder", &title)]), t("Everything in this folder is deleted from the server for good. This can't be undone."), t("Empty folder"), true, move || {
                let (w, a, f) = (w2.clone(), a.clone(), f.clone());
                rt::spawn_local(async move {
                    if let Err(e) = rt::run(async move { crate::actions::empty_folder(&a, &f).await }).await {
                        w.toast(&e.message());
                    }
                });
            });
        });
    }
    {
        let (show, a, f) = (show.clone(), a.clone(), f.clone());
        let weak = Rc::downgrade(&list);
        crate::events::listen(move |e| {
            if weak.upgrade().is_none() {
                return false;
            }
            if let Event::List { account, folder } = e {
                if *account == a && *folder == f {
                    show();
                }
            }
            true
        });
    }
    show();
    refresh(false);
    let col = vbox(0);
    col.append(&problem);
    col.append(&list.widget());
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&col));
    let write = write_button(win, Some(a.clone()));
    write.set_margin_bottom(24);
    overlay.add_overlay(&write);
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&h);
    tv.set_content(Some(&overlay));
    adw::NavigationPage::builder().title(&title).child(&tv).build()
}

/// A conversation: the message and the messages that belong with it (ConversationScreen.kt).
pub fn conversation_page(win: &Window, thread: Vec<MessageHeader>) -> adw::NavigationPage {
    let title = thread.iter().rev().find(|h| !h.subject.trim().is_empty()).map(|h| h.subject.clone()).unwrap_or_else(|| t("Conversation").into());
    let empty = adw::StatusPage::builder().icon_name("mailctrl-forum-symbolic").title(t("No messages of this conversation are left here")).build();
    let list = MessageList::new(win, ListConfig { account_names: false, show_recipients: false, threaded: false, hide_snoozed: true }, None, &empty);
    list.has_more.set(false);
    let keys: Vec<(String, String, u32)> = thread.iter().map(|h| (h.account_id.clone(), h.folder.clone(), h.uid)).collect();
    let show = {
        let (list, keys) = (list.clone(), keys.clone());
        Rc::new(move || {
            // As the list on the phone has them now (read, flagged, moved away).
            let hs: Vec<MessageHeader> = keys.iter().filter_map(|(a, f, u)| cache::header(a, f, *u)).collect();
            list.set_headers(hs);
        })
    };
    {
        let (show, weak) = (show.clone(), Rc::downgrade(&list));
        crate::events::listen(move |e| {
            if weak.upgrade().is_none() {
                return false;
            }
            if matches!(e, Event::List { .. }) {
                show();
            }
            true
        });
    }
    show();
    crate::ui::you::sub_page(&title, &list.widget())
}
