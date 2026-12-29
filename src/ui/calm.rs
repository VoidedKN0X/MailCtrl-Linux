// SPDX-License-Identifier: GPL-3.0-only
//! Typing in a question goes on when the window gets lower or is turned. libadwaita 1.10 hides a dialog for one frame when
//! the window crosses 360 px of height or 450 px of width, and a text field in it then loses the focus: the cursor is gone,
//! and with it the on-screen keyboard. Here a dialog that opens on a phone keeps one shape, the sheet, so nothing is hidden;
//! and the field stays in sight when the window gets lower.
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// libadwaita's own limits for its dialogs.
const NARROW: i32 = 450;
const SHORT: i32 = 360;

/// Call once for a window, before it is shown: for every dialog and question that opens over it.
pub fn dialogs(win: &adw::ApplicationWindow) {
    let calm: Rc<RefCell<Vec<glib::WeakRef<adw::Dialog>>>> = Rc::default();
    let c = calm.clone();
    win.connect_visible_dialog_notify(move |w| {
        let Some(d) = w.visible_dialog() else { return };
        c.borrow_mut().retain(|k| k.upgrade().is_some());
        if c.borrow().iter().any(|k| k.upgrade().as_ref() == Some(&d)) {
            return;
        }
        // A window larger than a phone, upright or on its side, keeps libadwaita's own way.
        let (width, height) = size(w);
        if width > NARROW && height > NARROW {
            return;
        }
        // The dialog's own bin, the one around its sheet; anything else there is another version of libadwaita: left alone.
        let mut child = d.first_child();
        let bin = loop {
            let Some(w) = child else { return };
            child = w.next_sibling();
            let Ok(bin) = w.downcast::<adw::BreakpointBin>() else { continue };
            if bin.child().is_some_and(|s| matches!(s.type_().name(), "AdwFloatingSheet" | "AdwBottomSheet")) {
                break bin;
            }
        };
        // The breakpoint added last goes first, and this one always holds: the bin never changes to another one.
        let always = adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MinWidth, 0., adw::LengthUnit::Px);
        // (libadwaita takes its two classes away with a breakpoint it doesn't know: they are set again right after it.)
        let (dw, ww) = (d.downgrade(), w.downgrade());
        bin.connect_current_breakpoint_notify(move |_| {
            if let (Some(d), Some(w)) = (dw.upgrade(), ww.upgrade()) {
                classes(&d, size(&w));
            }
        });
        bin.add_breakpoint(adw::Breakpoint::new(always));
        c.borrow_mut().push(d.downgrade());
    });
    win.connect_realize(move |w| {
        let (calm, win, before, quiet) = (calm.clone(), w.downgrade(), Cell::new((0, 0)), Rc::new(Cell::new(-1)));
        if let Some(s) = w.surface() {
            s.connect_layout(move |_, width, height| {
                if before.replace((width, height)) == (width, height) {
                    return;
                }
                for d in calm.borrow().iter().filter_map(|d| d.upgrade()) {
                    classes(&d, (width, height));
                }
                // What follows runs in the frames after this one: only then everything has its new size.
                if let Some(w) = win.upgrade().filter(|w| w.visible_dialog().is_some()) {
                    if quiet.replace(0) < 0 {
                        follow(&w, quiet.clone());
                    }
                }
            });
        }
    });
}

fn size(w: &adw::ApplicationWindow) -> (i32, i32) {
    w.surface().map_or((w.width(), w.height()), |s| (s.width(), s.height()))
}

/// Keeps the text field you are typing in in sight until the dialog has its final size, which can take some frames (buttons
/// that take a second line). It scrolls only when that size has changed: never against your finger.
fn follow(w: &adw::ApplicationWindow, quiet: Rc<Cell<i32>>) {
    let last = Cell::new((-1., -1.));
    w.add_tick_callback(move |w, _| {
        let view = typing(w);
        let size = view.as_ref().map_or((0., 0.), |(a, _, _)| (a.page_size(), a.upper()));
        if last.replace(size) != size {
            quiet.set(0);
            if let Some((a, top, bottom)) = view {
                a.clamp_page(top, bottom);
            }
        }
        quiet.set(quiet.get() + 1);
        if quiet.get() < 10 {
            return glib::ControlFlow::Continue;
        }
        quiet.set(-1);
        glib::ControlFlow::Break
    });
}

/// The scroll position of the dialog's page, and where on that page the field you are typing in begins and ends. Of a field
/// of several lines, which can be higher than the room there is: the line with the cursor.
fn typing(w: &adw::ApplicationWindow) -> Option<(gtk::Adjustment, f64, f64)> {
    let f = gtk::prelude::GtkWindowExt::focus(w)?;
    if !f.is_ancestor(&w.visible_dialog()?) {
        return None;
    }
    let (x, y, height) = if let Some(t) = f.downcast_ref::<gtk::TextView>() {
        let line = t.cursor_locations(None).0;
        let (x, y) = t.buffer_to_window_coords(gtk::TextWindowType::Widget, line.x(), line.y());
        (x, y, line.height())
    } else if f.is::<gtk::Text>() {
        (0, 0, f.height())
    } else {
        return None;
    };
    let v = f.ancestor(gtk::Viewport::static_type()).and_downcast::<gtk::Viewport>()?;
    let a = v.vadjustment()?;
    let top = a.value() + f64::from(f.compute_point(&v, &gtk::graphene::Point::new(x as f32, y as f32))?.y());
    Some((a, top - 8., top + f64::from(height) + 8.))
}

/// The classes libadwaita gives a dialog in a narrow and in a low window: its margins and the small form of a question.
fn classes(d: &adw::Dialog, (width, height): (i32, i32)) {
    for (class, on) in [("narrow", width <= NARROW), ("short", height <= SHORT)] {
        if on != d.has_css_class(class) {
            if on { d.add_css_class(class) } else { d.remove_css_class(class) }
        }
    }
}
