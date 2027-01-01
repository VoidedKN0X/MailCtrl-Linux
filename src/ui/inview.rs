// SPDX-License-Identifier: GPL-3.0-only
//! Typing in a field on a page goes on when the on-screen keyboard opens or the phone is turned. GTK scrolls to a field when
//! it gets the cursor, not when the window gets lower after that: you would type unseen. And a page that takes its other
//! shape when the phone is turned loses the cursor, or gets it back with the whole text selected: the next letter would
//! replace it. (In a dialog or question calm.rs does this.)
//! On a phone on its side a page that grows above the field with your first letter pushes it out of sight too.
use adw::prelude::*;
use gtk::{glib, graphene};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// What the floating tab bar covers at the end of a page.
const BAR: f64 = 96.;
/// Frames without a new size: the page has its final one.
const STILL: i32 = 4;
/// Frames after which it is over: without a new size, and at all.
const OVER: i32 = 12;
const LAST: i32 = 90;
/// And if the app never comes to rest.
const AT_LAST: Duration = Duration::from_secs(3);

/// The field that lost the cursor by turning, and where the cursor stood.
struct Kept {
    field: gtk::Widget,
    cursor: Option<(i32, i32, i32)>,
}

#[derive(Default)]
struct State {
    /// The field with the cursor.
    now: glib::WeakRef<gtk::Widget>,
    kept: Option<Kept>,
    /// The field with the cursor when this frame began.
    before: Option<Kept>,
    /// The window has another width, and the page may still be changing.
    turning: bool,
    /// The fields that were shown when that began.
    fields: Vec<glib::WeakRef<gtk::Widget>>,
    /// How often the window got another size.
    turns: u32,
    /// A tap, click, Tab, Enter or shortcut is being handled: where the cursor goes now is your choice. (A letter chooses no
    /// field.)
    choosing: bool,
    /// The cursor goes back after what is happening now; how often it did since the turn.
    waiting: bool,
    times: u32,
    /// The last move of a finger or turn of the wheel; and how often the cursor went somewhere else.
    hand: Option<Instant>,
    moves: u32,
    /// The window's size, and the last fields the cursor left with the size it had then: one that was behind the lock while
    /// the phone was turned has to be looked for again.
    size: (i32, i32),
    left: Vec<(glib::WeakRef<gtk::Widget>, (i32, i32))>,
    /// Where it is heard that the text in that field changes.
    text: Option<(glib::WeakRef<glib::Object>, glib::SignalHandlerId)>,
}

