//! Around the title of a top bar. The bar asks how wide the title must be at the bar's height; the answer was the whole
//! second line, so that a wide title lay under the button at the other end (large text). Here it only hears what fits
//! beside it.
//!
//! And on its side with the keyboard open (a window under [LOW]) a title takes one line, and keeps no second one free: two
//! lines of large text left 15 px of the page.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::room::LOW;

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
    #[allow(dead_code)] // (Some apps only have titles without a Slot.)
    pub fn around(w: &impl IsA<gtk::Widget>) -> Slot {
        let slot: Slot = glib::Object::new();
        w.set_parent(&slot);
        let seen = Cell::new(false);
        slot.connect_realize(move |slot| {
            if !seen.replace(true) {
                labels(slot.upcast_ref());
            }
        });
        slot
    }
}

fn labels(w: &gtk::Widget) {
    if let Some(l) = w.downcast_ref::<gtk::Label>() {
        return one_line(l);
    }
    let mut c = w.first_child();
    while let Some(x) = c {
        labels(&x);
        c = x.next_sibling();
    }
}

/// How the label wraps while there is room: wrap, lines, max_width_chars.
type Room = (bool, i32, i32);

/// For a title without a [Slot]. In one the label does this by itself.
pub fn one_line(l: &gtk::Label) {
    // (None: there is room.)
    let kept: Rc<Cell<Option<Room>>> = Rc::default();
    let own = Rc::new(Cell::new(false));
    let now = {
        let (kept, own) = (kept.clone(), own.clone());
        move |l: &gtk::Label, low: bool| {
            if low == kept.get().is_some() {
                return;
            }
            own.set(true);
            if low {
                kept.set(Some((l.wraps(), l.lines(), l.max_width_chars())));
                narrow(l);
            } else if let Some((wrap, lines, wide)) = kept.take() {
                (l.set_wrap(wrap), l.set_lines(lines), l.set_max_width_chars(wide));
                // (Who fits it to its room has to look again: it may have been turned or named anew meanwhile.)
                l.notify("label");
            }
            own.set(false);
        }
    };
    // What fits a title to its room sets these too: that counts once there is room again.
    for name in ["wrap", "lines"] {
        let (kept, own) = (kept.clone(), own.clone());
        l.connect_notify_local(Some(name), move |l, _| {
            let Some((wrap, lines, wide)) = kept.get().filter(|_| !own.get()) else { return };
            kept.set(Some(if name == "wrap" { (l.wraps(), lines, wide) } else { (wrap, l.lines(), wide) }));
            own.set(true);
            narrow(l);
            own.set(false);
        });
    }
    let watched: Rc<RefCell<Option<(gtk::gdk::Surface, glib::SignalHandlerId)>>> = Rc::default();
    let on = watched.clone();
    l.connect_map(move |l| {
        let Some(s) = l.root().and_then(|r| r.surface()) else { return };
        now(l, (1..LOW).contains(&s.height()));
        let (w, now) = (l.downgrade(), now.clone());
        let id = s.connect_height_notify(move |s| {
            let (low, now) = ((1..LOW).contains(&s.height()), now.clone());
            // (Not in the middle of the window's own layout.)
            if let Some(l) = w.upgrade() {
                l.add_tick_callback(move |l, _| {
                    now(l, low);
                    glib::ControlFlow::Break
                });
            }
        });
        if let Some((s, id)) = on.replace(Some((s, id))) {
            s.disconnect(id);
        }
    });
    l.connect_unmap(move |_| {
        if let Some((s, id)) = watched.take() {
            s.disconnect(id);
        }
    });
}

fn narrow(l: &gtk::Label) {
    l.set_wrap(false);
    l.set_lines(1);
    // (1: it asks for nothing and takes what is left.)
    if l.max_width_chars() > 1 {
        l.set_max_width_chars(-1);
    }
}
