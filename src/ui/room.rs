// SPDX-License-Identifier: GPL-3.0-only
//! On its side with the keyboard open, a phone's window is only about 200 px high. The floating tab bar would then lie over
//! the search field you are typing in, and below the header, the field and its chips nothing of the list would be left. So the
//! bar and the chips step aside while the window is that low. (Not as a step of the window, an AdwBreakpoint: that takes the
//! cursor out of the field.)
use adw::prelude::*;
use gtk::glib;
use std::cell::Cell;
use std::rc::Rc;

/// Lower than this only with the keyboard open: a phone on its side has about 355.
const LOW: i32 = 260;

/// `w` is only there while the window has room.
#[allow(dead_code)]
pub fn only_with(win: &adw::ApplicationWindow, w: &impl IsA<gtk::Widget>) {
    watch(win, w.as_ref(), |w, room| w.set_visible(room));
}

/// The floating tab bar, whose visibility says already whether the tabs are in the header: it isn't drawn or tapped meanwhile.
#[allow(dead_code)]
pub fn bar(win: &adw::ApplicationWindow, bar: &impl IsA<gtk::Widget>) {
    watch(win, bar.as_ref(), |b, room| b.set_child_visible(room));
}

fn watch(win: &adw::ApplicationWindow, w: &gtk::Widget, f: fn(&gtk::Widget, bool)) {
    let w = w.downgrade();
    let start = move |win: &adw::ApplicationWindow| {
        let Some(s) = win.surface() else { return };
        let (w, before, id) = (w.clone(), Cell::new(true), Rc::new(Cell::new(None::<glib::SignalHandlerId>)));
        let own = id.clone();
        let handler = s.connect_layout(move |s, _, height| {
            if w.upgrade().is_none() {
                // (The page it was on is closed.)
                if let Some(id) = own.take() {
                    s.disconnect(id);
                }
                return;
            }
            let room = height >= LOW;
            if before.replace(room) != room {
                let w = w.clone();
                glib::idle_add_local_once(move || {
                    if let Some(w) = w.upgrade() {
                        f(&w, room);
                    }
                });
            }
        });
        id.set(Some(handler));
    };
    if win.surface().is_some() {
        start(win);
    } else {
        win.connect_realize(start);
    }
}
