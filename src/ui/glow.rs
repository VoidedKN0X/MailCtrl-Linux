// SPDX-License-Identifier: GPL-3.0-only
//! A soft glow under a drawing, like Compose's `Modifier.blur(14.dp, BlurredEdgeTreatment.Unbounded)`
//! on a copy of the hero ring: a [Glow] wraps the drawing area and, before it, draws `draw` (the
//! glow shape, usually the same arc at a lower alpha) blurred, unclipped. The drawing on top redraws
//! the glow with it (a child's redraw redraws its parent).
//!
//! The radius is Android's (dp) and blurs exactly as much (blurbar::gsk_radius). Like the floating
//! bar's blur it is made small: the shape is drawn and blurred at 1/[DOWNSCALE] size and scaled
//! back up with linear filtering, which looks the same at a fraction of the cost.
//!
//! Reusable and identical in every Ctrl app: `Glow::new(&area, 14.0, move |cr, w, h| { … })`.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, glib, graphene, gsk};

type Draw = Box<dyn Fn(&cairo::Context, i32, i32)>;

/// The glow is drawn and blurred at 1/DOWNSCALE of its size (it's smaller than the bar's blur, so
/// less than the bar's 4 keeps its soft edge smooth).
pub const DOWNSCALE: f32 = 2.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Glow {
        pub radius: Cell<f32>,
        pub draw: RefCell<Option<Draw>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Glow {
        const NAME: &'static str = "CtrlGlow";
        type Type = super::Glow;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for Glow {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for Glow {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            if let Some((region, tex)) = obj.blurred() {
                s.append_scaled_texture(&tex, gsk::ScalingFilter::Linear, &region);
            }
            let mut c = obj.first_child();
            while let Some(ch) = c {
                obj.snapshot_child(&ch, s);
                c = ch.next_sibling();
            }
        }
    }
}

glib::wrapper! {
    pub struct Glow(ObjectSubclass<imp::Glow>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Glow {
    /// `child`: the drawing on top (sets the size). `radius`: Android's blur radius in dp.
    /// `draw`: paints the shape to blur, in the child's coordinates.
    pub fn new(child: &impl IsA<gtk::Widget>, radius: f32, draw: impl Fn(&cairo::Context, i32, i32) + 'static) -> Self {
        let g: Self = glib::Object::new();
        g.imp().radius.set(radius);
        g.imp().draw.replace(Some(Box::new(draw)));
        g.set_halign(child.halign());
        g.set_valign(child.valign());
        child.set_parent(&g);
        g
    }

    /// Where the glow goes (around the widget by the blur's reach) and the small blurred glow.
    fn blurred(&self) -> Option<(graphene::Rect, gtk::gdk::Texture)> {
        let (w, h) = (self.width(), self.height());
        if w <= 0 || h <= 0 {
            return None;
        }
        let draw = self.imp().draw.borrow();
        let draw = draw.as_ref()?;
        let renderer = self.native().and_then(|n| n.renderer())?;
        let rad = crate::ui::blurbar::gsk_radius(self.imp().radius.get());
        let d = DOWNSCALE;
        // GSK's blur reaches about 0.94 × its radius: the margin around the drawing.
        let m = (rad + d).ceil();
        let region = graphene::Rect::new(-m, -m, w as f32 + 2.0 * m, h as f32 + 2.0 * m);
        let (sw, sh) = ((region.width() / d).ceil(), (region.height() / d).ceil());
        let ss = gtk::Snapshot::new();
        ss.push_blur((rad / d) as f64);
        ss.scale(1.0 / d, 1.0 / d);
        ss.translate(&graphene::Point::new(m, m));
        {
            let cr = ss.append_cairo(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32));
            draw(&cr, w, h);
        }
        ss.pop();
        let node = ss.to_node()?;
        let tex = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, sw, sh)));
        // The texture is whole small pixels: map it back exactly.
        Some((graphene::Rect::new(region.x(), region.y(), sw * d, sh * d), tex))
    }
}
