// SPDX-License-Identifier: GPL-3.0-only
//! Backdrop blur for floating bars (the Ctrl tab bar, mini players, composers), like Android's Haze
//! blur behind CtrlBottomBar (blurRadius 44 dp, the bar tone at 42% on top). GTK has no
//! `backdrop-filter`, but it can blur what it draws itself: a [BlurBar] wraps the bar and, before
//! the bar, draws the part of the page under it (the `source` widget, through a
//! GtkWidgetPaintable, so its cached render nodes are reused), blurred and clipped to the bar's
//! rounded shape. The bar's own see-through tone then lies on top (its CSS).
//!
//! Radii are Android's (dp = GTK logical px) and blur exactly as much: Android's RenderEffect
//! turns a radius into a Gaussian sigma of 0.57735 × radius + 0.5 (Skia's convertRadiusToSigma),
//! GSK uses sigma = radius / 2, so [gsk_radius] converts (44 dp → GSK 51.8).
//!
//! Affordable at Android's full radius: the strip under the bar is rendered at 1/[DOWNSCALE] size,
//! blurred there with radius/[DOWNSCALE] and scaled back up with linear filtering, which looks the
//! same as the full blur at a fraction of the cost. That small texture is only made again when the
//! page under the bar changed (scrolling, loading), not when the bar itself redraws.
//!
//! Moving content (v5): making that texture costs a GPU round trip (render_texture waits for the
//! GPU), which is cheap over a list but halves the frame rate under a panning map, whatever the
//! texture's size. A bar whose content mostly moves sideways gets a tracker ([BlurBar::set_tracker]:
//! where the content is now, and a key that changes when it changes otherwise, e.g. the zoom). Such a
//! bar blurs its whole source once and, while the content moves, only shifts that blurred texture
//! with it (the edges stretched where it no longer reaches), blurring again once the motion stops
//! (150 ms), or at most every 500 ms when the shifted texture no longer covers a third of the bar or the
//! key changed. Bars without a tracker work as before.
//!
//! The source widget gets the `ctrl-blur-source` CSS class: style it with the page background
//! (`.ctrl-blur-source { background-color: var(--window-bg-color); }`), like Haze's
//! backgroundColor, or a see-through page would show through sharp. REQUIRED as well: every app
//! calls [set_backdrop] with its page background from its palette code (whenever the palette
//! changes). It is laid under the page inside the blur; without it the blur pulls see-through
//! texels in near the pill's rounded ends and the sharp page shows there.
//!
//! With the cairo renderer, "Reduce transparency", or when frames get slow while it blurs, it falls
//! back to the solid bar (the `solid` CSS class on the bar). Test builds (`testhooks` feature):
//! `CTRL_BLUR=0` (no blur), `CTRL_BLUR_RADIUS=<dp>`, `CTRL_BLUR_DOWNSCALE=<n>`, `CTRL_BLUR_TRACK=0`
//! (trackers ignored), `CTRL_BLUR_ELSEWHERE=0` (set_elsewhere ignored).
//!
//! A page that animates away from the bar (v6): [BlurBar::set_elsewhere] lets the app say that a
//! change lies elsewhere on the page; the bar then keeps its strip and isn't drawn again for it.
//!
//! Canonical version: see CHANGES in the shared canonical-blur folder (this is v5 plus
//! set_elsewhere, v6).
//!
//! Reusable and identical in every Ctrl app: `BlurBar::new(&bar, &content, 999.0, false)`; style
//! `.solid` on the bar for the fallback.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

thread_local! {
    /// Off for every bar (Reduce transparency, slow frames, cairo).
    static OFF: Cell<bool> = const { Cell::new(false) };
    /// Off for good (cairo, slow frames, CTRL_BLUR=0): the setting can't turn it on again.
    static HARD: Cell<bool> = const { Cell::new(false) };
    static ALL: RefCell<Vec<glib::WeakRef<BlurBar>>> = const { RefCell::new(Vec::new()) };
}

/// Blur radius in dp (logical px): Android's Haze blurRadius under the Island bar, 44 dp.
pub const RADIUS: f32 = 44.0;

