// SPDX-License-Identifier: GPL-3.0-only
//! Test builds only (`testhooks` feature): long runs and large text.
//!
//! - `<APP>_TEST_SOAK=<secs>`: every <secs> seconds, back to the first screen (dialogs closed,
//!   pages popped) and on to the next of the app's steps, round and round, to watch memory, file
//!   descriptors and threads over a long run. One `TEST soak` line per step. `<APP>_TEST_SOAK_ONLY=a,b`:
//!   only those steps.
//! - `<APP>_TEST_FONT=1.25` (or `CTRL_FONT_SCALE=1.25`): text as large as GNOME's text scaling 1.25 (gtk-xft-dpi on the app's
//!   own GtkSettings, which wins over the portal's value).
//! - With either: 2 s after each step, `TEST overflow` lines name what sticks out of the window
//!   (wider than it or past its edges, outside sideways scrollers and carousels).

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::translate::IntoGlib;

/// A named step: opens one screen or does one thing.
pub type Step = (&'static str, Rc<dyn Fn()>);

/// Applies `<APP>_TEST_FONT` (call after GTK is up, before the window shows).
pub fn font(var: &str) {
    let Some(scale) = std::env::var(var).or_else(|_| std::env::var("CTRL_FONT_SCALE")).ok().and_then(|v| v.parse::<f64>().ok()) else { return };
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_xft_dpi((96.0 * 1024.0 * scale).round() as i32);
        eprintln!("TEST font: scale {scale} (gtk-xft-dpi {})", s.gtk_xft_dpi());
    }
}

/// Starts `<APP>_TEST_SOAK` (and the overflow check of `<APP>_TEST_FONT`) for `win`.
pub fn start(win: &impl IsA<gtk::Window>, soak_var: &str, font_var: &str, steps: Vec<Step>) {
    let win: gtk::Window = win.as_ref().clone();
    let check = std::env::var(font_var).is_ok() || std::env::var("CTRL_FONT_SCALE").is_ok();
    let Some(period) = std::env::var(soak_var).ok().and_then(|v| v.parse::<u32>().ok()).filter(|p| *p > 0) else {
        if check {
            // One check of the first screen.
            let w = win.downgrade();
            gtk::glib::timeout_add_seconds_local_once(4, move || {
                if let Some(w) = w.upgrade() {
                    overflow(&w, "start");
                }
            });
        }
        return;
    };
    // Built in, for comparison: a plain page with 60 rows of text pushed (only with _ONLY=blank).
    let mut steps = steps;
    let w = win.downgrade();
    steps.push(("blank", std::rc::Rc::new(move || {
        let Some(win) = w.upgrade() else { return };
        let mut navs = vec![];
        find_navs(win.upcast_ref(), &mut navs);
        if let Some(nv) = navs.first() {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
            for i in 0..60 {
                b.append(&gtk::Label::new(Some(&format!("Row {i} with some text to lay out"))));
            }
            let sw = gtk::ScrolledWindow::builder().child(&b).build();
            nv.push(&adw::NavigationPage::builder().title("Blank").child(&adw::ToolbarView::builder().content(&sw).build()).build());
        }
    })));
    // <APP>_TEST_SOAK_ONLY=a,b: only these steps (to find which one grows).
    let only = std::env::var(format!("{soak_var}_ONLY")).ok();
    let steps: Vec<Step> = steps.into_iter().filter(|(n, _)| (*n != "blank" || only.is_some()) && only.as_deref().is_none_or(|o| o.split(',').any(|x| x == *n))).collect();
    thread_local! {
        static STARTED: Cell<bool> = const { Cell::new(false) };
    }
    if steps.is_empty() || STARTED.with(|s| s.replace(true)) {
        return;
    }
    let n = Rc::new(Cell::new(0usize));
    let w = win.downgrade();
    let steps = Rc::new(steps);
    gtk::glib::timeout_add_seconds_local(period, move || {
        let Some(win) = w.upgrade() else { return gtk::glib::ControlFlow::Break };
        let i = n.get();
        n.set(i + 1);
        home(&win);
        let (name, f) = &steps[i % steps.len()];
        eprintln!("TEST soak: step {i} {name}");
        // With GOBJECT_DEBUG=instance-count: how many of these exist (a climbing count is a leak).
        if std::env::var("GOBJECT_DEBUG").is_ok_and(|v| v.contains("instance-count")) {
            let counts: Vec<String> = ["GtkLabel", "GtkBox", "GtkButton", "GtkImage", "AdwNavigationPage", "GdkMemoryTexture", "GdkGLTexture", "GtkListItem", "GtkGestureClick", "GSource", "GTask", "GtkCssNode"]
                .iter()
                .filter_map(|t| gtk::glib::Type::from_name(*t).map(|ty| format!("{t}={}", unsafe { gtk::glib::gobject_ffi::g_type_get_instance_count(ty.into_glib()) })))
                .collect();
            eprintln!("TEST count: {}", counts.join(" "));
        }
        f();
        if check {
            let (w2, name) = (win.downgrade(), *name);
            gtk::glib::timeout_add_seconds_local_once(2, move || {
                if let Some(w) = w2.upgrade() {
                    overflow(&w, name);
                }
            });
        }
        gtk::glib::ControlFlow::Continue
    });
}

