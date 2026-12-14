// SPDX-License-Identifier: GPL-3.0-only
//! Test runs only: measures scrolling under the floating bar. `<APP>_TEST_FRAMES=12` scrolls the
//! largest visible list for 4 s after 12 s, one step a frame (about a brisk fling, 1500 px/s, down and
//! back up), and prints the frame times (with blur, or without: CTRL_BLUR=0). `=8,16` measures twice.

use adw::prelude::*;

/// Runs the measurement `secs` seconds from now (the value of `var`, when set) on the list under `root`.
/// "8,16" measures twice (the first pass loads what the list shows, the second is the warm one).
pub fn schedule(root: &impl IsA<gtk::Widget>, var: &str) {
    let Ok(v) = std::env::var(var) else { return };
    for secs in v.split(',').filter_map(|s| s.trim().parse::<u32>().ok()) {
        let root = root.as_ref().downgrade();
        gtk::glib::timeout_add_seconds_local_once(secs, move || {
            if let Some(r) = root.upgrade() {
                run(&r);
            }
        });
    }
}

/// The mapped, scrollable list with the most to scroll.
fn find(w: &gtk::Widget, best: &mut Option<(f64, gtk::ScrolledWindow)>) {
    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
        let a = sw.vadjustment();
        let span = a.upper() - a.page_size();
        if sw.is_mapped() && span > 10.0 && best.as_ref().is_none_or(|(s, _)| span > *s) {
            *best = Some((span, sw.clone()));
        }
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        find(&ch, best);
        c = ch.next_sibling();
    }
}

fn run(root: &gtk::Widget) {
    let mut best = None;
    find(root, &mut best);
    let Some((span, sw)) = best else {
        eprintln!("TEST frames: no list to scroll");
        return;
    };
    let Some(clock) = sw.frame_clock() else {
        eprintln!("TEST frames: no frame clock");
        return;
    };
    let times = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i64>::new()));
    let start = clock.frame_time();
    let t2 = times.clone();
    let handler = clock.connect_after_paint(move |c| t2.borrow_mut().push(c.frame_time()));
    let handler = std::rc::Rc::new(std::cell::RefCell::new(Some(handler)));
    let c2 = clock.clone();
    // No frames at all (window hidden, screen off): say so instead of waiting for ever.
    let t3 = times.clone();
    gtk::glib::timeout_add_seconds_local_once(8, move || {
        if t3.borrow().len() < 2 {
            eprintln!("TEST frames: the window got {} frames in 8 s", t3.borrow().len());
        }
    });
    sw.add_tick_callback(move |sw, c| {
        let a = sw.vadjustment();
        let elapsed = (c.frame_time() - start) as f64 / 1_000_000.0;
        let max = (a.upper() - a.page_size()).max(1.0);
        let pos = (elapsed * 1500.0) % (2.0 * max);
        a.set_value(if pos > max { 2.0 * max - pos } else { pos });
        if elapsed < 4.0 {
            return gtk::glib::ControlFlow::Continue;
        }
        if let Some(h) = handler.borrow_mut().take() {
            c2.disconnect(h);
        }
        let t = times.borrow();
        let mut d: Vec<f64> = t.windows(2).map(|w| (w[1] - w[0]) as f64 / 1000.0).collect();
        d.sort_by(|a, b| a.total_cmp(b));
        if d.is_empty() {
            eprintln!("TEST frames: none");
        } else {
            let n = d.len();
            let mean = d.iter().sum::<f64>() / n as f64;
            eprintln!(
                "TEST frames: blur={} radius={} span={span:.0}px frames={} mean={:.1}ms median={:.1}ms p95={:.1}ms max={:.1}ms fps={:.1} over17.5ms={} over34ms={}",
                crate::ui::blurbar::enabled(),
                crate::ui::blurbar::radius(),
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
