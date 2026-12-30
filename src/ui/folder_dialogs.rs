// SPDX-License-Identifier: GPL-3.0-only
//! Making, renaming and deleting folders (FolderDialogs.kt).

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::i18n::{f, plural, t};
use crate::mail::folder_rules::{self, Problem};
use crate::mail::{FolderInfo, MailError};
use crate::rt;
use crate::ui::widgets::{auto_respond, confirm, label, vbox};
use crate::ui::window::Window;

/// Asks a name for a folder; [there] are the names used in the same place already. A refusal by the server is said in a
/// toast.
fn ask_name(win: &Window, title: &str, ok: &str, note: Option<&str>, initial: &str, there: Vec<String>, on: impl Fn(String) + 'static) {
    let d = adw::AlertDialog::new(Some(title), None);
    let b = vbox(8);
    let g = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder().title(t("Name")).text(initial).activates_default(true).build();
    crate::ui::hint::fits(&name);
    g.add(&name);
    b.append(&g);
    let said = label("", &["error", "caption"]);
    said.set_visible(false);
    b.append(&said);
    if let Some(n) = note {
        b.append(&label(n, &["dim-label", "caption"]));
    }
    d.set_extra_child(Some(&b));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", ok)]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.set_response_enabled("ok", false);
    let (d2, was) = (glib::object::ObjectExt::downgrade(&d), initial.to_string());
    name.connect_changed(move |e| {
        let p = folder_rules::problem(&e.text(), &there);
        let why = match p {
            Some(Problem::Character) => t("A name can't have / \\ . % * or quotation marks in it"),
            Some(Problem::Standard) => t("That name is for a standard folder"),
            Some(Problem::Exists) => t("There is a folder with that name already"),
            Some(Problem::Empty) | None => "",
        };
        said.set_label(why);
        said.set_visible(!why.is_empty());
        if let Some(d) = d2.upgrade() {
            d.set_response_enabled("ok", p.is_none() && e.text().trim() != was);
        }
    });
    d.connect_response(Some("ok"), move |_, _| on(name.text().trim().to_string()));
    d.present(Some(win.widget()));
    auto_respond(&d);
}

fn run(win: &Window, work: impl Future<Output = Result<(), MailError>> + Send + 'static, done: impl Fn() + 'static) {
    let w = win.clone();
    rt::spawn_local(async move {
        match rt::run(work).await {
            Ok(()) => done(),
            Err(e) => w.toast(&e.message()),
        }
    });
}

/// A new folder in [parent] (None: at the top).
pub fn create(win: &Window, account: &str, parent: Option<&FolderInfo>) {
    let all = crate::data::cache::folders(account);
    let title = parent.map(|p| f("New folder in “{folder}”", &[("folder", &p.name)])).unwrap_or_else(|| t("New folder").into());
    let (w, a, p) = (win.clone(), account.to_string(), parent.map(|p| p.full_name.clone()));
    ask_name(win, &title, t("Create"), None, "", folder_rules::inside(parent, &all), move |name| {
        let (a, p, said) = (a.clone(), p.clone(), f("Folder “{folder}” is made", &[("folder", &name)]));
        let w2 = w.clone();
        run(&w, async move { crate::actions::create_folder(&a, p.as_deref(), &name).await }, move || w2.toast(&said));
    });
}

fn filters_note() -> &'static str {
    t("A filter that puts mail in this folder has to be changed by hand.")
}

pub fn rename(win: &Window, account: &str, fo: &FolderInfo, done: Rc<dyn Fn()>) {
    let all = crate::data::cache::folders(account);
    let (w, a, full) = (win.clone(), account.to_string(), fo.full_name.clone());
    ask_name(win, t("Rename folder"), t("Rename"), Some(filters_note()), &fo.name, folder_rules::beside(fo, &all), move |name| {
        let (a, full, done) = (a.clone(), full.clone(), done.clone());
        run(&w, async move { crate::actions::rename_folder(&a, &full, &name).await }, move || done());
    });
}

/// Asks the server what is in the folder, says it, and deletes the folder only after you agree.
pub fn delete(win: &Window, account: &str, fo: &FolderInfo, done: Rc<dyn Fn()>) {
    let (w, a, fo) = (win.clone(), account.to_string(), fo.clone());
    rt::spawn_local(async move {
        let (a2, full) = (a.clone(), fo.full_name.clone());
        let n = match rt::run(async move { crate::mail::client::count_in(&a2, &full).await }).await {
            Ok(n) => n,
            Err(e) => return w.toast(&e.message()),
        };
        if n > 0 {
            let a2 = a.clone();
            match rt::run(async move { crate::mail::client::special(&a2, |x| x.trash_folder).await }).await {
                Ok(Some(_)) => {}
                Ok(None) => return w.toast(t("This account has no Trash folder to put its messages in. Move or delete them first.")),
                Err(e) => return w.toast(&e.message()),
            }
        }
        let what = if n == 0 { t("The folder is empty.").to_string() } else { plural(n as i64, "The {n} message in it goes to Trash first.", "The {n} messages in it go to Trash first.", &[]) };
        let (w2, full) = (w.clone(), fo.full_name.clone());
        confirm(w.widget(), &f("Delete “{folder}”?", &[("folder", &fo.name)]), &format!("{what}\n\n{}", filters_note()), t("Delete folder"), true, move || {
            let (a, full, done) = (a.clone(), full.clone(), done.clone());
            run(&w2, async move { crate::actions::delete_folder(&a, &full, n).await }, move || done());
        });
    });
}
