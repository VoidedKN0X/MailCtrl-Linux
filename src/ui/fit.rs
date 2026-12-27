// SPDX-License-Identifier: GPL-3.0-only
//! Large text (up to twice the size) and long words: nothing makes a page wider than the screen, or everything on it is
//! cut at the right edge. The same file in every Ctrl app that needs it.

use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

/// The width there is for `w`: its window's, or the screen's when the window is wider. 0: not known yet.
fn room_for(w: &impl IsA<gtk::Widget>) -> i32 {
    let Some(root) = w.root() else { return 0 };
    let screen = root.surface().and_then(|s| s.display().monitor_at_surface(&s)).map_or(0, |m| m.geometry().width());
    if screen > 0 { root.width().min(screen) } else { root.width() }
}

/// Runs `f` with that width each time `w` comes on screen.
fn when_sized<W: IsA<gtk::Widget>>(w: &W, f: impl Fn(&W, i32) + 'static) {
    let f = Rc::new(f);
    w.connect_map(move |w| {
        let f = f.clone();
        w.add_tick_callback(move |w, _| match room_for(w) {
            0 => glib::ControlFlow::Continue,
            width => {
                f(w, width);
                glib::ControlFlow::Break
            }
        });
    });
}

/// A big number gets smaller when there is no room for it (large text): the page was wider than the screen then.
/// `outer`: what stands beside it, margins too.
#[allow(dead_code)]
pub fn number(l: &gtk::Label, outer: i32) {
    fn fit(l: &gtk::Label, room: i32) {
        l.set_attributes(None);
        let mut scale = 1.0;
        // (More than once: the space between the letters doesn't get smaller with them.)
        for _ in 0..4 {
            let min = l.measure(gtk::Orientation::Horizontal, -1).0;
            if min <= room || room <= 0 {
                break;
            }
            scale *= room as f64 / min as f64 * 0.97;
            let small = gtk::pango::AttrList::new();
            small.insert(gtk::pango::AttrFloat::new_scale(scale));
            l.set_attributes(Some(&small));
        }
    }
    when_sized(l, move |l, width| fit(l, width - outer));
    // (The digits are all as wide as each other, so only another number of them asks for a new look.)
    let count = std::cell::Cell::new(l.label().chars().count());
    l.connect_label_notify(move |l| {
        let now = l.label().chars().count();
        if count.replace(now) != now {
            let width = room_for(l);
            if width > 0 {
                fit(l, width - outer);
                // (Once more at the next frame: a style class that came with the text counts from then on.)
                l.add_tick_callback(move |l, _| {
                    fit(l, width - outer);
                    glib::ControlFlow::Break
                });
            }
        }
    });
}

/// A label of one line takes more of them when there is no room for it (large text). `outer`: as in [number].
#[allow(dead_code)]
pub fn line(l: &gtk::Label, outer: i32) {
    when_sized(l, move |l, width| {
        l.set_wrap(false);
        l.set_wrap(l.measure(gtk::Orientation::Horizontal, -1).0 > width - outer);
    });
}

/// The words of a button with an icon take more lines when they don't fit on one: a button that can't shrink makes the
/// whole page wider than the screen. (Not for the items of a menu: a menu with one that wraps doesn't open.)
#[allow(dead_code)]
pub fn button(b: &gtk::Button) {
    fn walk(w: &gtk::Widget) {
        if let Some(l) = w.downcast_ref::<gtk::Label>() {
            l.set_wrap(true);
            l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            // (Without this a button that is tall enough for two lines breaks words that fit on one, at normal text too.)
            l.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
        }
        let mut c = w.first_child();
        while let Some(x) = c {
            walk(&x);
            c = x.next_sibling();
        }
    }
    walk(b.upcast_ref());
}
