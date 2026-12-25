// SPDX-License-Identifier: GPL-3.0-only
//! Haptic feedback: a short vibration under the finger, through feedbackd, the phone's service for it. It follows the
//! phone's own setting: with feedback set to silent nothing happens, and it's never a sound.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

/// A light touch: a PIN key, another tab.
#[allow(dead_code)]
pub const TOUCH: &str = "button-pressed";
/// A switch turned on.
#[allow(dead_code)]
pub const ON: &str = "button-pressed";
/// A switch turned off.
#[allow(dead_code)]
pub const OFF: &str = "button-released";
/// Firmer: a wrong PIN, a long press.
#[allow(dead_code)]
pub const FIRM: &str = "window-close";

/// How long it isn't asked again after feedbackd wasn't there or didn't answer.
const REST: Duration = Duration::from_secs(30);

#[derive(Default)]
struct State {
    bus: Option<gio::DBusConnection>,
    gate: Gate,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// One at a time: a tap while the one before isn't answered yet has no vibration of its own.
#[derive(Default)]
struct Gate {
    asking: bool,
    rest_until: Option<Instant>,
}

impl Gate {
    fn enter(&mut self, now: Instant) -> bool {
        let free = !self.asking && self.rest_until.is_none_or(|t| now >= t);
        self.asking |= free;
        free
    }

    fn leave(&mut self, ok: bool, now: Instant) {
        self.asking = false;
        self.rest_until = (!ok).then(|| now + REST);
    }
}

/// What TriggerFeedback takes; feedbackd refuses any other types. The profile "quiet" can only take something away
/// from the phone's own setting: the sound that "full" has for these events.
fn args(app_id: &str, event: &str) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    dict.insert("profile", "quiet");
    // (The dictionary itself: `dict.end()` is a Variant already, which would become a "v" in here.)
    (app_id, event, dict, -1i32).to_variant()
}

/// Vibrates for `event`. On the main thread; nothing waits for it.
pub fn haptic(app_id: &'static str, event: &'static str) {
    let bus = STATE.with_borrow_mut(|s| {
        s.bus.take_if(|b| b.is_closed());
        s.gate.enter(Instant::now()).then(|| s.bus.clone())
    });
    match bus {
        None => {}
        Some(Some(bus)) => ask(&bus, app_id, event),
        Some(None) => gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |r| match r {
            Ok(bus) => {
                STATE.with_borrow_mut(|s| s.bus = Some(bus.clone()));
                ask(&bus, app_id, event);
            }
            Err(_) => done(false),
        }),
    }
}

fn ask(bus: &gio::DBusConnection, app_id: &str, event: &str) {
    const NAME: &str = "org.sigxcpu.Feedback";
    let reply = glib::VariantTy::new("(u)").ok();
    bus.call(Some(NAME), "/org/sigxcpu/Feedback", NAME, "TriggerFeedback", Some(&args(app_id, event)), reply, gio::DBusCallFlags::NONE, 1000, gio::Cancellable::NONE, |r| done(r.is_ok()));
}

fn done(ok: bool) {
    // (Not when the app is closing.)
    let _ = STATE.try_with(|s| s.borrow_mut().gate.leave(ok, Instant::now()));
}

#[cfg(test)]
#[test]
fn feedbackd_takes_these_types_too() {
    let v = args("com.example.App", TOUCH);
    assert_eq!(v.type_().as_str(), "(ssa{sv}i)");
    let d = glib::VariantDict::new(Some(&v.child_value(2)));
    assert_eq!(d.lookup::<String>("profile").unwrap().as_deref(), Some("quiet"));
    assert_eq!(d.lookup_value("important", None), None);
    assert_eq!(v.child_value(3).get::<i32>(), Some(-1));
}

#[cfg(test)]
#[test]
fn quick_taps_do_not_pile_up() {
    let (mut g, t) = (Gate::default(), Instant::now());
    assert!(g.enter(t) && !g.enter(t));
    g.leave(true, t);
    assert!(g.enter(t));
    // Nobody there: it isn't asked again at every tap.
    g.leave(false, t);
    assert!(!g.enter(t) && !g.enter(t + REST / 2));
    assert!(g.enter(t + REST));
}