/// Call once for a window, before it is shown.
pub fn pages(win: &adw::ApplicationWindow) {
    let state: Rc<RefCell<State>> = Rc::default();
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let s = state.clone();
    events.connect_event(move |_, e| {
        use gtk::gdk::EventType::*;
        let mut s = s.borrow_mut();
        // (A tap scrolls nothing: it opens the keyboard.)
        if matches!(e.event_type(), TouchUpdate | Scroll) {
            s.hand = Some(Instant::now());
        }
        let tap = matches!(e.event_type(), ButtonPress | ButtonRelease | TouchBegin | TouchEnd);
        s.choosing = tap || e.downcast_ref::<gtk::gdk::KeyEvent>().is_some_and(|k| k.event_type() == KeyPress && !is_letter(k));
        if let (true, Some(b)) = (s.choosing, s.before.as_mut()) {
            b.cursor = None;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(events);
    let running = Rc::new(Cell::new(false));
    let (s, w, run) = (state.clone(), win.downgrade(), running.clone());
    win.connect_focus_widget_notify(move |win| {
        if focus_moved(&mut s.borrow_mut(), gtk::prelude::GtkWindowExt::focus(win).filter(is_text)) {
            back_soon(&w, &s);
        }
        hear_text(win, &s, &run);
        let again = back_in_another_size(&mut s.borrow_mut());
        if again && !run.replace(true) {
            follow(win, s.clone(), run.clone(), true);
        }
    });
    win.connect_realize(move |w| {
        let Some(s) = w.surface() else { return };
        let (win, state, before, running) = (w.downgrade(), state.clone(), Cell::new((0, 0)), running.clone());
        // Each frame begins with this. Only what happens in the frame of the turn, or after it, comes from turning.
        let s2 = state.clone();
        s.frame_clock().connect_before_paint(move |_| {
            let mut s = s2.borrow_mut();
            s.choosing = false;
            let now = s.now.upgrade().map(|field| Kept { cursor: cursor(&field), field });
            // (Selected by the turn, not by you: what was known before that still counts.)
            if !(s.turning && now.as_ref().is_some_and(|k| all_instead(&s, &k.field).is_some())) {
                s.before = now;
            }
            if !s.turning {
                s.kept = None;
            }
        });
        s.connect_layout(move |_, width, height| {
            let (w0, h0) = before.replace((width, height));
            state.borrow_mut().size = (width, height);
            // Only lower or turned: a window that gets higher hides nothing.
            if w0 == 0 || (width == w0 && height >= h0) {
                return;
            }
            let Some(w) = win.upgrade() else { return };
            state.borrow_mut().turns += 1;
            if width != w0 {
                if !std::mem::replace(&mut state.borrow_mut().turning, true) {
                    let mut fields = vec![];
                    shown_fields(&w, w.upcast_ref(), &mut fields);
                    state.borrow_mut().fields = fields;
                }
                back_soon(&win, &state);
            }
            if !running.replace(true) {
                follow(&w, state.clone(), running.clone(), false);
            }
        });
    });
}

/// A phone on its side, with the keyboard (about 154 to 200) or without (355).
const ON_ITS_SIDE: i32 = 400;

/// After each change of the text in the field with the cursor, on a phone on its side: is it still in sight once the page is
/// still?
fn hear_text(win: &adw::ApplicationWindow, state: &Rc<RefCell<State>>, running: &Rc<Cell<bool>>) {
    let (old, now) = {
        let mut s = state.borrow_mut();
        (s.text.take(), s.now.upgrade())
    };
    if let Some((o, id)) = old {
        if let Some(o) = o.upgrade() {
            o.disconnect(id);
        }
    }
    let Some(field) = now else { return };
    let (w, s, run) = (win.downgrade(), Rc::downgrade(state), running.clone());
    let changed = move || {
        let (Some(w), Some(s)) = (w.upgrade(), s.upgrade()) else { return };
        let low = (1..ON_ITS_SIDE).contains(&s.borrow().size.1);
        if low && !run.replace(true) {
            follow(&w, s, run.clone(), true);
        }
    };
    let (on, id): (glib::Object, _) = match field.downcast::<gtk::TextView>() {
        Ok(t) => {
            let b = t.buffer();
            let id = b.connect_changed(move |_| changed());
            (b.upcast(), id)
        }
        Err(f) => {
            let Ok(t) = f.downcast::<gtk::Text>() else { return };
            let id = t.connect_changed(move |_| changed());
            (t.upcast(), id)
        }
    };
    state.borrow_mut().text = Some((on.downgrade(), id));
}

fn is_letter(k: &gtk::gdk::KeyEvent) -> bool {
    let held = gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::ALT_MASK;
    !k.modifier_state().intersects(held) && k.keyval().to_unicode().is_some_and(|c| !c.is_control())
}

/// Whether the cursor has to go back.
fn focus_moved(s: &mut State, to: Option<gtk::Widget>) -> bool {
    s.moves += 1;
    let old = s.now.upgrade();
    if let Some(o) = old.as_ref().filter(|o| to.as_ref() != Some(o)) {
        s.left.retain(|(f, _)| f.upgrade().is_some_and(|f| f != *o));
        s.left.truncate(3);
        s.left.insert(0, (o.downgrade(), s.size));
    }
    s.now.set(to.as_ref());
    // From a field that is still shown straight to one that wasn't there before the turn: a search or page the app opens. (One
    // that was there is a page's jump to its first field.)
    let new = |t: &gtk::Widget| !s.fields.iter().any(|f| f.upgrade().as_ref() == Some(t));
    let own = s.turning && s.kept.is_none() && to.as_ref().is_some_and(new) && old.as_ref().is_some_and(|o| o.is_mapped());
    if s.choosing || own {
        s.kept = None;
        s.before = to.map(|field| Kept { cursor: cursor(&field), field });
        return false;
    }
    // (Not a field that only has it in passing.)
    let yours = |o: &gtk::Widget| s.kept.as_ref().or(s.before.as_ref()).is_some_and(|k| k.field == *o);
    if let Some(field) = old.filter(|o| to.as_ref() != Some(o) && yours(o)) {
        let now = all_instead(s, &field).or_else(|| cursor(&field));
        match s.kept.as_mut() {
            None => s.kept = Some(Kept { field, cursor: now }),
            Some(k) => k.cursor = now,
        }
    }
    s.turning && s.kept.is_some()
}

/// The cursor is back in a field, and the window has another size than when it left. (While turning, that is looked after.)
fn back_in_another_size(s: &mut State) -> bool {
    let (now, size, turning) = (s.now.upgrade(), s.size, s.turning);
    let known = s.left.iter().position(|(f, _)| now.is_some() && f.upgrade() == now);
    known.is_some_and(|at| s.left.remove(at).1 != size && !turning)
}

/// While a page or question changes its shape, GTK can select the whole text in the field: the next letter would replace it.
/// Then: where the cursor was before.
fn all_instead(s: &State, f: &gtk::Widget) -> Option<(i32, i32, i32)> {
    let (now, was) = (cursor(f)?, s.before.as_ref().filter(|b| b.field == *f)?.cursor?);
    (now.0 == was.0 && now != was && (now.1 - now.2).abs() == now.0).then_some(was)
}

/// Before the next key is handled, and outside of what moved the cursor.
fn back_soon(win: &glib::WeakRef<adw::ApplicationWindow>, state: &Rc<RefCell<State>>) {
    if std::mem::replace(&mut state.borrow_mut().waiting, true) {
        return;
    }
    let (win, state) = (win.clone(), state.clone());
    glib::idle_add_local_full(glib::Priority::HIGH, move || {
        state.borrow_mut().waiting = false;
        if let Some(w) = win.upgrade() {
            give_back(&w, &state);
            not_all(&w, &state);
        }
        glib::ControlFlow::Break
    });
}

fn is_text(w: &gtk::Widget) -> bool {
    w.is::<gtk::Text>() || w.is::<gtk::TextView>()
}

/// Length of the text, cursor, other end of the selection. (A TextView keeps its own.)
fn cursor(f: &gtk::Widget) -> Option<(i32, i32, i32)> {
    let t = f.downcast_ref::<gtk::Text>()?;
    let at = t.position();
    let other = t.selection_bounds().map_or(at, |(a, b)| if a == at { b } else { a });
    Some((i32::from(t.text_length()), at, other))
}

/// The cursor back into the field that lost it by turning, where it stood. Not on a page that isn't shown (any more), and not
/// behind an open question; in the question itself it does.
fn give_back(w: &adw::ApplicationWindow, state: &RefCell<State>) {
    let found = {
        let mut s = state.borrow_mut();
        let reached = |f: &gtk::Widget| is_here(w, f) && w.visible_dialog().is_none_or(|d| f.is_ancestor(&d));
        // (If the page insists on another field, it gets its way.)
        if !s.turning || s.times >= 20 || !s.kept.as_ref().is_some_and(|k| reached(&k.field)) {
            return;
        }
        s.times += 1;
        s.kept.take()
    };
    let Some(Kept { field: f, cursor }) = found else { return };
    if gtk::prelude::GtkWindowExt::focus(w).as_ref() != Some(&f) {
        match f.downcast_ref::<gtk::Text>() {
            Some(t) => t.grab_focus_without_selecting(),
            None => f.grab_focus(),
        };
        if gtk::prelude::GtkWindowExt::focus(w).as_ref() != Some(&f) {
            // Not yet: until then your letters go nowhere, rather than into another field.
            gtk::prelude::GtkWindowExt::set_focus(w, None::<&gtk::Widget>);
            state.borrow_mut().kept = Some(Kept { field: f, cursor });
            return;
        }
    }
    if let (Some(t), Some((length, at, other))) = (f.downcast_ref::<gtk::Text>(), cursor) {
        if i32::from(t.text_length()) == length {
            t.select_region(other, at);
        }
    }
    let mut s = state.borrow_mut();
    // (Going back, the cursor left the wrong field.)
    s.kept = None;
    s.before = Some(Kept { field: f, cursor });
}

/// The same, when the field kept the cursor.
fn not_all(w: &adw::ApplicationWindow, state: &RefCell<State>) {
    let Some(f) = gtk::prelude::GtkWindowExt::focus(w) else { return };
    let was = Some(state.borrow()).filter(|s| s.turning).and_then(|s| all_instead(&s, &f));
    if let (Some(t), Some((_, at, other))) = (f.downcast_ref::<gtk::Text>(), was) {
        t.select_region(other, at);
    }
}

/// All text fields in `up` on pages that are shown.
fn shown_fields(win: &adw::ApplicationWindow, up: &gtk::Widget, out: &mut Vec<glib::WeakRef<gtk::Widget>>) {
    if is_text(up) && is_here(win, up) {
        out.push(up.downgrade());
    }
    let mut child = up.first_child();
    while let Some(c) = child {
        shown_fields(win, &c, out);
        child = c.next_sibling();
    }
}

/// On the page that is shown. It need not be drawn already: a page that takes its other shape isn't for a frame or two.
fn is_here(win: &adw::ApplicationWindow, f: &gtk::Widget) -> bool {
    let mut up = Some(f.clone());
    while let Some(w) = up {
        // (A page that is just leaving is still drawn.)
        let gone = match w.parent() {
            Some(p) if p.is::<gtk::Stack>() => p.downcast_ref::<gtk::Stack>().and_then(|s| s.visible_child()).is_some_and(|c| c != w),
            Some(p) if p.is::<adw::NavigationView>() => {
                w.is::<adw::NavigationPage>() && p.downcast_ref::<adw::NavigationView>().and_then(|n| n.visible_page()).is_some_and(|c| c != w)
            }
            _ => false,
        };
        // (While a window changes its shape, it hides all it holds.)
        let hidden = !w.is_child_visible() && !w.parent().is_some_and(|p| p.is::<adw::BreakpointBin>());
        if gone || hidden {
            return false;
        }
        up = w.parent();
    }
    f.root().is_some_and(|r| r == *win.upcast_ref::<gtk::Root>()) && f.is_visible() && f.is_sensitive()
}

/// The window has another size: waits until everything on the page has its own and nothing moves, which can take some frames,
/// then puts the field back in sight, once. When your finger or the wheel scrolls it further away meanwhile, nothing is done.
fn follow(w: &adw::ApplicationWindow, state: Rc<RefCell<State>>, running: Rc<Cell<bool>>, again: bool) {
    let (quiet, frames, sizes, far) = (Cell::new(0), Cell::new(0), RefCell::new(vec![]), Cell::new(0.));
    let (moves, turns) = (Cell::new(state.borrow().moves), Cell::new(state.borrow().turns));
    // (Since when, how often the cursor had moved then, and whether your finger or the wheel has scrolled since.)
    let (start, first, yours) = (Cell::new(Instant::now()), Cell::new(moves.get()), Cell::new(false));
    w.add_tick_callback(move |w, _| {
        let turned = state.borrow().turns;
        if turns.replace(turned) != turned {
            // Turned once more meanwhile: from the beginning.
            (frames.set(0), quiet.set(0), yours.set(false));
            (start.set(Instant::now()), first.set(state.borrow().moves));
            state.borrow_mut().times = 0;
        }
        frames.set(frames.get() + 1);
        // (If it couldn't go back at once.)
        give_back(w, &state);
        not_all(w, &state);
        // (In a question calm.rs scrolls, unless it was hidden when the size changed.)
        let steps = if !again && w.visible_dialog().is_some() { vec![] } else { steps(w) };
        let now: Vec<_> = steps.iter().map(|s| (s.page.page_size(), s.page.upper())).collect();
        let away: f64 = steps.iter().map(|s| s.by.abs()).sum();
        let (moved, hand) = {
            let s = state.borrow();
            let hand = s.hand.is_some_and(|h| h > start.get() || (s.moves == first.get() && h.elapsed() < Duration::from_secs(3)));
            (moves.replace(s.moves) != s.moves, hand)
        };
        let same = sizes.replace(now) == *sizes.borrow() && !moved;
        // (GTK scrolls too, when a field gets the cursor.)
        let change = away - far.replace(away);
        yours.set(yours.get() || (same && change > 1. && hand));
        quiet.set(if same && change.abs() < 0.5 { quiet.get() + 1 } else { 0 });
        if quiet.get() == STILL && !yours.get() {
            for s in &steps {
                s.page.set_value(s.page.value() + s.by);
            }
        }
        if quiet.get() < OVER && frames.get() <= LAST {
            return glib::ControlFlow::Continue;
        }
        running.set(false);
        at_rest(w, &state, &running, again);
        glib::ControlFlow::Break
    });
}

/// A page changes its shape once the app has nothing more urgent to do. On a busy phone that can be later than any number of
/// frames, and these frames hold it up. So it's over only when all that waited has been done.
fn at_rest(w: &adw::ApplicationWindow, state: &Rc<RefCell<State>>, running: &Rc<Cell<bool>>, again: bool) {
    let (turns, moves) = Some(state.borrow()).map(|s| (s.turns, s.moves)).unwrap_or_default();
    let (w, state, running, done) = (w.downgrade(), state.clone(), running.clone(), Rc::new(Cell::new(false)));
    let end = move || {
        // (Turned again: that has its own end.)
        if done.replace(true) || state.borrow().turns != turns {
            return;
        }
        if state.borrow().moves != moves {
            // The cursor went only now.
            if let (Some(w), false) = (w.upgrade(), running.replace(true)) {
                follow(&w, state.clone(), running.clone(), again);
            }
            return;
        }
        let mut s = state.borrow_mut();
        (s.turning, s.times, s.kept) = (false, 0, None);
    };
    let last = end.clone();
    glib::idle_add_local_full(glib::Priority::LOW, move || {
        end();
        glib::ControlFlow::Break
    });
    glib::timeout_add_local_once(AT_LAST, last);
}

/// One of the scrolled windows the field is in, and how far it must scroll.
struct Step {
    page: gtk::Adjustment,
    by: f64,
}

/// From the innermost scrolled window to the outermost, never sideways. All zero when the field is in sight, or when no text
/// field of the window itself has the cursor.
fn steps(w: &adw::ApplicationWindow) -> Vec<Step> {
    let mut out = vec![];
    let Some(f) = gtk::prelude::GtkWindowExt::focus(w).filter(|f| is_text(f) && f.is_mapped()) else { return out };
    // What must be seen, and what better comes along if there is room: the whole field, its row with the title.
    let mut least = (f.clone(), 0., f64::from(f.height()));
    if let Some(t) = f.downcast_ref::<gtk::TextView>() {
        let line = t.cursor_locations(None).0;
        let y = t.buffer_to_window_coords(gtk::TextWindowType::Widget, line.x(), line.y()).1;
        least = (f.clone(), f64::from(y), f64::from(line.height()));
    }
    let row = f.ancestor(gtk::ListBoxRow::static_type()).or_else(|| f.parent().filter(|p| p.is::<gtk::Editable>()));
    let (mut moved, mut inner, mut up) = (0., None::<gtk::Widget>, Some(f.clone()));
    while let Some(sc) = up.as_ref().and_then(|w| w.ancestor(gtk::ScrolledWindow::static_type())).and_downcast::<gtk::ScrolledWindow>() {
        up = sc.parent();
        let page = sc.vadjustment();
        let room = page.page_size();
        if can_scroll(&page) {
            let (from, to) = in_window(w, &sc, room);
            // (Where it will be once the scrolled windows inside this one have moved.)
            let at = |w: &gtk::Widget, y: f64| w.compute_point(&sc, &graphene::Point::new(0., y as f32)).map(|p| f64::from(p.y()) - moved);
            let Some(top) = at(&least.0, least.1) else { break };
            let bottom = top + least.2;
            let covered = moved == 0. && covered(w, &least.0, least.1, least.2);
            let seen = top >= from - 1. && bottom <= to + 1. && !covered;
            let by = if seen {
                0.
            } else {
                let below = if covered || to - from > 3. * BAR { BAR.min((to - from) / 3.) } else { 8. };
                let whole = [row.as_ref(), inner.as_ref(), Some(&f)].into_iter().flatten().filter(|x| x.is_ancestor(&sc));
                let fits = whole.filter_map(|x| Some((at(x, 0.)?, f64::from(x.height())))).find(|(_, h)| h + 8. + below <= to - from);
                let (y, h) = fits.unwrap_or((top, least.2));
                let y0 = y - from - 8.;
                if y0 < 0. {
                    y0
                } else {
                    (y + h + below - to).clamp(0., y0)
                }
            };
            let to = (page.value() + by).clamp(page.lower(), page.upper() - room);
            moved += to - page.value();
            out.push(Step { by: to - page.value(), page });
        }
        inner = Some(sc.upcast());
    }
    out
}

fn can_scroll(page: &gtk::Adjustment) -> bool {
    page.upper() - page.lower() > page.page_size() + 1.
}

/// From where to where a scrolled window can be seen. In a very low window its page can ask for more height than there is, and
/// its lower end then lies below the window's edge. (One inside another is brought into the window by the outer one.)
fn in_window(w: &adw::ApplicationWindow, sc: &gtk::ScrolledWindow, room: f64) -> (f64, f64) {
    let mut up = sc.parent();
    while let Some(outer) = up.and_then(|p| p.ancestor(gtk::ScrolledWindow::static_type())).and_downcast::<gtk::ScrolledWindow>() {
        if can_scroll(&outer.vadjustment()) {
            return (0., room);
        }
        up = outer.parent();
    }
    let Some(y) = sc.compute_point(w, &graphene::Point::zero()).map(|p| f64::from(p.y())) else { return (0., room) };
    let (from, to) = ((-y).max(0.), (f64::from(w.height()) - y).min(room));
    if from < to { (from, to) } else { (0., room) }
}

/// Something floating lies over it: the tab bar.
fn covered(w: &adw::ApplicationWindow, f: &gtk::Widget, y: f64, height: f64) -> bool {
    let width = f64::from(f.width());
    [8., width / 2.].into_iter().any(|x| {
        let Some(p) = f.compute_point(w, &graphene::Point::new(x as f32, (y + height / 2.) as f32)) else { return false };
        w.pick(f64::from(p.x()), f64::from(p.y()), gtk::PickFlags::INSENSITIVE).is_some_and(|on| on != *f && !on.is_ancestor(f) && !f.is_ancestor(&on))
    })
}
