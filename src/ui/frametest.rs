// SPDX-License-Identifier: GPL-3.0-only
//! Test instances only: scrolls the first scrollable list under `root` for 4 s, one step a frame (as
//! a fling does), and prints the frame times, to measure what the blur behind the floating bars
//! (blurbar.rs) costs. Compare with `CTRL_BLUR=0` and different `CTRL_BLUR_RADIUS` values.

use adw::prelude::*;

/// After `secs` seconds, scrolls and prints "TEST frames: …" on stderr.
pub fn schedule(root: &impl IsA<gtk::Widget>, secs: u32) {
    let root = root.as_ref().downgrade();
    gtk::glib::timeout_add_seconds_local_once(secs, move || {
        if let Some(r) = root.upgrade() {
            run(&r);
        }
    });
}

fn find(w: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
        let a = sw.vadjustment();
        if sw.is_mapped() && a.upper() > a.page_size() + 10.0 {
            return Some(sw.clone());
        }
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        if ch.is_mapped() {
            if let Some(s) = find(&ch) {
                return Some(s);
            }
        }
        c = ch.next_sibling();
    }
    None
}

fn run(root: &gtk::Widget) {
    let Some(sw) = find(root) else {
        eprintln!("TEST frames: no list to scroll");
        return;
    };
    let Some(clock) = sw.frame_clock() else { return };
    let times = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i64>::new()));
    let start = clock.frame_time();
    let t2 = times.clone();
    let handler = clock.connect_after_paint(move |c| t2.borrow_mut().push(c.frame_time()));
    let handler = std::rc::Rc::new(std::cell::RefCell::new(Some(handler)));
    let c2 = clock.clone();
    sw.add_tick_callback(move |sw, c| {
        let a = sw.vadjustment();
        let elapsed = (c.frame_time() - start) as f64 / 1_000_000.0;
        // Down and back up at about 1500 px/s (a brisk fling).
        let span = (a.upper() - a.page_size()).max(1.0);
        let pos = (elapsed * 1500.0) % (2.0 * span);
        a.set_value(if pos > span { 2.0 * span - pos } else { pos });
        if elapsed < 4.0 {
            return gtk::glib::ControlFlow::Continue;
        }
        if let Some(h) = handler.borrow_mut().take() {
            c2.disconnect(h);
        }
        let t = times.borrow();
        let mut d: Vec<f64> = t.windows(2).map(|w| (w[1] - w[0]) as f64 / 1000.0).collect();
        d.sort_by(|a, b| a.partial_cmp(b).unwrap());
        if d.is_empty() {
            eprintln!("TEST frames: none");
        } else {
            let n = d.len();
            let mean = d.iter().sum::<f64>() / n as f64;
            eprintln!(
                "TEST frames: blur={} radius={} frames={} mean={:.1}ms median={:.1}ms p95={:.1}ms max={:.1}ms fps={:.1} over16.7ms={} over33ms={}",
                crate::ui::blurbar::enabled(),
                std::env::var("CTRL_BLUR_RADIUS").unwrap_or_else(|_| crate::ui::blurbar::RADIUS.to_string()),
                n + 1,
                mean,
                d[n / 2],
                d[(n * 95 / 100).min(n - 1)],
                d[n - 1],
                1000.0 / mean,
                d.iter().filter(|x| **x > 17.5).count(),
                d.iter().filter(|x| **x > 34.0).count()
            );
        }
        gtk::glib::ControlFlow::Break
    });
}
