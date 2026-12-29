// SPDX-License-Identifier: GPL-3.0-only
//! A box that floats over a page and is as wide as the page: only what lies in it takes taps. (An ordinary box takes them
//! itself, and what you see beside the tab bar didn't react.)

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Through;

    #[glib::object_subclass]
    impl ObjectSubclass for Through {
        const NAME: &'static str = "CtrlThrough";
        type Type = super::Through;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Through {}
    impl WidgetImpl for Through {
        fn contains(&self, _: f64, _: f64) -> bool {
            false
        }
    }
    impl BoxImpl for Through {}
}

glib::wrapper! {
    pub struct Through(ObjectSubclass<imp::Through>) @extends gtk::Box, gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

/// Its children below each other.
pub fn vertical(spacing: i32) -> gtk::Box {
    let b: Through = glib::Object::builder().property("orientation", gtk::Orientation::Vertical).property("spacing", spacing).build();
    b.upcast()
}
