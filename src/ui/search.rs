// SPDX-License-Identifier: GPL-3.0-only
//! The Search tab (SearchScreen.kt): searches on your mail server, in the inbox, Sent, Archive or every
//! folder, so it finds all your mail, not just what's on the phone.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;

use crate::data::{accounts, cache};
use crate::i18n::t;
use crate::mail::{FolderRole, MessageHeader};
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
    let entry = gtk::SearchEntry::builder().placeholder_text(t("Subject, sender, recipient or text")).margin_start(20).margin_end(20).margin_top(4).build();
    col.append(&entry);
    let chips_box = vbox(6);
    chips_box.set_margin_start(20);
    chips_box.set_margin_end(20);
    col.append(&chips_box);
    let empty = adw::StatusPage::builder().icon_name("mailctrl-search-symbolic").title(t("Search your mail")).description(t("Searches on your mail server, so it finds everything, not just what's on the phone.")).build();
    let list = MessageList::new(win, ListConfig { account_names: false, show_recipients: false, threaded: false, hide_snoozed: false }, None, &empty);
    list.has_more.set(false);
    col.append(&list.widget());
    let account: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(accounts::all().first().map(|a| a.id.clone())));
    let scope = Rc::new(Cell::new(Scope::Inbox));
    let generation = Rc::new(Cell::new(0u64));
    let run: Rc<dyn Fn()> = {
        let (entry, list, account, scope, generation, empty) = (entry.clone(), list.clone(), account.clone(), scope.clone(), generation.clone(), empty.clone());
        Rc::new(move || {
            let q = entry.text().trim().to_string();
            let Some(a) = account.borrow().clone().and_then(|id| accounts::get(&id)).or_else(|| accounts::all().into_iter().next()) else { return };
            if q.is_empty() {
                return;
            }
            let generation_id = generation.get() + 1;
            generation.set(generation_id);
            list.set_headers(vec![]);
            list.set_refreshing(true);
            empty.set_title(t("Search your mail"));
            let where_ = scope.get();
            let (list, generation, empty) = (list.clone(), generation.clone(), empty.clone());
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
                let mut found: Vec<MessageHeader> = vec![];
                let mut problem = None;
                for f in folders {
                    if generation.get() != generation_id {
                        return;
                    }
                    let (id2, q2) = (id.clone(), q.clone());
                    match rt::run(async move { crate::mail::client::search(&id2, &f, &q2, limit).await }).await {
                        Ok(v) => {
                            found.extend(v);
                            found.sort_by(|a, b| b.date.cmp(&a.date));
                            if generation.get() == generation_id {
                                list.set_headers(found.clone());
                            }
                        }
                        Err(e) => problem = Some(e.message()),
                    }
                }
                if generation.get() != generation_id {
                    return;
                }
                list.set_refreshing(false);
                empty.set_title(t("Nothing found"));
                empty.set_description(Some(&gtk::glib::markup_escape_text(&problem.unwrap_or_else(|| t("Try other words, or search another folder.").into()))));
                list.set_headers(found);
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
                items.push((Scope::Archive, t("Archive").into()));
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
        let (list, empty) = (list.clone(), empty.clone());
        entry.connect_search_changed(move |e| {
            if e.text().is_empty() {
                list.set_headers(vec![]);
                empty.set_title(t("Search your mail"));
                empty.set_description(Some(t("Searches on your mail server, so it finds everything, not just what's on the phone.")));
            }
        });
    }
    {
        let (bc, weak) = (bc.clone(), col.downgrade());
        crate::events::listen(move |e| {
            if weak.upgrade().is_none() {
                return false;
            }
            if matches!(e, crate::events::Event::Accounts) {
                bc();
            }
            true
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
