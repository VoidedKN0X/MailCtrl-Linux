// SPDX-License-Identifier: GPL-3.0-only
//! Frees closed screens. GTK 4 never destroys a widget while something still holds it, and a
//! closure on a page's button that holds the page (or anything on it) is such a hold: every closed
//! screen used to stay in memory with everything it showed (measured: 2-10 MB per screen opened,
//! growing for as long as the app ran). Once a popped page has left the navigation view (after its
//! transition), or a closed dialog has left the window, the signal handlers on its widgets, their
//! event controllers, scroll adjustments and list factories are dropped, which breaks those cycles;
//! nothing on it is shown or used again. Rows and content an app removes to build anew go the same
//! way ([removed]). Identical in every Ctrl app (v2: rows' activatable widgets, see README).

use adw::prelude::*;
use gtk::glib;

/// Releases the pages popped from `nav` and the dialogs closed on `win`.
/// Also: a pushed page doesn't take the focus (AdwNavigationView focuses its first text field or
/// selectable label, which pops up the on-screen keyboard), and labels don't select on focus.
pub fn watch(win: &adw::ApplicationWindow, nav: &adw::NavigationView) {
    nav.connect_popped(|_, page| later(page.clone().upcast(), 0));
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_label_select_on_focus(false);
    }
    let w = win.downgrade();
    // (At once, not from an idle: on a busy phone that came after the page had given its own search field the cursor.)
    nav.connect_pushed(move |_| {
        if let Some(w) = w.upgrade() {
            gtk::prelude::GtkWindowExt::set_focus(&w, gtk::Widget::NONE);
        }
    });
    let last: std::rc::Rc<glib::WeakRef<adw::Dialog>> = Default::default();
    win.connect_visible_dialog_notify(move |w| {
        let now = w.visible_dialog();
        if let Some(old) = last.upgrade() {
            if now.as_ref() != Some(&old) {
                later(old.upcast(), 0);
            }
        }
        last.set(now.as_ref());
    });
}

/// For widgets an app removes to build anew (list rows, a screen's rebuilt content): released once
/// they're still out of the window a moment later (not put back).
#[allow(dead_code)]
pub fn removed(w: &impl IsA<gtk::Widget>) {
    later(w.as_ref().clone(), 0);
}

/// Once `w` is out of the window (a page's or dialog's closing transition is over).
fn later(w: gtk::Widget, tries: u32) {
    glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
        if w.parent().is_some() || w.is_mapped() {
            // Still shown (pushed again, or a slow transition): look again a little later.
            if tries < 8 {
                later(w, tries + 1);
            }
            return;
        }
        // Test builds: CTRL_TEST_RELEASE=0 keeps the handlers (to compare).
        if !(cfg!(feature = "testhooks") && std::env::var("CTRL_TEST_RELEASE").is_ok_and(|v| v == "0")) {
            release(&w);
        }
        // Test builds: whether it really went (TEST release lines).
        #[cfg(feature = "testhooks")]
        if std::env::var_os("CTRL_TEST_RELEASE").is_some() {
            let (name, weak) = (w.type_().name(), w.downgrade());
            let mut all = vec![];
            fn collect(w: &gtk::Widget, out: &mut Vec<glib::WeakRef<gtk::Widget>>) {
                out.push(w.downgrade());
                let mut c = w.first_child();
                while let Some(ch) = c {
                    collect(&ch, out);
                    c = ch.next_sibling();
                }
            }
            collect(&w, &mut all);
            let refs = w.ref_count();
            drop(w);
            glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
                let alive = weak.upgrade().map(|w| w.ref_count() - 1);
                let left: Vec<gtk::Widget> = all.iter().filter_map(|w| w.upgrade()).collect();
                let mut types: std::collections::BTreeMap<String, usize> = Default::default();
                for w in &left {
                    *types.entry(format!("{}(refs {})", w.type_().name(), w.ref_count() - 1)).or_default() += 1;
                }
                eprintln!("TEST release: {name} (refs {}) {}; {} of {} widgets left: {types:?}", refs - 1, alive.map_or("freed".to_string(), |r| format!("STILL ALIVE, refs {r}")), left.len(), all.len());
            });
        }
    });
}