thread_local! {
    /// The app's radius ([set_radius]), [RADIUS] unless it sets one.
    static APP_RADIUS: Cell<f32> = const { Cell::new(RADIUS) };
    /// The page's background colour ([set_backdrop]), laid under the page inside the blur.
    static BACKDROP: Cell<Option<(f32, f32, f32)>> = const { Cell::new(None) };
}

/// The GSK blur radius that blurs as much as Android's `radius` dp (see the module docs).
pub fn gsk_radius(radius: f32) -> f32 {
    if radius <= 0.0 { 0.0 } else { 2.0 * (0.577_35 * radius + 0.5) }
}

/// The app's own blur radius in dp, when its Android bar blurs by another amount than [RADIUS]
/// (e.g. a 20 dp composer). Call before the bars first draw.
#[allow(dead_code)]
pub fn set_radius(r: f32) {
    APP_RADIUS.with(|a| a.set(r.max(0.0)));
}

/// The window background (red, green, blue, 0..1) the page is drawn on, laid under the page inside
/// the blur (HazeStyle's backgroundColor). Required: call it from the app's palette code whenever the
/// palette changes (see the module docs).
pub fn set_backdrop(r: f32, g: f32, b: f32) {
    BACKDROP.with(|c| c.set(Some((r, g, b))));
    for b in bars() {
        b.imp().stale.set(true);
        b.queue_draw();
    }
}

/// The strip under the bar is blurred at 1/DOWNSCALE of its size.
pub const DOWNSCALE: f32 = 4.0;

