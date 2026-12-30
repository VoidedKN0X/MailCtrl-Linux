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

/// The tab's big title under the top bar (TabTitle: headlineSmall, semibold).
pub fn tab_title(h: &crate::ui::home::TabHead, title: &str) -> gtk::Stack {
    let st = gtk::Stack::builder().hhomogeneous(false).hexpand(true).build();
    st.add_named(&gtk::Label::builder().label(title).css_classes(["tab-title"]).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build(), Some("title"));
    h.title_row.append(&st);
    st
}

/// The Pulse hero (PulseRingHero): the unread count in one glowing ring, lit for its share of the messages
/// shown, with "Unread" under the number and the inbox's name under the ring. 236 by 236 with an 18 wide
/// stroke, a sweep from the accent to a lighter tint and back over a soft glow; it fills up over 0.9 s.
#[derive(Clone)]
struct Hero {
    root: gtk::Box,
    area: gtk::DrawingArea,
    number: gtk::Label,
    line: gtk::Label,
    shown: Rc<Cell<f64>>,
    target: Rc<Cell<f64>>,
    anim: Rc<Cell<Option<(std::time::Instant, f64)>>>,
}

fn hero() -> Hero {
    const SIZE: i32 = 236;
    const STROKE: f64 = 18.0;
    let root = vbox(14);
    root.add_css_class("hero");
    let area = gtk::DrawingArea::builder().content_width(SIZE).content_height(SIZE).halign(gtk::Align::Center).build();
    let shown = Rc::new(Cell::new(0.0f64));
    let sh = shown.clone();
    area.set_draw_func(move |_, cr, w, h| {
        let pal = crate::theme::palette();
        let size = w.min(h) as f64;
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let r = size / 2.0 - (STROKE / 2.0 + 8.0);
        let set = |c: crate::theme::Rgb, a: f64| cr.set_source_rgba(c.0 as f64, c.1 as f64, c.2 as f64, a);
        set(pal.ring_track, 1.0);
        cr.set_line_width(STROKE);
        cr.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
        let sweep = sh.get() * std::f64::consts::TAU;
        if sweep <= 0.0 {
            return;
        }
        let start = -std::f64::consts::FRAC_PI_2;
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        // Drawn in short pieces so the colour runs along the ring: accent, lighter halfway round, accent.
        let light = pal.accent.lerp(crate::theme::Rgb(1.0, 1.0, 1.0), 0.45);
        cr.set_line_width(STROKE);
        let n = ((sweep / std::f64::consts::TAU) * 120.0).ceil().max(1.0) as usize;
        for i in 0..n {
            let a0 = start + sweep * i as f64 / n as f64;
            let a1 = start + sweep * (i + 1) as f64 / n as f64;
            let pos = ((a0 + a1) / 2.0 - start) / std::f64::consts::TAU;
            let f = 1.0 - (pos * 2.0 - 1.0).abs();
            set(pal.accent.lerp(light, f as f32), 1.0);
            cr.set_line_cap(if i > 0 && i + 1 < n { gtk::cairo::LineCap::Butt } else { gtk::cairo::LineCap::Round });
            cr.arc(cx, cy, r, a0, a1 + 0.002);
            let _ = cr.stroke();
        }
    });
    // The glow: a copy of the lit part at 55% (35% in light) under the ring, blurred like Compose's
    // Modifier.blur(14.dp) (glow.rs).
    let sg = shown.clone();
    let glow = crate::ui::glow::Glow::new(&area, 14.0, move |cr, w, h| {
        let sweep = sg.get() * std::f64::consts::TAU;
        if sweep <= 0.0 {
            return;
        }
        let pal = crate::theme::palette();
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let r = w.min(h) as f64 / 2.0 - (STROKE / 2.0 + 8.0);
        let start = -std::f64::consts::FRAC_PI_2;
        let light = pal.accent.lerp(crate::theme::Rgb(1.0, 1.0, 1.0), 0.45);
        let alpha = if pal.dark { 0.55 } else { 0.35 };
        cr.set_line_width(STROKE);
        let n = ((sweep / std::f64::consts::TAU) * 120.0).ceil().max(1.0) as usize;
        for i in 0..n {
            let a0 = start + sweep * i as f64 / n as f64;
            let a1 = start + sweep * (i + 1) as f64 / n as f64;
            let f = 1.0 - (((a0 + a1) / 2.0 - start) / std::f64::consts::TAU * 2.0 - 1.0).abs();
            let c = pal.accent.lerp(light, f as f32);
            cr.set_source_rgba(c.0 as f64, c.1 as f64, c.2 as f64, alpha);
            cr.set_line_cap(if i > 0 && i + 1 < n { gtk::cairo::LineCap::Butt } else { gtk::cairo::LineCap::Round });
            cr.arc(cx, cy, r, a0, a1 + 0.002);
            let _ = cr.stroke();
        }
    });
    // Redrawn in the new colours when the theme or the phone's accent changes.
    let weak = area.downgrade();
    crate::theme::on_change(move || {
        if let Some(a) = weak.upgrade() {
            a.queue_draw();
        }
    });
    let ov = gtk::Overlay::new();
    ov.set_halign(gtk::Align::Center);
    ov.set_child(Some(&glow));
    let inside = vbox(0);
    inside.set_halign(gtk::Align::Center);
    inside.set_valign(gtk::Align::Center);
    let number = gtk::Label::builder().label("0").css_classes(["hero-number"]).build();
    inside.append(&number);
    let unread = gtk::Label::builder().label(t("Unread")).css_classes(["hero-label"]).build();
    // (Large text: beside the ring, not over it.)
    crate::ui::fit::number(&unread, 285);
    inside.append(&unread);
    ov.add_overlay(&inside);
    root.append(&ov);
    let line = gtk::Label::builder().css_classes(["hero-line"]).justify(gtk::Justification::Center).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build();
    root.append(&line);
    Hero { root, area, number, line, shown, target: Rc::new(Cell::new(0.0)), anim: Rc::new(Cell::new(None)) }
}

