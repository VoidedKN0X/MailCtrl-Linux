// SPDX-License-Identifier: GPL-3.0-only
//! Pull down to refresh (the same file in every Ctrl app that has it). The pull itself is GTK's own:
//! the list gives a little past its top, with the glow the theme draws.

use std::cell::Cell;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

thread_local! {
    /// The last refresh by a pull. One per pull, however long it lasts, also when the refresh puts a new
    /// list in the old one's place halfway.
    static LAST: Cell<i64> = const { Cell::new(0) };
}

/// Pull down at the top of `s` to call `f`. GTK reports the edge only for a finger (or a touchpad)
/// that goes on well past it, never for a fling that ends there; a mouse wheel doesn't count.
pub fn on_pull(s: &gtk::ScrolledWindow, f: impl Fn() + 'static) {
    // A list shorter than the screen has no scroll bar, and GTK then takes no drag at all. "External"
    // (scrolls, never a bar) keeps it pullable; a longer one has its bar as before.
    let fit = |s: &gtk::ScrolledWindow| {
        let a = s.vadjustment();
        let want = if a.upper() - a.lower() > a.page_size() { gtk::PolicyType::Automatic } else { gtk::PolicyType::External };
        if s.vscrollbar_policy() != want {
            s.set_vscrollbar_policy(want);
        }
    };
    let waiting = Rc::new(Cell::new(false));
    let weak = s.downgrade();
    s.vadjustment().connect_changed(move |_| {
        // Not while the list is being laid out.
        if waiting.replace(true) {
            return;
        }
        let (weak, waiting) = (weak.clone(), waiting.clone());
        glib::idle_add_local_once(move || {
            waiting.set(false);
            if let Some(s) = weak.upgrade() {
                fit(&s);
            }
        });
    });
    let wheel = Rc::new(Cell::new(0i64));
    let sc = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    sc.set_propagation_phase(gtk::PropagationPhase::Capture);
    let w = wheel.clone();
    sc.connect_scroll(move |c, _, _| {
        if c.unit() == gtk::gdk::ScrollUnit::Wheel {
            w.set(glib::monotonic_time());
        }
        glib::Propagation::Proceed
    });
    s.add_controller(sc);
    s.connect_edge_overshot(move |_, pos| {
        let now = glib::monotonic_time();
        if pos == gtk::PositionType::Top && now - wheel.get() > 200_000 && now - LAST.get() > 1_500_000 {
            LAST.set(now);
            f();
        }
    });
}
