//! Around the title of a top bar. The bar asks how wide the title must be at the bar's height; the answer was the whole
//! second line, so that a wide title lay under the button at the other end (large text). Here it only hears what fits
//! beside it.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

#[derive(Default)]
pub struct Imp;

#[glib::object_subclass]
impl ObjectSubclass for Imp {
    const NAME: &'static str = "CtrlTitleSlot";
    type Type = Slot;
    type ParentType = gtk::Widget;
}

impl ObjectImpl for Imp {
    fn dispose(&self) {
        while let Some(c) = self.obj().first_child() {
            c.unparent();
        }
    }
}

impl WidgetImpl for Imp {
    fn request_mode(&self) -> gtk::SizeRequestMode {
        gtk::SizeRequestMode::HeightForWidth
    }

    fn measure(&self, o: gtk::Orientation, size: i32) -> (i32, i32, i32, i32) {
        let Some(l) = self.obj().first_child().filter(|l| l.should_layout()) else { return (0, 0, -1, -1) };
        let (min, natural, ..) = l.measure(o, if o == gtk::Orientation::Horizontal { -1 } else { size });
        (min, natural, -1, -1)
    }

    fn size_allocate(&self, width: i32, height: i32, _: i32) {
        if let Some(l) = self.obj().first_child().filter(|l| l.should_layout()) {
            l.allocate(width, height, -1, None);
        }
    }
}

glib::wrapper! {
    pub struct Slot(ObjectSubclass<Imp>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Slot {
    pub fn around(w: &impl IsA<gtk::Widget>) -> Slot {
        let slot: Slot = glib::Object::new();
        w.set_parent(&slot);
        slot
    }
}