fn set_hero(hero: &Hero, unread: i64, shown: usize, title: &str) {
    let frac = if shown > 0 { (unread as f64 / shown as f64).min(1.0) } else { 0.0 };
    hero.line.set_label(title);
    hero.number.set_label(&unread.to_string());
    // Shrinks to fit inside the ring when the number is long (autoSize 56 down to 26).
    let digits = unread.to_string().len();
    hero.number.remove_css_class("long");
    hero.number.remove_css_class("longer");
    if digits >= 5 {
        hero.number.add_css_class("longer");
    } else if digits == 4 {
        hero.number.add_css_class("long");
    }
    if (hero.target.get() - frac).abs() < f64::EPSILON && hero.anim.get().is_none() && hero.shown.get() == frac {
        return;
    }
    hero.target.set(frac);
    // Animates from where the ring is now (tween 900 ms).
    let running = hero.anim.get().is_some();
    hero.anim.set(Some((std::time::Instant::now(), hero.shown.get())));
    if running {
        return;
    }
    let h = hero.clone();
    hero.area.add_tick_callback(move |a, _| {
        let Some((begin, from)) = h.anim.get() else { return glib::ControlFlow::Break };
        let p = (begin.elapsed().as_secs_f64() / 0.9).min(1.0);
        let eased = 1.0 - (1.0 - p).powi(3);
        h.shown.set(from + (h.target.get() - from) * eased);
        a.queue_draw();
        if p >= 1.0 {
            h.anim.set(None);
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// Easter egg: an empty inbox is inbox zero, with a small island bobbing and rocking (1.8 s each way).
fn inbox_zero() -> gtk::Box {
    let b = vbox(10);
    b.set_valign(gtk::Align::Center);
    b.set_margin_top(48);
    b.set_margin_start(32);
    b.set_margin_end(32);
    let island = gtk::Label::builder().label("🏝️").css_classes(["island"]).build();
    b.append(&island);
    let title = gtk::Label::builder().label(t("Inbox zero 🎉")).css_classes(["egg-title"]).justify(gtk::Justification::Center).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build();
    b.append(&title);
    let body = gtk::Label::builder().label(t("Nothing left to read. Go outside, the sun misses you.")).css_classes(["dim-label"]).justify(gtk::Justification::Center).wrap(true).build();
    b.append(&body);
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
            crate::data::secret::ask_again();
            accounts::ask_again(&id);
            retry();
        }
    });
    let l = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).margin_start(20).margin_end(20).margin_top(6).margin_bottom(6).build();
    l.append(&r);
    l.upcast()
}

