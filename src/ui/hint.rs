// SPDX-License-Identifier: GPL-3.0-only
//! The hint in an empty field ("Search chats"), and the name of an entry row (in the empty row, and small above what is
//! typed), stay on one line; GTK cuts them off with "…" where the text is large. Here they get smaller letters instead,
//! down to 0.65; what is still too long then ends in "…".

use adw::prelude::*;
use gtk::glib;

/// Once per field: `w` is an entry, a search entry, an entry row, or anything around one.
pub fn fits(w: &impl IsA<gtk::Widget>) {
    let w = w.upcast_ref::<gtk::Widget>();
    crate::ui::fit::when_sized(w, |w, _| soon(w));
    // (While you type, a row shows its "Apply" button, and the name above has less room.)
    w.connect_state_flags_changed(|w, _| soon(w));
    if let Some(e) = w.dynamic_cast_ref::<gtk::Editable>() {
        let w = w.downgrade();
        e.connect_changed(move |_| {
            if let Some(w) = w.upgrade() {
                soon(&w);
            }
        });
    }
}

/// In the next frames: what is new, or turned, has its width only after the first of them.
fn soon(w: &gtk::Widget) {
    let left = std::cell::Cell::new(5);
    w.add_tick_callback(move |w, _| {
        each(w);
        left.set(left.get() - 1);
        if left.get() > 0 { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
    });
}

fn each(w: &gtk::Widget) {
    let mut c = w.first_child();
    while let Some(x) = c {
        c = x.next_sibling();
        let Some(l) = x.downcast_ref::<gtk::Label>() else {
            each(&x);
            continue;
        };
        let name = || (l.has_css_class("title") || l.has_css_class("subtitle")) && l.ancestor(adw::EntryRow::static_type()).is_some();
        // (A name is as wide as its own letters: its room is that of the text beside it.)
        let room = match l.css_name() == "placeholder" {
            true => l.width(),
            false if name() => w.observe_children().iter::<glib::Object>().flatten().find_map(|c| c.downcast::<gtk::Text>().ok()).map_or(0, |t| t.width()),
            false => 0,
        };
        if room > 0 {
            // (GTK gives its hint a natural width of a few letters only: the text itself is measured, at its own size.)
            let all = l.create_pango_layout(Some(&l.label()));
            all.set_attributes(None);
            let (room, needs) = (f64::from(room), f64::from(all.pixel_size().0));
            let scale = if needs > room { f64::max(room / needs * 0.97, 0.65) } else { 1.0 };
            let now = l.attributes().and_then(|a| a.iterator().get(gtk::pango::AttrType::Scale)).and_then(|a| a.downcast_ref::<gtk::pango::AttrFloat>().map(|a| a.value())).unwrap_or(1.0);
            if (scale - now).abs() > 0.005 {
                let small = gtk::pango::AttrList::new();
                small.insert(gtk::pango::AttrFloat::new_scale(scale));
                l.set_attributes(Some(&small));
            }
        }
    }
}