/// Back to the first screen: other windows and dialogs closed, navigation popped to its root.
pub fn home(win: &gtk::Window) {
    for t in gtk::Window::list_toplevels() {
        if let Ok(t) = t.downcast::<gtk::Window>() {
            if &t != win && t.is_visible() {
                t.close();
            }
        }
    }
    if let Some(d) = win.downcast_ref::<adw::ApplicationWindow>().and_then(|a| a.visible_dialog()) {
        d.force_close();
    }
    let mut navs = vec![];
    find_navs(win.upcast_ref(), &mut navs);
    for nv in navs {
        if let Some(first) = nv.navigation_stack().item(0).and_then(|p| p.downcast::<adw::NavigationPage>().ok()) {
            if nv.visible_page().as_ref() != Some(&first) {
                nv.pop_to_page(&first);
            }
        }
    }
}

fn find_navs(w: &gtk::Widget, out: &mut Vec<adw::NavigationView>) {
    if let Some(nv) = w.downcast_ref::<adw::NavigationView>() {
        if nv.is_mapped() {
            out.push(nv.clone());
        }
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        find_navs(&ch, out);
        c = ch.next_sibling();
    }
}

/// Reports what sticks out of the window.
pub fn overflow(win: &gtk::Window, step: &str) {
    let ww = win.width() as f32;
    if let Some(c) = win.child() {
        let (min, _, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
        if min as f32 > ww + 0.5 {
            eprintln!("TEST overflow: {step}: content needs {min} px, window {ww}");
        }
    }
    let mut found = 0;
    walk(win.upcast_ref(), win.upcast_ref(), ww, step, &mut found);
    // What makes it too wide: the innermost widgets that need more than the screen's width.
    let mut causes = vec![];
    cause(win.upcast_ref(), 372, &mut causes);
    // Where a child got more width than its parent (the parent can't fit it).
    let mut wider = vec![];
    wider_than_parent(win.upcast_ref(), &mut wider);
    for (w, p) in wider.iter().take(6) {
        let (min, nat, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
        eprintln!("TEST overflow-wider: {step}: {} .{} w={} (min {min}, natural {nat}) in {} .{} w={}", w.type_().name(), w.css_classes().iter().map(|c| c.as_str()).collect::<Vec<_>>().join("."), w.width(), p.type_().name(), p.css_classes().iter().map(|c| c.as_str()).collect::<Vec<_>>().join("."), p.width());
    }
    for (w, min) in causes.iter().take(6) {
        let text = w.downcast_ref::<gtk::Label>().map(|l| l.text().to_string()).unwrap_or_default();
        // A row's parts together (their own minimum widths, and labels' text).
        let mut parts = vec![];
        let mut c = w.first_child();
        while let Some(ch) = c {
            if ch.is_visible() {
                let (m, _, _, _) = ch.measure(gtk::Orientation::Horizontal, -1);
                let mut l = ch.downcast_ref::<gtk::Label>().map(|l| l.text().to_string());
                if l.is_none() {
                    let mut d = ch.first_child();
                    while let Some(x) = d {
                        if let Some(lb) = x.downcast_ref::<gtk::Label>() {
                            l = Some(lb.text().to_string());
                            break;
                        }
                        d = x.next_sibling();
                    }
                }
                parts.push(format!("{}.{}={m}{}", ch.type_().name(), ch.css_classes().first().map(|c| c.to_string()).unwrap_or_default(), l.map(|l| format!("{:?}", l.chars().take(30).collect::<String>())).unwrap_or_default()));
            }
            c = ch.next_sibling();
        }
        eprintln!("TEST overflow-cause: {step}: {} .{} needs {min} {text:?} [{}]", w.type_().name(), w.css_classes().iter().map(|c| c.as_str()).collect::<Vec<_>>().join("."), parts.join(", "));
    }
    eprintln!("TEST overflow: {step}: window {ww}x{}, {found} found", win.height());
}

fn walk(w: &gtk::Widget, root: &gtk::Widget, ww: f32, step: &str, found: &mut u32) {
    if !w.is_mapped() || w.is::<gtk::Popover>() || w.is::<adw::Carousel>() {
        return;
    }
    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
        if sw.hscrollbar_policy() != gtk::PolicyType::Never {
            return;
        }
    }
    if w != root && w.width() > 0 {
        if let Some(b) = w.compute_bounds(root) {
            if b.x() < -0.5 || b.x() + b.width() > ww + 0.5 {
                *found += 1;
                if *found <= 12 {
                    let text = w.downcast_ref::<gtk::Label>().map(|l| l.text().to_string()).unwrap_or_default();
                    eprintln!("TEST overflow: {step}: {} .{} x={:.0} w={:.0} {text:?}", w.type_().name(), w.css_classes().iter().map(|c| c.as_str()).collect::<Vec<_>>().join("."), b.x(), b.width());
                }
                // Its children stick out with it.
                return;
            }
        }
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        walk(&ch, root, ww, step, found);
        c = ch.next_sibling();
    }
}

fn cause(w: &gtk::Widget, limit: i32, out: &mut Vec<(gtk::Widget, i32)>) -> bool {
    if !w.is_visible() || w.is::<gtk::Popover>() || w.is::<adw::Carousel>() {
        return false;
    }
    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
        if sw.hscrollbar_policy() != gtk::PolicyType::Never {
            return false;
        }
    }
    // Needs more than the screen's width.
    let (min, _, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
    let size = min;
    let mut any = false;
    let mut c = w.first_child();
    while let Some(ch) = c {
        any |= cause(&ch, limit, out);
        c = ch.next_sibling();
    }
    let over = size > limit;
    if over && !any {
        out.push((w.clone(), size));
    }
    over || any
}

fn wider_than_parent(w: &gtk::Widget, out: &mut Vec<(gtk::Widget, gtk::Widget)>) {
    if !w.is_mapped() || w.is::<gtk::Popover>() || w.is::<adw::Carousel>() || w.is::<gtk::Viewport>() {
        return;
    }
    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
        if sw.hscrollbar_policy() != gtk::PolicyType::Never {
            return;
        }
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        if ch.is_mapped() && ch.width() > w.width() + 1 && !ch.is::<gtk::Popover>() {
            out.push((ch.clone(), w.clone()));
        }
        wider_than_parent(&ch, out);
        c = ch.next_sibling();
    }
}