/// The floating "Write" button.
fn write_button(win: &Window, account: Option<String>) -> gtk::Button {
    let c = adw::ButtonContent::builder().can_shrink(true).label(t("Write")).icon_name("mailctrl-write-symbolic").build();
    let b = gtk::Button::builder().child(&c).css_classes(["suggested-action", "pill", "write-fab"]).halign(gtk::Align::End).valign(gtk::Align::End).margin_end(20).margin_bottom(88).build();
    b.connect_map(|_| crate::ui::window::fab_shown(true));
    b.connect_unmap(|_| crate::ui::window::fab_shown(false));
    let w = win.clone();
    b.connect_clicked(move |_| crate::ui::compose::open(&w, crate::ui::compose::Mode::New { account: account.clone(), to: None }));
    b
}

pub fn tab(win: &Window, h: &crate::ui::home::TabHead) -> gtk::Widget {
    let title_stack = tab_title(h, t("Inbox"));
    let mark_all = square_button("mailctrl-done-all-symbolic", t("Mark all as read"));
    mark_all.set_visible(false);
    h.hb.pack_end(&mark_all);
    let chosen: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let col = vbox(0);
    let chips_holder = vbox(0);
    let problems_box = vbox(0);
    col.append(&chips_holder);
    col.append(&problems_box);
    let hero = hero();
    let list = MessageList::new(win, ListConfig { account_names: true, show_recipients: false, threaded: true, hide_snoozed: true }, Some(hero.root.upcast_ref()), &inbox_zero());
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
        hero: Hero,
        mark_all: gtk::Button,
    }
    let ctx = Rc::new(Ctx { win: win.clone(), list: list.clone(), chosen, chips_holder, problems_box, problems, refreshing, has_more, hero, mark_all: mark_all.clone() });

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
        set_hero(&c.hero, unread, headers.len(), &title);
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
            chips.set_margin_start(20);
            chips.set_margin_end(20);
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
        let closed = ids.iter().any(|id| cache::is_closed(id, INBOX));
        // "0 unread" wouldn't be true.
        c.hero.root.set_visible(!(closed && headers.is_empty()));
        c.list.set_closed(closed);
        c.list.set_known(c.problems_box.first_child().is_none());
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
            if force {
                ids2.iter().for_each(|id| accounts::ask_again(id));
            }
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
            let bar = w.hooks().selecting.clone();
            if let Some(f) = bar {
                f(n > 0);
            }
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
        crate::events::listen_tied(&list.widget(), move |e| match e {
            Event::List { folder, .. } if folder == INBOX => show(&c),
            Event::Accounts | Event::Settings => show(&c),
            _ => {}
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
    // CtrlSubTopBar; a selection swaps the back button and title for the selection's own.
    let h = BackBar::new(&title, None);
    let title_stack = gtk::Stack::new();
    let head = hbox(14);
    h.hb.remove(&h.back);
    h.hb.remove(h.title_label());
    head.append(&h.back);
    head.append(h.title_label());
    title_stack.add_named(&head, Some("title"));
    title_stack.set_hhomogeneous(false);
    h.pack_start(&title_stack);
    let empty = adw::StatusPage::builder().icon_name("mailctrl-inbox-symbolic").title(t("Nothing in this folder")).build();
    let list = MessageList::new(win, ListConfig { account_names: false, show_recipients: role == FolderRole::Sent || role == FolderRole::Drafts, threaded: true, hide_snoozed: true }, None, &empty);
    let problem = vbox(0);
    let mark_all = gtk::Button::builder().icon_name("mailctrl-done-all-symbolic").tooltip_text(t("Mark all as read")).css_classes(["flat"]).valign(gtk::Align::Center).build();
    h.pack_end(&mark_all);
    // A folder of your own: a folder in it, another name, or away with it.
    if let Some(fo) = info.filter(|x| x.role == FolderRole::Other) {
        let more = gtk::Button::builder().icon_name("view-more-symbolic").tooltip_text(t("More")).css_classes(["flat"]).valign(gtk::Align::Center).build();
        let (w, a) = (win.clone(), account.to_string());
        more.connect_clicked(move |_| {
            use crate::mail::folder_rules::{may_delete, may_rename};
            use crate::ui::folder_dialogs as dialogs;
            let all = cache::folders(&a);
            // The page is about the old name, or about nothing.
            let back: Rc<dyn Fn()> = {
                let w = w.clone();
                Rc::new(move || w.pop())
            };
            let mut acts: Vec<(&str, &str, Rc<dyn Fn()>)> = vec![];
            let (w2, a2, f2) = (w.clone(), a.clone(), fo.clone());
            acts.push(("list-add-symbolic", t("New folder in this one"), Rc::new(move || dialogs::create(&w2, &a2, Some(&f2)))));
            if may_rename(&fo, &all) {
                let (w2, a2, f2, b) = (w.clone(), a.clone(), fo.clone(), back.clone());
                acts.push(("document-edit-symbolic", t("Rename folder"), Rc::new(move || dialogs::rename(&w2, &a2, &f2, b.clone()))));
            }
            if may_delete(&fo, &all) {
                let (w2, a2, f2, b) = (w.clone(), a.clone(), fo.clone(), back.clone());
                acts.push(("user-trash-symbolic", t("Delete folder"), Rc::new(move || dialogs::delete(&w2, &a2, &f2, b.clone()))));
            }
            crate::ui::list::action_sheet(&w, &fo.name, None, acts);
        });
        h.pack_end(&more);
    }
    let empty_btn = gtk::Button::builder().icon_name("mailctrl-delete-sweep-symbolic").tooltip_text(t("Empty folder")).css_classes(["flat"]).valign(gtk::Align::Center).visible(false).build();
    h.pack_end(&empty_btn);
    let (a, f) = (account.to_string(), folder.to_string());
    let refreshing = Rc::new(Cell::new(false));
    let show = {
        let (list, a, f, mark_all, empty_btn) = (list.clone(), a.clone(), f.clone(), mark_all.clone(), empty_btn.clone());
        Rc::new(move || {
            let hs = cache::messages(&a, &f);
            mark_all.set_visible(hs.iter().any(|h| !h.seen));
            empty_btn.set_visible((role == FolderRole::Trash || role == FolderRole::Junk) && !hs.is_empty());
            list.set_closed(cache::is_closed(&a, &f));
            list.set_headers(hs);
        })
    };
    let refresh: Rc<dyn Fn(bool)> = {
        let (list, a, f, show, problem, w, refreshing) = (list.clone(), a.clone(), f.clone(), show.clone(), problem.clone(), win.clone(), refreshing.clone());
        Rc::new(move |force: bool| {
            if refreshing.get() || (!force && crate::actions::is_fresh(&a, &f)) {
                return;
            }
            if force {
                accounts::ask_again(&a);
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
                list.set_known(r.is_ok());
                if let Err(e) = r {
                    let again = Rc::downgrade(&list);
                    problem.append(&problem_banner(&w, &a, &e, Rc::new(move || {
                        if let Some(l) = again.upgrade() {
                            l.refresh();
                        }
                    })));
                } else {
                    list.has_more.set(true);
                }
                show();
            });
        })
    };
    let write = write_button(win, Some(a.clone()));
    write.set_margin_bottom(24);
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
        let (ts, l, wr) = (title_stack.clone(), list.clone(), write.clone());
        list.on_selection(move |n| {
            // The actions for what is selected are in the same place.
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
        crate::events::listen_tied(&list.widget(), move |e| {
            if let Event::List { account, folder } = e {
                if *account == a && *folder == f {
                    show();
                }
            }
        });
    }
    show();
    refresh(false);
    let col = vbox(0);
    col.append(&problem);
    col.append(&list.widget());
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&col));
    overlay.add_overlay(&write);
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&h.hb);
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
            list.set_closed(keys.iter().any(|(a, f, _)| cache::is_closed(a, f)));
            list.set_headers(hs);
        })
    };
    {
        let show = show.clone();
        crate::events::listen_tied(&list.widget(), move |e| {
            if matches!(e, Event::List { .. }) {
                show();
            }
        });
    }
    show();
    crate::ui::you::sub_page(&title, &list.widget())
}
