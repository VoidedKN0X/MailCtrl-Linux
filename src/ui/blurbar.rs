// SPDX-License-Identifier: GPL-3.0-only
//! Backdrop blur for floating bars (the Ctrl tab bar, the mini player above it), like Android's
//! 30 dp blur behind CtrlBottomBar. GTK has no `backdrop-filter`, but it can blur what it draws
//! itself: a [BlurBar] wraps the bar and, before the bar, draws the part of the page under it (the
//! `source` widget, through a GtkWidgetPaintable, so its cached render nodes are reused), blurred
//! and clipped to the bar's rounded shape. The bar's own see-through tone (42%) then lies on top.
//!
//! Cheap by construction: the blur input is clipped to the bar plus the blur radius, so the
//! renderer only blurs that strip, and it redraws only when the page under it changes. With the
//! cairo renderer, "Reduce transparency", `CTRL_BLUR=0`, or when frames get slow while it blurs, it
//! falls back to the solid bar (the `solid` CSS class on the bar).
//!
//! Reusable: `BlurBar::new(&bar, &content, 999.0, false)`; style `.solid` on the bar for the
//! fallback. Nothing here is specific to one app.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

thread_local! {
    /// Off for every bar (Reduce transparency, slow frames, cairo).
    static OFF: Cell<bool> = const { Cell::new(false) };
    /// Off for good (cairo, slow frames, CTRL_BLUR=0): the setting can't turn it on again.
    static HARD: Cell<bool> = const { Cell::new(false) };
    static ALL: RefCell<Vec<glib::WeakRef<BlurBar>>> = const { RefCell::new(Vec::new()) };
}

/// Blur radius in logical px. Android blurs 30 dp; GSK at 30 halved the frame rate on the FP6
/// (70 instead of 98 fps scrolling the feed), 20 cost ~12 fps, 15 nothing measurable, and it still reads as
/// frosted glass. CTRL_BLUR_RADIUS overrides it (measuring).
pub const RADIUS: f32 = 15.0;

fn radius() -> f32 {
    thread_local! {
        static R: f32 = std::env::var("CTRL_BLUR_RADIUS").ok().and_then(|v| v.parse().ok()).unwrap_or(RADIUS);
    }
    R.with(|r| *r)
}

