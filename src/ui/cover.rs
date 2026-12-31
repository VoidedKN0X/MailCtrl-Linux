// SPDX-License-Identifier: GPL-3.0-only
//! The cover over a locked app. Shared by the Ctrl apps (~/ctrl-tools/linux-shared/cover.rs).
//!
//! The window holds two things side by side: everything of the app, and the lock. While locked, the
//! app's side is hidden and switched off as a whole. So nothing of it can be seen, tapped, reached with
//! the keyboard or read by a screen reader, and whatever still finishes behind the lock (a save that
//! goes back a page, a message that opens) changes the app's side only. The lock is no page among the
//! app's pages: nothing the app does with those can take it away.
//!
//! Dialogs and sheets lie in a layer of libadwaita's own, above both. They are hidden too, not closed:
//! what was typed stays, no answer is given for you, and they are back after unlocking. One that opens
//! while locked is hidden before it's drawn. Only the lock's own questions show ([own]). The same goes for
//! the app's other windows; one that must show over a lock (a ringing alarm) is opened within [own].
//!
//! Use: `install(&win, &content)` instead of the window's `content`, `show(&win, &lock)` to lock,
//! `hide(&win)` after unlocking, `shown(&win)` to ask.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

struct Cover {
    win: glib::WeakRef<adw::ApplicationWindow>,
    outer: gtk::Box,
    /// The app: its pages, tabs and messages.
    app: gtk::Box,
    /// The lock, while there is one.
    lock: adw::Bin,
    locked: Cell<bool>,
    /// The dialogs hidden by the cover.
    hidden: RefCell<Vec<adw::Dialog>>,
    /// The lock's own questions.
    own: RefCell<Vec<adw::Dialog>>,
    /// The app's other windows hidden by the cover.
    windows: RefCell<Vec<gtk::Window>>,
    /// What had the focus.
    focus: glib::WeakRef<gtk::Widget>,
    /// The widget libadwaita switches off under an open dialog.
    inert: glib::WeakRef<gtk::Widget>,
    /// Kept: its signal says when a dialog opens or closes.
    dialogs: RefCell<Option<gtk::gio::ListModel>>,
}

thread_local! {
    static COVERS: RefCell<Vec<Rc<Cover>>> = const { RefCell::new(Vec::new()) };
    static OWN: Cell<bool> = const { Cell::new(false) };
    /// Windows opened within [own]: never hidden.
    static OWN_WINDOWS: RefCell<Vec<glib::WeakRef<gtk::Window>>> = const { RefCell::new(Vec::new()) };
}

fn of(win: &adw::ApplicationWindow) -> Option<Rc<Cover>> {
    COVERS.with(|c| c.borrow().iter().find(|x| x.win.upgrade().as_ref() == Some(win)).cloned())
}

/// Puts `content` in the window, with room for the lock beside it.
pub fn install(win: &adw::ApplicationWindow, content: &impl IsA<gtk::Widget>) {
    let app = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_hexpand(true);
    content.set_vexpand(true);
    app.append(content);
    let lock = adw::Bin::builder().hexpand(true).vexpand(true).visible(false).build();
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.append(&app);
    outer.append(&lock);
    win.set_content(Some(&crate::ui::room::whole(&outer)));
    let dialogs = win.dialogs();
    let c = Rc::new(Cover {
        win: win.downgrade(),
        outer,
        app,
        lock,
        locked: Cell::new(false),
        hidden: RefCell::default(),
        own: RefCell::default(),
        windows: RefCell::default(),
        focus: Default::default(),
        inert: Default::default(),
        dialogs: RefCell::new(None),
    });
    let weak = Rc::downgrade(&c);
    dialogs.connect_items_changed(move |_, _, _, _| {
        let Some(c) = weak.upgrade().filter(|c| c.locked.get()) else { return };
        c.hide_dialogs();
        // libadwaita may not be done with it yet: once more, before anything is drawn.
        glib::idle_add_local_full(glib::Priority::HIGH, move || {
            if c.locked.get() {
                c.hide_dialogs();
            }
            glib::ControlFlow::Break
        });
    });
    c.dialogs.replace(Some(dialogs));
    // A dialog from before the window was on the screen opens only when it is.
    let weak = Rc::downgrade(&c);
    win.connect_map(move |_| {
        let weak = weak.clone();
        glib::idle_add_local_full(glib::Priority::HIGH, move || {
            if let Some(c) = weak.upgrade().filter(|c| c.locked.get()) {
                c.hide_dialogs();
            }
            glib::ControlFlow::Break
        });
    });
    // Windows that open later. Not the application's list: a dialog that finds no window to lie in makes
    // one of its own, which isn't on that.
    let (weak, before) = (Rc::downgrade(&c), RefCell::new(Vec::<glib::WeakRef<gtk::Window>>::new()));
    let watch = move |all: &gtk::gio::ListModel| {
        if weak.upgrade().is_none() {
            return;
        }
        before.borrow_mut().retain(|w| w.upgrade().is_some());
        for w in all.iter::<gtk::Widget>().flatten().filter_map(|w| w.downcast::<gtk::Window>().ok()) {
            if before.borrow().iter().any(|b| b.upgrade().as_ref() == Some(&w)) {
                continue;
            }
            before.borrow_mut().push(w.downgrade());
            keep_file_window(&w);
            if OWN.with(|o| o.get()) {
                OWN_WINDOWS.with(|o| o.borrow_mut().push(w.downgrade()));
            }
            let weak = weak.clone();
            w.connect_visible_notify(move |w| {
                if let Some(c) = weak.upgrade().filter(|c| c.locked.get()) {
                    c.hide_window(w);
                }
            });
        }
    };
    let all = gtk::Window::toplevels();
    watch(&all);
    all.connect_items_changed(move |all, _, _, _| watch(all));
    COVERS.with(|x| {
        let mut x = x.borrow_mut();
        x.retain(|o| o.win.upgrade().is_some());
        x.push(c);
    });
}

