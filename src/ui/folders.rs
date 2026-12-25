// SPDX-License-Identifier: GPL-3.0-only
//! The Folders tab (FoldersScreen.kt): All inboxes, the drafts on this phone, and every account's folders
//! with their unread counts.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::data::{accounts, cache, drafts, prefs};
use crate::events::Event;
use crate::i18n::{f, plural, t};
use crate::rt;
use crate::ui::list::{folder_icon, folder_name};
use crate::ui::widgets::*;
use crate::ui::window::Window;

pub fn tab(win: &Window, h: &crate::ui::home::TabHead) -> gtk::Widget {
    crate::ui::inbox::tab_title(h, t("Folders"));
    let col = column();
    let scroller = scrolled(&col);
    let problems: Rc<RefCell<HashMap<String, String>>> = Rc::new(RefCell::new(HashMap::new()));
    let refreshing = Rc::new(Cell::new(false));
    // Built while the tab is open; when something changes behind another tab, on the next visit.
    let stale = Rc::new(Cell::new(true));
    let now: Rc<dyn Fn()> = {
        let (w, col, problems, refreshing) = (win.clone(), col.clone(), problems.clone(), refreshing.clone());
        Rc::new(move || {
            clear(&col);
            let all = accounts::all();
            let top = group(None, None);
            if all.len() > 1 && prefs::load().unified_inbox {
                let unread: usize = all.iter().filter(|a| a.unified).map(|a| cache::unread_shown(&a.id, "INBOX")).sum();
                let sub = if unread > 0 { plural(unread as i64, "{n} unread", "{n} unread", &[]) } else { t("Every account's inbox together, newest first").to_string() };
                let w2 = w.clone();
                top.add(&nav_row(t("All inboxes"), Some(&sub), Some("mailctrl-all-inbox-symbolic"), move || {
                    let hooks = w2.hooks();
                    let sel = hooks.select_tab.clone();
                    let all = hooks.show_all_inboxes.clone();
                    drop(hooks);
                    if let Some(a) = all {
                        a();
                    }
                    if let Some(s) = sel {
                        s("inbox");
                    }
                }));
            }
            let n = drafts::count();
            let w2 = w.clone();
            top.add(&nav_row(t("Drafts on this phone"), Some(&crate::ui::you::some_unopened(f("{n} kept, encrypted on the phone", &[("n", &n)]), crate::data::unopened::Kind::Drafts)), Some("mailctrl-drafts-symbolic"), move || w2.push(&crate::ui::later::drafts_page(&w2))));
            col.append(&top);
            for a in &all {
                let folders = cache::folders(&a.id);
                let g = adw::PreferencesGroup::new();
                let head = hbox(10);
                let idx = accounts::color_index(a);
                head.append(&gtk::Box::builder().css_classes(["tag-dot", &format!("av{idx}")]).valign(gtk::Align::Center).build());
                head.append(&gtk::Label::builder().label(a.title().to_uppercase()).css_classes(["section-label"]).ellipsize(gtk::pango::EllipsizeMode::End).hexpand(true).xalign(0.0).build());
                head.set_margin_start(6);
                head.set_margin_bottom(6);
                g.set_header_suffix(None::<&gtk::Widget>);
                let wrap = vbox(0);
                wrap.append(&head);
                if folders.is_empty() {
                    let l = if refreshing.get() { t("Loading folders…") } else { t("No folders yet. Pull down to refresh.") };
                    g.add(&row(l, None, Some("view-refresh-symbolic")));
                }
                for fo in folders.iter() {
                    let name = folder_name(fo);
                    let r = adw::ActionRow::builder().title(glib::markup_escape_text(&name)).build();
                    r.add_prefix(&gtk::Image::from_icon_name(folder_icon(fo.role)));
                    if fo.depth > 0 {
                        r.set_margin_start((fo.depth.min(4) * 16) as i32);
                    }
                    if fo.unread > 0 {
                        r.add_suffix(&gtk::Label::builder().label(fo.unread.to_string()).css_classes(["accent-text", "heading"]).build());
                    }
                    if fo.selectable {
                        r.set_activatable(true);
                        let (w3, id, full) = (w.clone(), a.id.clone(), fo.full_name.clone());
                        r.connect_activated(move |_| w3.push(&crate::ui::inbox::folder_page(&w3, &id, &full)));
                    } else {
                        r.add_css_class("dim-label");
                    }
                    g.add(&r);
                }
                if !folders.is_empty() {
                    let (w3, id) = (w.clone(), a.id.clone());
                    g.add(&action_row(t("New folder"), None, Some("list-add-symbolic"), move || crate::ui::folder_dialogs::create(&w3, &id, None)));
                }
                if let Some(p) = problems.borrow().get(&a.id) {
                    g.add(&row_tinted(p, None, "dialog-warning-symbolic", "error"));
                }
                wrap.append(&g);
                col.append(&wrap);
            }
            let w2 = w.clone();
            let add = button(t("Add account"), Some("list-add-symbolic"), move |_| w2.push(&crate::ui::setup::page(&w2, None, false)));
            add.set_halign(gtk::Align::Center);
            col.append(&add);
            let pad = gtk::Box::new(gtk::Orientation::Vertical, 0);
            pad.set_size_request(-1, 72);
            col.append(&pad);
        })
    };
    let build: Rc<dyn Fn()> = {
        let (now, stale, sc) = (now.clone(), stale.clone(), glib::object::ObjectExt::downgrade(&scroller));
        Rc::new(move || {
            let open = sc.upgrade().is_some_and(|s| s.is_mapped());
            stale.set(!open);
            if open {
                now();
            }
        })
    };
    let refresh: Rc<dyn Fn(bool)> = {
        let (build, problems, refreshing) = (build.clone(), problems.clone(), refreshing.clone());
        Rc::new(move |force: bool| {
            if refreshing.get() {
                return;
            }
            let ids: Vec<String> = accounts::all().into_iter().map(|a| a.id).filter(|id| force || !crate::actions::folders_fresh(id)).collect();
            if ids.is_empty() {
                return;
            }
            refreshing.set(true);
            build();
            let (build, problems, refreshing) = (build.clone(), problems.clone(), refreshing.clone());
            rt::spawn_local(async move {
                for id in ids {
                    let id2 = id.clone();
                    match rt::run(async move { crate::actions::refresh_folders(&id2).await }).await {
                        Ok(_) => {
                            problems.borrow_mut().remove(&id);
                        }
                        Err(e) => {
                            problems.borrow_mut().insert(id, e.message());
                        }
                    }
                }
                refreshing.set(false);
                build();
            });
        })
    };
    {
        let r = refresh.clone();
        crate::ui::pull::on_pull(&scroller, move || r(true));
        let r = refresh.clone();
        crate::ui::widgets::on_keys(&scroller, "F5|<Control>r", move || r(true));
        let r = refresh.clone();
        scroller.connect_map(move |_| {
            if stale.replace(false) {
                now();
            }
            r(false)
        });
    }
    {
        let b = build.clone();
        crate::events::listen_tied(&scroller, move |e| {
            if matches!(e, Event::Folders { .. } | Event::Accounts | Event::Later | Event::Settings) || matches!(e, Event::List { folder, .. } if folder == "INBOX") {
                b();
            }
        });
    }
    scroller.upcast()
}