fn test_value(name: &str) -> Option<f32> {
    if !cfg!(feature = "testhooks") {
        return None;
    }
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// The radius in use, in dp (the app's, or `CTRL_BLUR_RADIUS` in test builds).
pub fn radius() -> f32 {
    thread_local! {
        static R: Option<f32> = test_value("CTRL_BLUR_RADIUS").map(|r| r.max(0.0));
    }
    R.with(|r| *r).unwrap_or_else(|| APP_RADIUS.with(|a| a.get()))
}

fn downscale() -> f32 {
    thread_local! {
        static D: f32 = test_value("CTRL_BLUR_DOWNSCALE").unwrap_or(DOWNSCALE).clamp(1.0, 16.0);
    }
    D.with(|d| *d)
}

/// Frames slower than this (ms, the median interval over a run of frames while the bar redraws)
/// turn the blur off for the rest of the session, but only when making a frame itself also costs
/// more than half of it: a slow timer animation under the bar (20 fps) isn't slow drawing.
const SLOW_MS: f64 = 28.0;

/// A tracked bar's content counts as moving while it changes again within this time (µs), and it is
/// blurred again this long after it stopped.
const SETTLE_US: i64 = 150_000;
/// While moving, blurring again at most this often (µs), when the shifted texture no longer covers
/// enough of the bar or the content changed otherwise.
const MOVING_REBLUR_US: i64 = 500_000;

/// A strip kept through changes elsewhere on the page ([BlurBar::set_elsewhere]) is still blurred
/// again this long after the first of them (µs): a change under the bar that came in the same frame
/// as one elsewhere is never missed for longer.
const ELSEWHERE_REBLUR_US: i64 = 1_000_000;

/// Where a tracked bar's content is (logical px, moving with it) and a key that changes when the
/// content changes in another way than moving (zoom, rotation). None: not trackable now.
pub type Tracker = dyn Fn() -> Option<(f64, f64, u64)>;

/// The blurred texture, the region it covers (bar coordinates) and, for tracked bars, where the
/// content was and its key when it was made.
pub struct Cached {
    pub tex: gdk::Texture,
    pub region: graphene::Rect,
    pub at: Option<(f64, f64, u64)>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct BlurBar {
        pub source: glib::WeakRef<gtk::Widget>,
        pub paintable: RefCell<Option<gtk::WidgetPaintable>>,
        pub corner: Cell<f32>,
        /// The shape is the child's first child (a slot that holds the real bar, or nothing).
        pub slot: Cell<bool>,
        /// (time since the last frame, time this frame took to make), in µs.
        pub frames: RefCell<Vec<(i64, i64)>>,
        pub last_frame: Cell<i64>,
        pub paint_start: Cell<i64>,
        pub dirty: Cell<bool>,
        /// The blurred strip (small) and where it goes (bar coordinates).
        pub cache: RefCell<Option<Cached>>,
        /// The page under the bar changed since the strip was made.
        pub stale: Cell<bool>,
        /// Moving content ([BlurBar::set_tracker]).
        pub tracker: RefCell<Option<std::rc::Rc<Tracker>>>,
        /// When the content last changed and when it was last blurred (µs, monotonic).
        pub last_change: Cell<i64>,
        pub last_blur: Cell<i64>,
        /// A settle check is pending.
        pub settling: Cell<bool>,
        /// Says whether the change just made to the page lies elsewhere ([BlurBar::set_elsewhere]).
        pub elsewhere: RefCell<Option<std::rc::Rc<dyn Fn() -> bool>>>,
        /// The check after changes elsewhere is pending.
        pub elsewhere_check: Cell<bool>,
        pub size: Cell<(i32, i32)>,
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
            if let Some((b, region, tex)) = obj.active().then(|| obj.blurred()).flatten() {
                let r = self.corner.get().min(b.height() / 2.0).min(b.width() / 2.0);
                s.push_rounded_clip(&gsk::RoundedRect::from_rect(b, r));
                super::draw_covering(s, &tex, &region, &b);
                s.pop();
                self.dirty.set(true);
            }
            let mut c = obj.first_child();
            while let Some(ch) = c {
                obj.snapshot_child(&ch, s);
                c = ch.next_sibling();
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if self.size.replace((width, height)) != (width, height) {
                self.stale.set(true);
            }
        }

        fn realize(&self) {
            self.parent_realize();
            let obj = self.obj();
            // The cairo renderer can't blur cheaply: the solid bar.
            if let Some(r) = obj.native().and_then(|n| n.renderer()) {
                let name = r.type_().name();
                glib::g_debug!("blur", "renderer {name}");
                if name.contains("Cairo") {
                    super::disable_for_good();
                }
            }
            obj.update_style();
            // Slow frames while blurring: off. (after-paint, not a tick callback: that would keep
            // the frame clock running all the time.)
            if let Some(clock) = obj.frame_clock() {
                let w = obj.downgrade();
                clock.connect_before_paint(move |_| {
                    if let Some(b) = w.upgrade() {
                        b.imp().paint_start.set(glib::monotonic_time());
                    }
                });
                let w = obj.downgrade();
                clock.connect_after_paint(move |clock| {
                    if let Some(b) = w.upgrade() {
                        b.frame_done(clock.frame_time());
                    }
                });
            }
        }

        fn unrealize(&self) {
            self.cache.replace(None);
            self.stale.set(true);
            self.parent_unrealize();
        }
    }
}

glib::wrapper! {
    pub struct BlurBar(ObjectSubclass<imp::BlurBar>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl BlurBar {
    /// `child`: the bar (gets the `solid` class when there's no blur). `source`: what lies under it
    /// (a sibling under the same gtk::Overlay, never an ancestor of the bar; it gets the
    /// `ctrl-blur-source` class). `corner`: the bar's corner radius (999 for a pill). `slot`: the
    /// shape is `child`'s first child, when there is one.
    pub fn new(child: &impl IsA<gtk::Widget>, source: &impl IsA<gtk::Widget>, corner: f32, slot: bool) -> Self {
        let b: Self = glib::Object::new();
        let imp = b.imp();
        imp.source.set(Some(source.upcast_ref()));
        imp.corner.set(corner);
        imp.slot.set(slot);
        imp.stale.set(true);
        source.add_css_class("ctrl-blur-source");
        child.set_parent(&b);
        if cfg!(feature = "testhooks") && std::env::var("CTRL_BLUR").is_ok_and(|v| v == "0") {
            disable_for_good();
        }
        let p = gtk::WidgetPaintable::new(Some(source));
        let w = b.downgrade();
        // The page under the bar changed (scrolling, loading): blur it again.
        p.connect_invalidate_contents(move |_| {
            if let Some(b) = w.upgrade() {
                b.content_changed();
            }
        });
        imp.paintable.replace(Some(p));
        ALL.with(|a| a.borrow_mut().push(b.downgrade()));
        b.update_style();
        b
    }

    /// Content that moves (a map): `f` says where the content is now (logical px, moving with it:
    /// after a pan 10 px to the right it returns 10 more in x) and a key that changes when the
    /// content changes in another way (zoom, rotation); None when it can't say (another page shows).
    /// The bar then only shifts its blurred texture while the content moves (see the module docs).
    #[allow(dead_code)]
    pub fn set_tracker(&self, f: impl Fn() -> Option<(f64, f64, u64)> + 'static) {
        // Test builds: CTRL_BLUR_TRACK=0 blurs every change again (as before v5), to compare.
        if test_value("CTRL_BLUR_TRACK") == Some(0.0) {
            return;
        }
        self.imp().tracker.replace(Some(std::rc::Rc::new(f)));
        self.imp().stale.set(true);
        self.queue_draw();
    }

    /// A page with an animation of its own away from the bar (a moving sky at the top of a list):
    /// `f` is asked at every change of the page and says whether that change lies elsewhere, not
    /// under the bar (or within the blur's reach of it). For those the bar keeps its strip and
    /// isn't drawn again at all, so the animation's frames cost nothing here; every other change is
    /// blurred again at once. As a safety net the strip is made again [ELSEWHERE_REBLUR_US] after
    /// the first skipped change (v6).
    #[allow(dead_code)]
    pub fn set_elsewhere(&self, f: impl Fn() -> bool + 'static) {
        // Test builds: CTRL_BLUR_ELSEWHERE=0 blurs every change again, to compare.
        if test_value("CTRL_BLUR_ELSEWHERE") == Some(0.0) {
            return;
        }
        self.imp().elsewhere.replace(Some(std::rc::Rc::new(f)));
    }

    fn track(&self) -> Option<(f64, f64, u64)> {
        let t = self.imp().tracker.borrow().clone()?;
        t()
    }

    /// The page under the bar changed.
    fn content_changed(&self) {
        let imp = self.imp();
        if !self.active() {
            imp.stale.set(true);
            return;
        }
        // A change elsewhere on the page: the strip stays, and so does the bar's last frame.
        let elsewhere = imp.elsewhere.borrow().clone();
        if elsewhere.is_some_and(|f| f()) && !imp.stale.get() && imp.cache.borrow().is_some() {
            if !imp.elsewhere_check.replace(true) {
                let w = self.downgrade();
                glib::timeout_add_local_once(std::time::Duration::from_micros(ELSEWHERE_REBLUR_US as u64), move || {
                    if let Some(b) = w.upgrade() {
                        b.imp().elsewhere_check.set(false);
                        b.imp().stale.set(true);
                        b.queue_draw();
                    }
                });
            }
            return;
        }
        // Untracked, or the tracker can't say now (another page shows): blurred again.
        let Some(at) = self.track() else {
            imp.stale.set(true);
            self.queue_draw();
            return;
        };
        let now = glib::monotonic_time();
        let prev = imp.last_change.replace(now);
        let moved = imp.cache.borrow().as_ref().and_then(|c| c.at).is_some_and(|then| then != at);
        if now - prev > SETTLE_US && !moved {
            // A change at rest (a tile loaded): blurred again right away.
            imp.stale.set(true);
        } else if !imp.settling.replace(true) {
            // Moving: the texture follows; blurred again once it stops.
            let w = self.downgrade();
            glib::timeout_add_local(std::time::Duration::from_micros(SETTLE_US as u64), move || {
                let Some(b) = w.upgrade() else { return glib::ControlFlow::Break };
                let imp = b.imp();
                if glib::monotonic_time() - imp.last_change.get() < SETTLE_US - 5_000 {
                    return glib::ControlFlow::Continue;
                }
                imp.settling.set(false);
                imp.stale.set(true);
                b.queue_draw();
                glib::ControlFlow::Break
            });
        }
        self.queue_draw();
    }

    /// The bar's shape, the region the blurred strip covers (bar coordinates) and the strip, made
    /// again only when the page under it changed (for tracked bars: shifted while it moves).
    fn blurred(&self) -> Option<(graphene::Rect, graphene::Rect, gdk::Texture)> {
        let imp = self.imp();
        let b = self.shape()?.compute_bounds(self)?;
        if b.width() <= 0.0 || b.height() <= 0.0 {
            return None;
        }
        let src = imp.source.upgrade()?;
        let origin = src.compute_point(self, &graphene::Point::new(0.0, 0.0))?;
        let rad = gsk_radius(radius());
        let d = downscale();
        let now_at = self.track();
        // Tracked: the whole source, so the texture can follow the content. Otherwise the bar plus a
        // texel each side (linear filtering at the edge). The blur still reads the page around it:
        // GSK renders the blur's input beyond the viewport by the blur's reach.
        let (x, y, w, h) = if now_at.is_some() {
            let (x, y) = (origin.x().floor(), origin.y().floor());
            (x, y, ((src.width() as f32 + 1.0) / d).ceil().max(1.0), ((src.height() as f32 + 1.0) / d).ceil().max(1.0))
        } else {
            let (x, y) = ((b.x() - d).floor(), (b.y() - d).floor());
            (x, y, ((b.width() + 2.0 * d) / d).ceil().max(1.0), ((b.height() + 2.0 * d) / d).ceil().max(1.0))
        };
        // Whole small pixels, so the strip maps back exactly.
        let region = graphene::Rect::new(x, y, w * d, h * d);
        if !imp.stale.get() {
            let now = glib::monotonic_time();
            let reuse = imp.cache.borrow().as_ref().filter(|c| c.region == region).and_then(|c| match (c.at, now_at) {
                (None, None) => Some((c.region, c.tex.clone())),
                (Some(then), Some(at)) => {
                    let same_key = then.2 == at.2;
                    let shifted = if same_key { c.region.offset_r((at.0 - then.0) as f32, (at.1 - then.1) as f32) } else { c.region };
                    let covered = shifted.intersection(&b).map(|i| i.width() * i.height()).unwrap_or(0.0) / (b.width() * b.height());
                    // Moving: keep following unless it no longer fits (and then not too often).
                    let ok = (same_key && covered > 0.67) || now - imp.last_blur.get() < MOVING_REBLUR_US;
                    ok.then(|| (shifted, c.tex.clone()))
                }
                _ => None,
            });
            if let Some((r, tex)) = reuse {
                return Some((b, r, tex));
            }
        }
        let p = imp.paintable.borrow().clone()?;
        let renderer = self.native().and_then(|n| n.renderer())?;
        // The page under the region, at 1/d size, blurred there with radius/d.
        let ss = gtk::Snapshot::new();
        ss.push_clip(&graphene::Rect::new(0.0, 0.0, w, h));
        ss.push_blur((rad / d) as f64);
        ss.scale(1.0 / d, 1.0 / d);
        if let Some((r, g, bl)) = BACKDROP.with(|c| c.get()) {
            let m = 2.0 * rad + 2.0 * d;
            ss.append_color(&gdk::RGBA::new(r, g, bl, 1.0), &graphene::Rect::new(-m, -m, region.width() + 2.0 * m, region.height() + 2.0 * m));
        }
        ss.translate(&graphene::Point::new(origin.x() - region.x(), origin.y() - region.y()));
        p.snapshot(&ss, src.width() as f64, src.height() as f64);
        ss.pop();
        ss.pop();
        let node = ss.to_node()?;
        let tex = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w, h)));
        imp.cache.replace(Some(Cached { tex: tex.clone(), region, at: now_at }));
        imp.stale.set(false);
        imp.last_blur.set(glib::monotonic_time());
        Some((b, region, tex))
    }

    fn frame_done(&self, now: i64) {
        let imp = self.imp();
        let last = imp.last_frame.replace(now);
        // Only frames in a run (scrolling), where this bar blurred.
        if !imp.dirty.replace(false) || last <= 0 || now - last > 100_000 || !self.active() {
            return;
        }
        let start = imp.paint_start.get();
        let cost = if start > 0 { (glib::monotonic_time() - start).max(0) } else { 0 };
        let mut f = imp.frames.borrow_mut();
        f.push((now - last, cost));
        if f.len() >= 90 {
            let median = |mut v: Vec<i64>| {
                v.sort_unstable();
                v[v.len() / 2] as f64 / 1000.0
            };
            let interval = median(f.iter().map(|x| x.0).collect());
            let paint = median(f.iter().map(|x| x.1).collect());
            f.clear();
            if interval > SLOW_MS && paint > SLOW_MS / 2.0 {
                glib::g_debug!("blur", "frames take {interval:.1} ms ({paint:.1} ms to make), using the solid bar");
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
        if !self.active() {
            self.imp().cache.replace(None);
        }
        self.imp().stale.set(true);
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
    for b in bars() {
        b.update_style();
    }
}

/// The bars alive (collected first, so nothing is borrowed while they redraw).
fn bars() -> Vec<BlurBar> {
    ALL.with(|a| {
        let mut a = a.borrow_mut();
        a.retain(|w| w.upgrade().is_some());
        a.iter().filter_map(|w| w.upgrade()).collect()
    })
}

#[allow(dead_code)]
pub fn enabled() -> bool {
    !OFF.with(|o| o.get())
}

fn disable_for_good() {
    HARD.with(|h| h.set(true));
    set_enabled(false);
}

/// Draws the blurred texture over `region`, and where that no longer covers the bar (`b`, a tracked
/// texture shifted with its content), stretches its edge texels out to the bar's edges.
fn draw_covering(s: &gtk::Snapshot, tex: &gdk::Texture, region: &graphene::Rect, b: &graphene::Rect) {
    let f = gsk::ScalingFilter::Linear;
    s.append_scaled_texture(tex, f, region);
    let (tw, th) = (region.width() / tex.width() as f32, region.height() / tex.height() as f32);
    let (rx0, ry0, rx1, ry1) = (region.x(), region.y(), region.x() + region.width(), region.y() + region.height());
    let (bx0, by0, bx1, by1) = (b.x(), b.y(), b.x() + b.width(), b.y() + b.height());
    // The edge column/row, `gap` wide, stretched over the gap (the texture scaled so that one texel
    // spans the gap; clamped sampling repeats the edge texel).
    let side = |clip: graphene::Rect, at: graphene::Rect| {
        if clip.width() > 0.0 && clip.height() > 0.0 {
            s.push_clip(&clip);
            s.append_scaled_texture(tex, f, &at);
            s.pop();
        }
    };
    let (w, h) = (tex.width() as f32, tex.height() as f32);
    let (cy0, cy1) = (by0.max(ry0), by1.min(ry1));
    if bx0 < rx0 {
        // Texel 0 spans bx0 .. rx0 + one texel.
        let k = rx0 - bx0 + tw;
        side(graphene::Rect::new(bx0, cy0, rx0 - bx0, cy1 - cy0), graphene::Rect::new(bx0, ry0, w * k, region.height()));
    }
    if bx1 > rx1 {
        let k = bx1 - rx1 + tw;
        side(graphene::Rect::new(rx1, cy0, bx1 - rx1, cy1 - cy0), graphene::Rect::new(bx1 - w * k, ry0, w * k, region.height()));
    }
    let (cx0, cx1) = (bx0.max(rx0), bx1.min(rx1));
    if by0 < ry0 {
        let k = ry0 - by0 + th;
        side(graphene::Rect::new(cx0, by0, cx1 - cx0, ry0 - by0), graphene::Rect::new(rx0, by0, region.width(), h * k));
    }
    if by1 > ry1 {
        let k = by1 - ry1 + th;
        side(graphene::Rect::new(cx0, ry1, cx1 - cx0, by1 - ry1), graphene::Rect::new(rx0, by1 - h * k, region.width(), h * k));
    }
}