fn drop_handlers(o: &impl IsA<glib::Object>) {
    #[cfg(feature = "testhooks")]
    if std::env::var("CTRL_TEST_RELEASE").is_ok_and(|v| v == "2") {
        eprintln!("TEST dropped {:p} {}", o.as_ref().as_ptr(), o.as_ref().type_().name());
    }
    // SAFETY: a live GObject; dropping its handlers frees their closures (what GObject's own dispose does).
    unsafe { glib::gobject_ffi::g_signal_handlers_destroy(o.as_ref().as_ptr()) };
}

/// Drops the signal handlers of `w` and everything in it.
pub fn release(w: &gtk::Widget) {
    let mut c = w.first_child();
    while let Some(ch) = c {
        c = ch.next_sibling();
        release(&ch);
    }
    let ctl = w.observe_controllers();
    for i in 0..ctl.n_items() {
        if let Some(o) = ctl.item(i) {
            drop_handlers(&o);
        }
    }
    if let Some(s) = w.dynamic_cast_ref::<gtk::Scrollable>() {
        for a in [s.hadjustment(), s.vadjustment()].into_iter().flatten() {
            drop_handlers(&a);
        }
    }
    let factory = if let Some(l) = w.downcast_ref::<gtk::ListView>() {
        l.factory()
    } else if let Some(g) = w.downcast_ref::<gtk::GridView>() {
        g.factory()
    } else {
        None
    };
    if let Some(f) = factory {
        drop_handlers(&f);
    }
    // A row's activatable widget (a switch or check an AdwActionRow toggles; AdwSwitchRow's own):
    // the row watches it by handler id and disconnects those itself when it goes, which logged a
    // GLib-CRITICAL once they had been dropped here. The row lets go of it first (that disconnects
    // them cleanly), then the widget's own handlers go like any other's.
    if let Some(row) = w.ancestor(adw::ActionRow::static_type()).and_downcast::<adw::ActionRow>() {
        if row.activatable_widget().as_ref() == Some(w) {
            row.set_activatable_widget(gtk::Widget::NONE);
        }
    }
    // What the app ties to the screen's end (tie, on_close) goes first.
    w.emit_by_name::<()>("destroy", &[]);
    // Containers GTK and libadwaita watch by handler id (they disconnect those themselves when
    // they go, and complain when one is missing) keep theirs; what apps tie to them went above.
    if !(w.is::<gtk::Box>() || w.is::<adw::PreferencesGroup>() || w.is::<gtk::Text>()) {
        drop_handlers(w);
    }
}

/// Runs `f` once `owner` goes or its screen is closed: for breaking a screen's own Rc cycles (a
/// render closure that calls itself again through a RefCell holds itself and every widget it uses).
#[allow(dead_code)]
pub fn on_close(owner: &impl IsA<gtk::Widget>, f: impl Fn() + 'static) {
    owner.as_ref().connect_destroy(move |_| f());
}

/// For watcher lists (settings, saved items, …): `owner` keeps `f` (it goes with the owner's screen,
/// including when [release] drops the screen's handlers), the list keeps only the returned weak
/// reference. A list holding `f` itself would keep everything `f` captured, often the owner's whole
/// screen, for as long as the app runs.
#[allow(dead_code)]
pub fn tie<T: ?Sized + 'static>(owner: &impl IsA<gtk::Widget>, f: std::rc::Rc<T>) -> std::rc::Weak<T> {
    let weak = std::rc::Rc::downgrade(&f);
    let keep = std::cell::RefCell::new(Some(f));
    owner.as_ref().connect_destroy(move |_| {
        keep.take();
    });
    weak
}