/// A frame slower than this (ms, the median over a run of frames while the bar redraws) turns the
/// blur off for the rest of the session.
const SLOW_MS: f64 = 28.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct BlurBar {
        pub source: glib::WeakRef<gtk::Widget>,
        pub paintable: RefCell<Option<gtk::WidgetPaintable>>,
        pub corner: Cell<f32>,
        /// The shape is the child's first child (a slot that holds the real bar, or nothing).
        pub slot: Cell<bool>,
        pub frames: RefCell<Vec<i64>>,
        pub last_frame: Cell<i64>,
        pub dirty: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BlurBar {
        const NAME: &'static str = "CtrlBlurBar";
        type Type = super::BlurBar;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for BlurBar {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for BlurBar {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            if obj.active() {
                if let (Some(shape), Some(src), Some(p)) = (obj.shape(), self.source.upgrade(), self.paintable.borrow().clone()) {
                    if let (Some(b), Some(origin)) = (shape.compute_bounds(&*obj), src.compute_point(&*obj, &graphene::Point::new(0.0, 0.0))) {
                        if b.width() > 0.0 && b.height() > 0.0 {
                            let r = self.corner.get().min(b.height() / 2.0).min(b.width() / 2.0);
                            let rr = gsk::RoundedRect::from_rect(b, r);
                            s.push_rounded_clip(&rr);
                            let rad = radius();
                            s.push_blur(rad as f64);
                            // Only the strip under the bar (and the radius around it) is blurred.
                            s.push_clip(&graphene::Rect::new(b.x() - rad, b.y() - rad, b.width() + 2.0 * rad, b.height() + 2.0 * rad));
                            s.save();
                            s.translate(&origin);
                            p.snapshot(s, src.width() as f64, src.height() as f64);
                            s.restore();
                            s.pop();
                            s.pop();
                            s.pop();
                            self.dirty.set(true);
                        }
                    }
                }
            }
            let mut c = obj.first_child();
            while let Some(ch) = c {
                obj.snapshot_child(&ch, s);
                c = ch.next_sibling();
            }
        }

        fn realize(&self) {
            self.parent_realize();
            let obj = self.obj();
            // The cairo renderer can't blur cheaply: the solid bar.
            if let Some(r) = obj.native().and_then(|n| n.renderer()) {
                let name = r.type_().name();
                tracing::info!("blur: renderer {name}");
                if name.contains("Cairo") {
                    super::disable_for_good();
                }
            }
            obj.update_style();
            // Slow frames while blurring: off. (after-paint, not a tick callback: that would keep
            // the frame clock running all the time.)
            if let Some(clock) = obj.frame_clock() {
                let w = obj.downgrade();
                clock.connect_after_paint(move |clock| {
                    if let Some(b) = w.upgrade() {
                        b.frame_done(clock.frame_time());
                    }
                });
            }
        }
    }
}

glib::wrapper! {
    pub struct BlurBar(ObjectSubclass<imp::BlurBar>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl BlurBar {
    /// `child`: the bar (gets the `solid` class when there's no blur). `source`: what lies under it
    /// (a sibling under the same gtk::Overlay, never an ancestor of the bar). `corner`: the bar's
    /// corner radius (999 for a pill). `slot`: the shape is `child`'s first child, when there is one.
    pub fn new(child: &impl IsA<gtk::Widget>, source: &impl IsA<gtk::Widget>, corner: f32, slot: bool) -> Self {
        let b: Self = glib::Object::new();
        let imp = b.imp();
        imp.source.set(Some(source.upcast_ref()));
        imp.corner.set(corner);
        imp.slot.set(slot);
        child.set_parent(&b);
        if std::env::var("CTRL_BLUR").is_ok_and(|v| v == "0") {
            disable_for_good();
        }
        let p = gtk::WidgetPaintable::new(Some(source));
        let w = b.downgrade();
        // The page under the bar changed (scrolling, loading): draw the bar again.
        p.connect_invalidate_contents(move |_| {
            if let Some(b) = w.upgrade() {
                if b.active() {
                    b.queue_draw();
                }
            }
        });
        imp.paintable.replace(Some(p));
        ALL.with(|a| a.borrow_mut().push(b.downgrade()));
        b.update_style();
        b
    }

    fn frame_done(&self, now: i64) {
        let imp = self.imp();
        let last = imp.last_frame.replace(now);
        // Only frames in a run (scrolling), where this bar blurred.
        if !imp.dirty.replace(false) || last <= 0 || now - last > 100_000 || !self.active() {
            return;
        }
        let mut f = imp.frames.borrow_mut();
        f.push(now - last);
        if f.len() >= 90 {
            let mut v = f.clone();
            v.sort_unstable();
            let median = v[v.len() / 2] as f64 / 1000.0;
            f.clear();
            if median > SLOW_MS {
                tracing::warn!("blur: frames take {median:.1} ms, using the solid bar");
                drop(f);
                disable_for_good();
            }
        }
    }

    fn shape(&self) -> Option<gtk::Widget> {
        let c = self.first_child()?;
        if self.imp().slot.get() { c.first_child().filter(|w| w.is_visible()) } else { Some(c) }
    }

    /// Blurring now (not switched off, and the renderer can).
    pub fn active(&self) -> bool {
        !OFF.with(|o| o.get())
    }

    fn update_style(&self) {
        if let Some(c) = self.first_child() {
            if self.active() { c.remove_css_class("solid") } else { c.add_css_class("solid") }
        }
        self.queue_draw();
    }
}

/// Turns the blur on or off for every bar (off: the solid bar). On again only when it was turned
/// off by a setting, never after slow frames or with cairo.
pub fn set_enabled(on: bool) {
    if on && HARD.with(|h| h.get()) {
        return;
    }
    OFF.with(|o| o.set(!on));
    ALL.with(|a| {
        a.borrow_mut().retain(|w| match w.upgrade() {
            Some(b) => {
                b.update_style();
                true
            }
            None => false,
        })
    });
}

#[allow(dead_code)]
pub fn enabled() -> bool {
    !OFF.with(|o| o.get())
}

fn disable_for_good() {
    HARD.with(|h| h.set(true));
    set_enabled(false);
}
