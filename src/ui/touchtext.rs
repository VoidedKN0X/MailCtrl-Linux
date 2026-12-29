// SPDX-License-Identifier: GPL-3.0-only
//! Text that can be marked leaves the finger free. GtkLabel takes every drag on such a text to mark it, by finger too; then
//! a page can't be scrolled from there. (By finger marking led to nothing: GtkLabel offers no "Copy" for it.) So its own
//! gestures rest while a finger is on it, and are back for the mouse pointer.
//!
//! Before taking this over: look for add_controller on labels that can be marked. A GestureClick or GestureDrag of the app's
//! own there would rest too. Give it a name (set_name), or put it on the box around the label.

use adw::prelude::*;
use gtk::{gdk, glib};

const OURS: &str = "touchtext";

/// Once per window: holds for every text in it, also in its dialogs. (What is touched in a dialog never reaches the window.)
pub fn install(win: &adw::ApplicationWindow) {
    watch(win);
    win.connect_visible_dialog_notify(|w| {
        if let Some(d) = w.visible_dialog() {
            watch(&d);
        }
    });
}

fn watch(w: &impl IsA<gtk::Widget>) {
    if w.observe_controllers().iter::<glib::Object>().flatten().filter_map(|c| c.downcast::<gtk::EventController>().ok()).any(|c| c.name().as_deref() == Some(OURS)) {
        return;
    }
    let c = gtk::EventControllerLegacy::builder().name(OURS).propagation_phase(gtk::PropagationPhase::Capture).build();
    let resting = std::cell::RefCell::new(Vec::<glib::WeakRef<gtk::Gesture>>::new());
    c.connect_event(move |c, e| {
        match e.event_type() {
            gdk::EventType::TouchBegin => {
                if let Some(l) = under(c, e) {
                    // The tap goes on to the list now. A row that opens nothing doesn't take the focus for it: a row with a long text,
                    // taller than the page, would make the page jump to its end.
                    if let Some(r) = l.ancestor(gtk::ListBoxRow::static_type()).and_downcast::<gtk::ListBoxRow>().filter(|r| !r.is_activatable()) {
                        r.set_focus_on_click(false);
                    }
                    resting.borrow_mut().retain(|g| g.upgrade().is_some());
                    for g in l.observe_controllers().iter::<glib::Object>().flatten() {
                        let own = g.is::<gtk::GestureDrag>() || g.is::<gtk::GestureClick>();
                        if let Some(g) = g.downcast::<gtk::Gesture>().ok().filter(|g| own && g.propagation_phase() == gtk::PropagationPhase::Bubble && g.name().is_none()) {
                            g.set_propagation_phase(gtk::PropagationPhase::None);
                            resting.borrow_mut().push(g.downgrade());
                        }
                    }
                }
            }
            gdk::EventType::ButtonPress => {
                for g in resting.take().iter().filter_map(glib::WeakRef::upgrade) {
                    g.set_propagation_phase(gtk::PropagationPhase::Bubble);
                }
            }
            _ => {}
        }
        glib::Propagation::Proceed
    });
    w.add_controller(c);
}

/// The text that can be marked at the place of this touch.
fn under(c: &gtk::EventControllerLegacy, e: &gdk::Event) -> Option<gtk::Label> {
    let w = c.widget()?.root()?;
    let (x, y) = e.position()?;
    let (dx, dy) = w.native()?.surface_transform();
    let at = w.pick(x - dx, y - dy, gtk::PickFlags::DEFAULT)?;
    let l = at.ancestor(gtk::Label::static_type())?.downcast::<gtk::Label>().ok()?;
    l.is_selectable().then_some(l)
}
