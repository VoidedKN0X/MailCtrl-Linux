// SPDX-License-Identifier: GPL-3.0-only
//! When an absence counts as leaving the app, for "Lock again". The same file in every Ctrl app.
//!
//! GTK takes the window's "active" away for a moment whenever a menu or a drop-down opens (it was back
//! within a quarter of a second on the phone). An absence shorter than [`BLINK_MS`] is not leaving:
//! it locks nothing and uses nothing up. The time comes from a clock that goes on while the phone
//! sleeps, so a timer that only runs after waking up changes nothing about the decision.

use std::cell::Cell;

/// Shorter than this is a menu opening, not leaving.
const BLINK_MS: i64 = 400;
/// How soon after [`expect_return`] the leaving must follow, and how long that trip may take.
const TRIP_START_MS: i64 = 5_000;
const TRIP_MS: i64 = 5 * 60_000;

#[derive(Clone, Copy, Default)]
struct State {
    /// Since when the window isn't in front (None: it is).
    left: Option<i64>,
    /// When the app itself last opened something else (file chooser, browser).
    expected: Option<i64>,
    /// Counts the absences, so a timer knows its own.
    turn: u64,
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State { left: None, expected: None, turn: 0 }) };
}

/// Milliseconds since boot, sleep included.
fn clock() -> i64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .map(|s| (s * 1000.0) as i64)
        .unwrap_or_else(|| gtk::glib::monotonic_time() / 1000)
}

/// How long this absence has lasted; None in front, or while it may still be a menu opening.
fn away(s: State, now: i64) -> Option<i64> {
    let ms = now - s.left?;
    // A clock that went backwards says nothing: then rather lock.
    if ms < 0 {
        return Some(i64::MAX);
    }
    (ms >= BLINK_MS).then_some(ms)
}

fn decide(s: State, now: i64, timeout_ms: Option<i64>) -> bool {
    let (Some(ms), Some(limit)) = (away(s, now), timeout_ms) else { return false };
    let trip = matches!((s.left, s.expected), (Some(l), Some(e)) if l - e < TRIP_START_MS);
    if trip && ms < TRIP_MS {
        return false;
    }
    ms >= limit
}

fn leave(mut s: State, now: i64) -> State {
    // Already away: the time goes on from the first moment.
    if s.left.is_none() {
        s.left = Some(now);
        s.turn += 1;
    }
    s
}

fn come_back(mut s: State, now: i64) -> State {
    // A menu that opened on the way to the file chooser doesn't use up the expected return.
    if away(s, now).is_some() {
        s.expected = None;
    }
    s.left = None;
    s
}

/// The app itself opens something else (file chooser, browser, another app): that trip isn't leaving,
/// unless it takes more than five minutes.
pub fn expect_return() {
    STATE.with(|c| c.set(State { expected: Some(clock()), ..c.get() }));
}

/// The window is no longer in front (or was closed while the app goes on).
pub fn left() {
    STATE.with(|c| c.set(leave(c.get(), clock())));
}

/// The window is in front again, or the app was just unlocked. Ask [`must_lock`] first.
pub fn here() {
    STATE.with(|c| c.set(come_back(c.get(), clock())));
}

/// Whether this absence locks the app. `timeout_ms`: "Lock again" (0 as soon as you leave, None only
/// when the app restarts).
pub fn must_lock(timeout_ms: Option<i64>) -> bool {
    decide(STATE.with(|c| c.get()), clock(), timeout_ms)
}

/// Runs `f` once it is sure that this absence isn't a menu opening. Not when the window is back by then.
#[allow(dead_code)]
pub fn when_gone(f: impl FnOnce() + 'static) {
    let turn = STATE.with(|c| c.get()).turn;
    gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(BLINK_MS as u64 + 50), move || {
        let s = STATE.with(|c| c.get());
        if s.left.is_some() && s.turn == turn {
            f();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Option<i64> = Some(0);
    const MINUTE: Option<i64> = Some(60_000);

    fn gone_at(t: i64) -> State {
        leave(State::default(), t)
    }

    #[test]
    fn a_menu_opening_is_not_leaving() {
        let s = gone_at(1_000);
        assert!(!decide(s, 1_000, NOW));
        assert!(!decide(s, 1_250, NOW));
        assert!(!decide(s, 1_399, NOW));
        assert!(come_back(s, 1_250).left.is_none());
    }

    #[test]
    fn leaving_locks() {
        let s = gone_at(1_000);
        assert!(decide(s, 1_400, NOW));
        assert!(!decide(s, 60_999, MINUTE));
        assert!(decide(s, 61_000, MINUTE));
        assert!(!decide(s, i64::MAX, None));
        assert!(!decide(State::default(), 1_000_000, NOW));
    }

    /// The phone slept right after leaving, so no timer ran: the clock alone decides.
    #[test]
    fn asleep_in_between() {
        let s = gone_at(1_000);
        assert!(decide(s, 1_000 + 8 * 3_600_000, NOW));
        assert!(decide(s, 1_000 + 8 * 3_600_000, MINUTE));
    }

    #[test]
    fn a_second_leaving_does_not_start_the_time_again() {
        let s = leave(gone_at(1_000), 59_000);
        assert_eq!(s.left, Some(1_000));
        assert!(decide(s, 61_000, MINUTE));
        // Back for real, then away again: a new absence.
        let s = leave(come_back(s, 30_000), 59_000);
        assert!(!decide(s, 61_000, MINUTE));
    }

    #[test]
    fn the_file_chooser_is_a_trip() {
        let asked = State { expected: Some(900), ..State::default() };
        let s = leave(asked, 1_000);
        assert!(!decide(s, 200_000, NOW));
        assert!(decide(s, 1_000 + TRIP_MS, NOW));
        // The menu it was chosen from closes first: the trip is still expected.
        let s = leave(come_back(s, 1_200), 1_500);
        assert!(!decide(s, 200_000, NOW));
        // Once back from it, the next leaving is a real one.
        let s = leave(come_back(s, 200_000), 201_000);
        assert!(decide(s, 202_000, NOW));
        // Asked long before: not this leaving.
        assert!(decide(leave(asked, 10_000), 11_000, NOW));
    }

    #[test]
    fn a_clock_that_went_back_locks() {
        assert!(decide(gone_at(5_000), 1_000, MINUTE));
    }
}