/// GTK's window to save a file (also the one it keeps hidden while the phone's own is used) frees its main
/// part before the name field, which then writes into the freed memory: now and then the app ended there
/// (GTK 4.24). So that part is kept until the field is gone.
fn keep_file_window(w: &gtk::Window) {
    if w.type_().name() != "GtkFileChooserDialog" {
        return;
    }
    let w = w.downgrade();
    // (Its parts are made after the window itself.)
    glib::idle_add_local_full(glib::Priority::HIGH, move || {
        let Some(w) = w.upgrade() else { return glib::ControlFlow::Break };
        let (part, field) = (inside(w.upcast_ref(), "GtkFileChooserWidget"), w.titlebar().and_then(|t| inside(&t, "GtkFileChooserEntry")));
        if let (Some(part), Some(field)) = (part, field) {
            field.add_weak_ref_notify_local(move || {
                glib::idle_add_local_once(move || drop(part));
            });
        }
        glib::ControlFlow::Break
    });
}

/// The first widget of that type in `w`.
fn inside(w: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    let mut c = w.first_child();
    while let Some(x) = c {
        if x.type_().name() == name {
            return Some(x);
        }
        if let Some(f) = inside(&x, name) {
            return Some(f);
        }
        c = x.next_sibling();
    }
    None
}

/// Whether the lock covers the window.
pub fn shown(win: &adw::ApplicationWindow) -> bool {
    of(win).is_some_and(|c| c.locked.get())
}

/// Hides the app and shows `lock`. Again while locked: `lock` takes the place of the one before.
pub fn show(win: &adw::ApplicationWindow, lock: &impl IsA<gtk::Widget>) {
    if of(win).is_none() {
        // Never no lock because install() was forgotten.
        let content = win.content().unwrap_or_else(|| gtk::Box::new(gtk::Orientation::Vertical, 0).upcast());
        win.set_content(gtk::Widget::NONE);
        install(win, &content);
    }
    let Some(c) = of(win) else { return };
    if !c.locked.replace(true) {
        c.focus.set(gtk::prelude::GtkWindowExt::focus(win).as_ref());
        c.app.set_visible(false);
        c.app.set_sensitive(false);
        for w in gtk::Window::toplevels().iter::<gtk::Widget>().flatten().filter_map(|w| w.downcast::<gtk::Window>().ok()) {
            c.hide_window(&w);
        }
    }
    c.put_lock(Some(lock.as_ref()));
    c.lock.set_visible(true);
    c.hide_dialogs();
    lock.child_focus(gtk::DirectionType::TabForward);
}

/// Takes the lock away. Call it only when the app is unlocked.
pub fn hide(win: &adw::ApplicationWindow) {
    let Some(c) = of(win) else { return };
    if !c.locked.replace(false) {
        return;
    }
    keep_cursors();
    // A question of the lock that nobody answered ("Forgot PIN?", then the fingerprint): it goes.
    for d in c.own.take() {
        d.force_close();
    }
    c.lock.set_visible(false);
    c.put_lock(None);
    c.app.set_sensitive(true);
    c.app.set_visible(true);
    let open = c.open_dialogs();
    for d in c.hidden.take() {
        if open.contains(&d) {
            d.set_visible(true);
        }
    }
    c.reachable(c.open_dialogs().is_empty());
    // (One that was closed meanwhile is off GTK's list.)
    let still: Vec<gtk::Widget> = gtk::Window::toplevels().iter::<gtk::Widget>().flatten().collect();
    for w in c.windows.take() {
        if still.contains(w.upcast_ref()) {
            w.set_visible(true);
        }
    }
    if let Some(f) = c.focus.upgrade() {
        if f.is_mapped() {
            focus_back(&f);
        }
        // A dialog that comes back takes the focus itself a moment later, or isn't on the screen yet.
        let c = c.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            let Some(win) = c.win.upgrade().filter(|_| !c.locked.get()) else { return };
            let now = gtk::prelude::GtkWindowExt::focus(&win);
            let typing = now.as_ref().is_some_and(|n| n.is::<gtk::Text>() || n.is::<gtk::TextView>());
            if f.is_mapped() && !typing && now.as_ref() != Some(&f) {
                focus_back(&f);
            }
        });
    }
    c.focus.set(gtk::Widget::NONE);
}

