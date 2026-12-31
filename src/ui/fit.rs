// SPDX-License-Identifier: GPL-3.0-only
//! Large text (up to twice the size) and long words: nothing makes a page wider than the screen, or everything on it is
//! cut at the right edge. The same file in every Ctrl app that needs it.

use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

/// The width there is for `w`: its window's, or the screen's when the window is wider. 0: not known yet.
fn room_for(w: &impl IsA<gtk::Widget>) -> i32 {
    let Some(root) = w.root() else { return 0 };
    let screen = root.surface().and_then(|s| s.display().monitor_at_surface(&s)).map_or(0, |m| m.geometry().width());
    if screen > 0 { root.width().min(screen) } else { root.width() }
}

/// Runs `f` with that width each time `w` comes on screen, and when the window gets another width meanwhile (the phone was
/// turned: what came on screen on its side is too wide upright).
pub fn when_sized<W: IsA<gtk::Widget>>(w: &W, f: impl Fn(&W, i32) + 'static) {
    let f: Rc<dyn Fn(&W, i32)> = Rc::new(f);
    fn look<W: IsA<gtk::Widget>>(w: &W, f: &Rc<dyn Fn(&W, i32)>) {
        let f = f.clone();
        w.add_tick_callback(move |w, _| match room_for(w) {
            0 => glib::ControlFlow::Continue,
            width => {
                f(w, width);
                glib::ControlFlow::Break
            }
        });
    }
    let watched: Rc<std::cell::RefCell<Option<(gtk::gdk::Surface, glib::SignalHandlerId)>>> = Rc::default();
    let on = watched.clone();
    w.connect_map(move |w| {
        look(w, &f);
        let Some(s) = w.root().and_then(|r| r.surface()) else { return };
        let (w, f) = (w.downgrade(), f.clone());
        let id = s.connect_width_notify(move |_| {
            if let Some(w) = w.upgrade() {
                look(&w, &f);
            }
        });
        if let Some((s, id)) = on.replace(Some((s, id))) {
            s.disconnect(id);
        }
    });
    w.connect_unmap(move |_| {
        if let Some((s, id)) = watched.take() {
            s.disconnect(id);
        }
    });
}

/// A big number gets smaller when there is no room for it (large text): the page was wider than the screen then.
/// `outer`: what stands beside it, margins too.
#[allow(dead_code)]
pub fn number(l: &gtk::Label, outer: i32) {
    fn fit(l: &gtk::Label, width: i32, outer: i32) {
        // (Sized for the phone upright also while it's on its side: turned back, the window kept the width of the larger number.)
        let screen = l.root().and_then(|r| r.surface()).and_then(|s| s.display().monitor_at_surface(&s)).map(|m| m.geometry());
        let room = screen.map_or(width, |g| width.min(g.width()).min(g.height())) - outer;
        l.set_attributes(None);
        let mut scale = 1.0;
        // (More than once: the space between the letters doesn't get smaller with them.)
        for _ in 0..4 {
            let min = l.measure(gtk::Orientation::Horizontal, -1).0;
            if min <= room || room <= 0 {
                break;
            }
            scale *= room as f64 / min as f64 * 0.97;
            let small = gtk::pango::AttrList::new();
            small.insert(gtk::pango::AttrFloat::new_scale(scale));
            l.set_attributes(Some(&small));
        }
    }
    when_sized(l, move |l, width| fit(l, width, outer));
    // (The digits are all as wide as each other, so only another number of them asks for a new look.)
    let count = std::cell::Cell::new(l.label().chars().count());
    l.connect_label_notify(move |l| {
        let now = l.label().chars().count();
        if count.replace(now) != now {
            let width = room_for(l);
            if width > 0 {
                fit(l, width, outer);
                // (Once more at the next frame: a style class that came with the text counts from then on.)
                l.add_tick_callback(move |l, _| {
                    fit(l, width, outer);
                    glib::ControlFlow::Break
                });
            }
        }
    });
}

/// A label of one line takes more of them when there is no room for it (large text). `outer`: as in [number].
#[allow(dead_code)]
pub fn line(l: &gtk::Label, outer: i32) {
    when_sized(l, move |l, width| {
        l.set_wrap(false);
        l.set_wrap(l.measure(gtk::Orientation::Horizontal, -1).0 > width - outer);
    });
}

/// Things side by side stand below each other when there is no room for them (large text). The space they get decides, so
/// turning the phone needs nothing more. (The spacing and "homogeneous" of the box count as before.)
#[allow(dead_code)]
pub fn row(b: &gtk::Box) {
    let row: Row = glib::Object::new();
    // (Read first: a box without its own layout has neither.)
    row.keep(b.spacing(), b.is_homogeneous());
    b.set_layout_manager(Some(row));
}

glib::wrapper! {
    pub struct Row(ObjectSubclass<row_imp::Row>) @extends gtk::LayoutManager;
}

