// SPDX-License-Identifier: GPL-3.0-only
//! The Search tab (SearchScreen.kt): in the inbox, Sent, Archive or every folder. What's on the phone
//! shows at once (find.rs), then your mail server is asked, so it finds all your mail.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;

use crate::data::{accounts, cache};
use crate::i18n::{f, t};
use crate::mail::{FolderRole, find};
use crate::rt;
use crate::ui::list::{ListConfig, MessageList};
use crate::ui::widgets::*;
use crate::ui::window::Window;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Inbox,
    Sent,
    Archive,
    Everywhere,
}

pub fn tab(win: &Window, h: &crate::ui::home::TabHead) -> gtk::Widget {
    crate::ui::inbox::tab_title(h, t("Search"));
    let col = vbox(8);
    let entry = gtk::SearchEntry::builder().placeholder_text(t("Subject, person or text")).margin_start(20).margin_end(20).margin_top(4).build();
    crate::ui::hint::fits(&entry);
    entry.update_property(&[gtk::accessible::Property::Label(t("Subject, sender, recipient or text"))]);
    col.append(&entry);
    // (In the list, so that they scroll with it: on its side in large text they left no room for what was found.)
    let head = vbox(8);
    let chips_box = vbox(6);
    chips_box.set_margin_start(20);
    chips_box.set_margin_end(20);
    head.append(&chips_box);
    // Why the list holds only what's on the phone.
    let note = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).margin_start(22).margin_end(22).visible(false).css_classes(["dim-label", "caption"]).build();
    head.append(&note);
    let empty = adw::StatusPage::builder().icon_name("mailctrl-search-symbolic").title(t("Search your mail")).description(t("What's on this phone shows at once, without a connection too. Then your mail server looks through everything.")).build();
    let list = MessageList::new(win, ListConfig { account_names: false, show_recipients: false, threaded: false, hide_snoozed: false }, Some(head.upcast_ref()), &empty);
    list.has_more.set(false);
    {
        let w = win.clone();
        list.on_selection(move |n| {
            let bar = w.hooks().selecting.clone();
            if let Some(f) = bar {
                f(n > 0);
            }
        });
    }
    col.append(&list.widget());
    let account: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(accounts::all().first().map(|a| a.id.clone())));
    let scope = Rc::new(Cell::new(Scope::Inbox));
    let generation = Rc::new(Cell::new(0u64));
    let run: Rc<dyn Fn()> = {
        let (entry, list, account, scope, generation, empty) = (entry.clone(), list.clone(), account.clone(), scope.clone(), generation.clone(), empty.clone());
        let note = note.clone();
        Rc::new(move || {
            let q = entry.text().trim().to_string();
            let Some(a) = account.borrow().clone().and_then(|id| accounts::get(&id)).or_else(|| accounts::all().into_iter().next()) else { return };
            if q.is_empty() {
                return;
            }
            let generation_id = generation.get() + 1;
            generation.set(generation_id);
            note.set_visible(false);
            list.set_headers(vec![]);
            list.set_refreshing(true);
            empty.set_title(t("Search your mail"));
            let where_ = scope.get();
            let (list, generation, empty, note) = (list.clone(), generation.clone(), empty.clone(), note.clone());
            rt::spawn_local(async move {
                let id = a.id.clone();
                let folders: Vec<String> = match where_ {
                    Scope::Inbox => vec!["INBOX".into()],
                    Scope::Sent => a.sent_folder.clone().into_iter().collect(),
                    Scope::Archive => a.archive_folder.clone().into_iter().collect(),
                    Scope::Everywhere => {
                        let mut f = cache::folders(&id);
                        if f.is_empty() {
                            let id2 = id.clone();
                            f = rt::run(async move { crate::actions::refresh_folders(&id2).await }).await.unwrap_or_default();
                        }
                        f.into_iter().filter(|x| x.selectable && !matches!(x.role, FolderRole::Trash | FolderRole::Junk | FolderRole::All)).map(|x| x.full_name).collect()
                    }
                };
                let limit = if where_ == Scope::Everywhere { 50 } else { 150 };
                let ws = find::words(&q);
                let found = Rc::new(RefCell::new(find::in_lists(&id, &folders, &ws)));
                list.set_headers(found.borrow().clone());
                // Their texts, next to what the server is asked below; a newer search stops it.
                let stop = Arc::new(AtomicBool::new(false));
                let texts = {
                    let (id, folders, stop) = (id.clone(), folders.clone(), stop.clone());
                    let task = rt::rt().spawn_blocking(move || find::in_texts(&id, &folders, &ws, || !stop.load(Ordering::Relaxed)));
                    let (found, list, generation) = (found.clone(), list.clone(), generation.clone());
                    gtk::glib::spawn_future_local(async move {
                        let more = task.await.unwrap_or_default();
                        if generation.get() == generation_id && !more.is_empty() {
                            let old = found.take();
                            found.replace(find::merge(more, old));
                            list.set_headers(found.borrow().clone());
                        }
                    })
                };
                let mut problem = None;
                for folder in folders {
                    if generation.get() != generation_id {
                        stop.store(true, Ordering::Relaxed);
                        return;
                    }
                    let (id2, q2) = (id.clone(), q.clone());
                    match rt::run(async move { crate::mail::client::search(&id2, &folder, &q2, limit).await }).await {
                        Ok(v) => {
                            let old = found.take();
                            found.replace(find::merge(old, v));
                            if generation.get() == generation_id {
                                list.set_headers(found.borrow().clone());
                            }
                        }
                        Err(e) => problem = Some(e.message()),
                    }
                }
                let _ = texts.await;
                if generation.get() != generation_id {
                    return;
                }
                list.set_refreshing(false);
                if let Some(p) = problem.as_ref().filter(|_| !found.borrow().is_empty()) {
                    note.set_label(&f("Your mail server wasn't searched, so there may be more: {reason}", &[("reason", p)]));
                    note.set_visible(true);
                }
                empty.set_title(t("Nothing found"));
                empty.set_description(Some(&gtk::glib::markup_escape_text(&problem.unwrap_or_else(|| t("Try other words, or search another folder.").into()))));
                list.set_headers(found.take());
            });
        })
    };
    let build_chips: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let bc: Rc<dyn Fn()> = {
        let (chips_box, account, scope, run, build_chips, entry) = (chips_box.clone(), account.clone(), scope.clone(), run.clone(), build_chips.clone(), entry.clone());
        Rc::new(move || {
            clear(&chips_box);
            let all = accounts::all();
            let cur = account.borrow().clone().and_then(|id| accounts::get(&id)).or_else(|| all.first().cloned());
            if all.len() > 1 {
                let (account, run, bc, entry) = (account.clone(), run.clone(), build_chips.clone(), entry.clone());
                chips_box.append(&chips(all.iter().map(|a| (a.id.clone(), a.title())).collect(), cur.as_ref().map(|a| a.id.clone()), move |id| {
                    account.replace(Some(id));
                    let f_now = bc.borrow().clone();
                    if let Some(f) = f_now {
                        gtk::glib::idle_add_local_once(move || f());
                    }
                    if !entry.text().trim().is_empty() {
                        run();
                    }
                }));
            }
            let mut items = vec![(Scope::Inbox, t("Inbox").to_string())];
            if cur.as_ref().is_some_and(|a| a.sent_folder.is_some()) {
                items.push((Scope::Sent, t("Sent").into()));
            }
            if cur.as_ref().is_some_and(|a| a.archive_folder.is_some()) {
                items.push((Scope::Archive, t("Archive folder").into()));
            }
            items.push((Scope::Everywhere, t("All folders").into()));
            if !items.iter().any(|(s, _)| *s == scope.get()) {
                scope.set(Scope::Inbox);
            }
            let (scope2, run, entry) = (scope.clone(), run.clone(), entry.clone());
            chips_box.append(&chips(items, Some(scope.get()), move |s| {
                scope2.set(s);
                if !entry.text().trim().is_empty() {
                    run();
                }
            }));
        })
    };
    build_chips.replace(Some(bc.clone()));
    bc();
    {
        let r = run.clone();
        entry.connect_activate(move |_| r());
        let (list, empty, note) = (list.clone(), empty.clone(), note.clone());
        entry.connect_search_changed(move |e| {
            if e.text().is_empty() {
                note.set_visible(false);
                list.set_headers(vec![]);
                empty.set_title(t("Search your mail"));
                empty.set_description(Some(t("What's on this phone shows at once, without a connection too. Then your mail server looks through everything.")));
            }
        });
    }
    {
        let bc = bc.clone();
        crate::events::listen_tied(&col, move |e| {
            if matches!(e, crate::events::Event::Accounts) {
                bc();
            }
        });
    }
    // For checking on a device: MAILCTRL_SEARCH=<words> searches for them.
    if let Ok(q) = crate::hook!("MAILCTRL_SEARCH") {
        crate::unhook!("MAILCTRL_SEARCH");
        entry.set_text(&q);
        let r = run.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || r());
    }
    col.upcast()
}