/// (A text field would select all its text, and the next key would erase it.)
fn focus_back(f: &gtk::Widget) {
    if let Some(x) = f.downcast_ref::<gtk::Text>() {
        x.grab_focus_without_selecting();
    } else {
        f.grab_focus();
    }
}

/// For 2 s a text field that gets the focus keeps its cursor and selection; normally GTK selects all its
/// text then, and the next key would erase it.
fn keep_cursors() {
    thread_local! {
        /// GTK's setting as it was, and how many unlockings are still in their 2 s.
        static BEFORE: Cell<(bool, u32)> = const { Cell::new((true, 0)) };
    }
    let Some(s) = gtk::Settings::default() else { return };
    let (before, n) = BEFORE.get();
    BEFORE.set((if n == 0 { s.is_gtk_entry_select_on_focus() } else { before }, n + 1));
    s.set_gtk_entry_select_on_focus(false);
    glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
        let (before, n) = BEFORE.get();
        BEFORE.set((before, n - 1));
        if n == 1 {
            s.set_gtk_entry_select_on_focus(before);
        }
    });
}

/// For the lock's own questions: a dialog or window that `f` opens shows, also while locked.
pub fn own<T>(f: impl FnOnce() -> T) -> T {
    let before = OWN.with(|o| o.replace(true));
    let r = f();
    OWN.with(|o| o.set(before));
    r
}

impl Cover {
    /// The lock that was there before is freed (release.rs), or every unlocking would leave one in memory.
    fn put_lock(&self, lock: Option<&gtk::Widget>) {
        let old = self.lock.child();
        self.lock.set_child(lock);
        if let Some(old) = old.filter(|o| Some(o) != lock) {
            crate::ui::release::removed(&old);
        }
    }

    fn open_dialogs(&self) -> Vec<adw::Dialog> {
        self.dialogs.borrow().as_ref().map(|m| m.iter::<adw::Dialog>().flatten().collect()).unwrap_or_default()
    }

    fn hide_window(&self, w: &gtk::Window) {
        let mine = self.win.upgrade().is_some_and(|m| w == m.upcast_ref::<gtk::Window>());
        if mine || !w.is_visible() || OWN_WINDOWS.with(|o| o.borrow().iter().any(|x| x.upgrade().as_ref() == Some(w))) {
            return;
        }
        if !self.windows.borrow().contains(w) {
            self.windows.borrow_mut().push(w.clone());
        }
        w.set_visible(false);
    }

    fn hide_dialogs(&self) {
        let open = self.open_dialogs();
        self.own.borrow_mut().retain(|d| open.contains(d));
        self.hidden.borrow_mut().retain(|d| open.contains(d));
        for d in open {
            if self.own.borrow().contains(&d) {
                continue;
            }
            let known = self.hidden.borrow().contains(&d);
            if !known && OWN.with(|o| o.get()) {
                self.own.borrow_mut().push(d);
                continue;
            }
            if d.is_visible() {
                d.set_visible(false);
            }
            if !known {
                self.hidden.borrow_mut().push(d);
            }
        }
        // An open dialog makes what's under it unreachable; a hidden one mustn't do that to the lock.
        self.reachable(self.own.borrow().is_empty());
        // The same under a hidden dialog that opened later: the lock's question on top can be answered.
        let top = self.own.borrow().last().cloned();
        let mut w = top.as_ref().and_then(|d| d.child());
        while let Some(p) = w.filter(|p| !p.is::<gtk::Window>()) {
            if !(p.can_target() && p.can_focus()) {
                p.set_can_target(true);
                p.set_can_focus(true);
            }
            w = p.parent();
        }
    }

    /// Whether the window's content can be tapped and focused. Under an open dialog libadwaita switches
    /// that off, on a widget of its own around the content: found by what it did, not by its name.
    fn reachable(&self, yes: bool) {
        let mut w = self.outer.parent();
        while let Some(p) = w.filter(|p| !p.is::<gtk::Window>()) {
            if yes && !(p.can_target() && p.can_focus()) {
                p.set_can_target(true);
                p.set_can_focus(true);
                self.inert.set(Some(&p));
            } else if !yes && self.inert.upgrade().as_ref() == Some(&p) {
                p.set_can_target(false);
                p.set_can_focus(false);
            }
            w = p.parent();
        }
    }
}
