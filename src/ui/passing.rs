// SPDX-License-Identifier: GPL-3.0-only
//! A number field on a page that scrolls. GTK changes its number when a finger goes up or down over it, and at the first
//! touch of "+" or "-" already: scrolling past it would change what it says. Its text also keeps every finger to itself, and
//! the page stood still. Here a touch counts once it is a tap or is held; a finger that goes on belongs to the page.
//! (A mouse and the keys work as GTK has them, but the wheel scrolls the page.)
use gtk::prelude::*;
use gtk::{gdk, glib, graphene};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// The wheel and a swipe up or down pass `w` by. (A number field's text has its own swipe.)
fn no_wheel(w: &impl IsA<gtk::Widget>) {
    for c in w.as_ref().observe_controllers().iter::<glib::Object>().flatten() {
        if c.is::<gtk::EventControllerScroll>() || c.is::<gtk::GestureSwipe>() {
            let _ = c.downcast::<gtk::EventController>().map(|c| c.set_propagation_phase(gtk::PropagationPhase::None));
        }
    }
    let mut child = w.as_ref().first_child();
    while let Some(c) = child {
        if c.is::<gtk::Text>() {
            no_wheel(&c);
        }
        child = c.next_sibling();
    }
}

/// How far a finger goes before it is no longer a tap.
const FAR: f64 = 8.0;
/// "+" or "-" held: the first step, and the next ones (as in GTK).
const HELD: Duration = Duration::from_millis(500);
const NEXT: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Number,
    More,
    Less,
}

/// A finger on the field that may still be a tap, or holds "+" or "-".
struct Finger {
    id: gdk::EventSequence,
    at: (f64, f64),
    part: Part,
    /// (Only while it waits for the next step; `counted`: there was one.)
    timer: Option<glib::SourceId>,
    counted: bool,
}

fn part_at(field: &gtk::SpinButton, (x, y): (f64, f64)) -> Option<Part> {
    let native = field.native()?;
    let (left, top) = native.surface_transform();
    let p = native.compute_point(field, &graphene::Point::new((x - left) as f32, (y - top) as f32))?;
    let hit = field.pick(p.x() as f64, p.y() as f64, gtk::PickFlags::DEFAULT)?;
    let is = |class: &str| hit.has_css_class(class) || hit.parent().is_some_and(|w| w.has_css_class(class));
    Some(if is("up") { Part::More } else if is("down") { Part::Less } else { Part::Number })
}

fn step(field: &gtk::SpinButton, part: Part) {
    // (What was typed counts first, as in GTK.)
    field.update();
    field.spin(if part == Part::More { gtk::SpinType::StepForward } else { gtk::SpinType::StepBackward }, field.adjustment().step_increment());
}

/// "+" or "-" goes on while the finger stays.
fn count_on(field: &glib::WeakRef<gtk::SpinButton>, finger: &Rc<RefCell<Option<Finger>>>, after: Duration) {
    let (f, state) = (field.clone(), finger.clone());
    let timer = glib::timeout_add_local_once(after, move || {
        let Some(part) = state.borrow_mut().as_mut().map(|d| {
            d.timer = None;
            d.counted = true;
            d.part
        }) else {
            return;
        };
        match f.upgrade() {
            Some(field) if field.is_mapped() && field.is_sensitive() => {
                step(&field, part);
                count_on(&f, &state, NEXT);
            }
            _ => drop(state.take()),
        }
    });
    if let Some(d) = finger.borrow_mut().as_mut() {
        d.timer = Some(timer);
    }
}

fn lift(finger: &RefCell<Option<Finger>>) -> Option<Finger> {
    let mut d = finger.take()?;
    if let Some(t) = d.timer.take() {
        t.remove();
    }
    Some(d)
}

/// The on-screen keyboard: it comes when it is asked for, not with the cursor alone, and only for the field's own input.
fn keyboard(text: &gtk::Text, touch: &gdk::Event) {
    for keys in text.observe_controllers().iter::<glib::Object>().flatten().filter_map(|c| c.downcast::<gtk::EventControllerKey>().ok()) {
        if let Some(input) = keys.im_context() {
            input.activate_osk(Some(touch));
        }
    }
}

/// Makes `field` one that a finger can scroll past. (`gtk::SpinButton`; of an `adw::SpinRow` it is the delegate.)
pub fn by(field: &gtk::SpinButton) {
    no_wheel(field);
    let touch = gtk::EventControllerLegacy::new();
    touch.set_propagation_phase(gtk::PropagationPhase::Capture);
    let finger = Rc::new(RefCell::new(None::<Finger>));
    let taken = finger.clone();
    // (The field comes from the controller: held in here it would hold itself, and its page with it, for good.)
    touch.connect_event(move |c, e| {
        use gdk::EventType::{TouchBegin, TouchCancel, TouchEnd, TouchUpdate};
        let kind = e.event_type();
        if !matches!(kind, TouchBegin | TouchUpdate | TouchEnd | TouchCancel) {
            return glib::Propagation::Proceed;
        }
        let Some(field) = c.widget().and_downcast::<gtk::SpinButton>() else { return glib::Propagation::Proceed };
        let id = e.event_sequence();
        if kind == TouchBegin {
            // (A second finger beside the first one does nothing.)
            if finger.borrow().is_none() {
                if let Some((at, part)) = e.position().and_then(|at| Some((at, part_at(&field, at)?))) {
                    finger.replace(Some(Finger { id, at, part, timer: None, counted: false }));
                    if part != Part::Number {
                        count_on(&field.downgrade(), &finger, HELD);
                    }
                }
            }
            return glib::Propagation::Stop;
        }
        if finger.borrow().as_ref().is_none_or(|d| d.id != id) {
            return glib::Propagation::Stop;
        }
        match kind {
            TouchUpdate => {
                let from = finger.borrow().as_ref().map(|d| d.at);
                if let (Some((x0, y0)), Some((x, y))) = (from, e.position()) {
                    if (x - x0).abs().max((y - y0).abs()) >= FAR {
                        lift(&finger);
                    }
                }
            }
            TouchEnd => match lift(&finger) {
                Some(Finger { part: Part::Number, .. }) => {
                    if let Some(text) = field.delegate().and_downcast::<gtk::Text>() {
                        // (The cursor goes and comes back: a keyboard closed by hand opens only then. All digits are marked.)
                        if text.has_focus() {
                            if let Some(root) = text.root() {
                                root.set_focus(gtk::Widget::NONE);
                            }
                        }
                        text.grab_focus();
                        keyboard(&text, e);
                    }
                }
                Some(d) if !d.counted => step(&field, d.part),
                _ => {}
            },
            _ => drop(lift(&finger)),
        }
        glib::Propagation::Stop
    });
    field.add_controller(touch);
    // Once the page (or a swipe back) has taken the finger, the field hears no more of it: only a gesture is told so. (Added
    // last, it is asked first.)
    let told = gtk::GestureClick::builder().touch_only(true).propagation_phase(gtk::PropagationPhase::Capture).build();
    told.connect_cancel(move |_, _| drop(lift(&taken)));
    field.add_controller(told);
}