impl Row {
    fn keep(&self, gap: i32, same: bool) {
        let me = gtk::subclass::prelude::ObjectSubclassIsExt::imp(self);
        me.gap.set(gap);
        me.same.set(same);
    }
}

mod row_imp {
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use gtk::{glib, gsk, Orientation::Horizontal, Orientation::Vertical};

    #[derive(Default)]
    pub struct Row {
        /// The space between the children, and if they are all as wide as each other.
        pub gap: std::cell::Cell<i32>,
        pub same: std::cell::Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Row {
        const NAME: &'static str = "CtrlFitRow";
        type Type = super::Row;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Row {}

    fn visible(w: &gtk::Widget) -> Vec<gtk::Widget> {
        let mut v = vec![];
        let mut c = w.first_child();
        while let Some(x) = c {
            c = x.next_sibling();
            if x.should_layout() {
                v.push(x);
            }
        }
        v
    }

    /// How wide each one gets side by side; None: there is no room for that.
    fn widths(v: &[gtk::Widget], gap: i32, same: bool, width: i32) -> Option<Vec<i32>> {
        let n = v.len() as i32;
        let room = width - gap * (n - 1).max(0);
        let least: Vec<i32> = v.iter().map(|x| x.measure(Horizontal, -1).0).collect();
        if same {
            let each = room / n.max(1);
            return least.iter().all(|m| *m <= each).then(|| vec![each; v.len()]);
        }
        let mut left = room - least.iter().sum::<i32>();
        if left < 0 {
            return None;
        }
        // First what each would like to have, the smallest wish first; then the rest in equal parts.
        let mut out = least;
        let mut wish: Vec<(i32, usize)> = v.iter().enumerate().map(|(i, x)| (x.measure(Horizontal, -1).1 - out[i], i)).collect();
        wish.sort();
        for (k, (more, i)) in wish.iter().enumerate() {
            let part = (*more).min(left / (wish.len() - k) as i32);
            out[*i] += part;
            left -= part;
        }
        for w in out.iter_mut() {
            *w += left / n.max(1);
        }
        Some(out)
    }

    impl LayoutManagerImpl for Row {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, w: &gtk::Widget, o: gtk::Orientation, size: i32) -> (i32, i32, i32, i32) {
            let (v, gap, same) = (visible(w), self.gap.get(), self.same.get());
            let gaps = gap * (v.len() as i32 - 1).max(0);
            if o == Horizontal {
                let m: Vec<_> = v.iter().map(|x| x.measure(o, -1)).collect();
                let least = m.iter().map(|m| m.0).max().unwrap_or(0);
                let wide = if same { m.iter().map(|m| m.1).max().unwrap_or(0) * v.len() as i32 } else { m.iter().map(|m| m.1).sum() };
                return (least, least.max(wide + gaps), -1, -1);
            }
            let (mut min, mut natural) = (0, 0);
            match if size < 0 { None } else { widths(&v, gap, same, size) } {
                Some(each) => {
                    for (x, w) in v.iter().zip(each) {
                        let m = x.measure(o, w);
                        (min, natural) = (min.max(m.0), natural.max(m.1));
                    }
                }
                None => {
                    for x in &v {
                        let m = x.measure(o, size);
                        (min, natural) = (min + m.0, natural + m.1);
                    }
                    (min, natural) = (min + gaps, natural + gaps);
                }
            }
            (min, natural, -1, -1)
        }

        fn allocate(&self, w: &gtk::Widget, width: i32, height: i32, _: i32) {
            let (v, gap, same) = (visible(w), self.gap.get(), self.same.get());
            let to = |x: i32, y: i32| Some(gsk::Transform::new().translate(&gtk::graphene::Point::new(x as f32, y as f32)));
            if let Some(each) = widths(&v, gap, same, width) {
                let mut x = 0;
                for (c, cw) in v.iter().zip(each) {
                    c.allocate(cw, height, -1, to(x, 0));
                    x += cw + gap;
                }
                return;
            }
            let mut y = 0;
            for c in &v {
                let h = c.measure(Vertical, width).1;
                c.allocate(width, h, -1, to(0, y));
                y += h + gap;
            }
        }
    }
}

/// The words of a button with an icon take more lines when they don't fit on one: a button that can't shrink makes the
/// whole page wider than the screen. (Not for the items of a menu: a menu with one that wraps doesn't open.)
#[allow(dead_code)]
pub fn button(b: &gtk::Button) {
    fn walk(w: &gtk::Widget) {
        if let Some(l) = w.downcast_ref::<gtk::Label>() {
            l.set_wrap(true);
            l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            // (Without this a button that is tall enough for two lines breaks words that fit on one, at normal text too.)
            l.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
        }
        let mut c = w.first_child();
        while let Some(x) = c {
            walk(&x);
            c = x.next_sibling();
        }
    }
    walk(b.upcast_ref());
}
