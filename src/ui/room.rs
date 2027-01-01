// SPDX-License-Identifier: GPL-3.0-only
//! On its side with the keyboard open, a phone's window is only about 200 px high. The floating tab bar would then lie over
//! the search field you are typing in, and below the header, the field and its chips nothing of the list would be left. So the
//! bar and the chips step aside while the window is that low. (Not as a step of the window, an AdwBreakpoint: that takes the
//! cursor out of the field.) And a list above a field at the bottom gives its room away: it asks for the height of its own
//! scrollbar, about 54 px, and that pushed the field out of the window.
use adw::prelude::*;
use gtk::glib;
use std::cell::Cell;
use std::rc::Rc;

/// Lower than this only with the keyboard open: a phone on its side has about 355.
pub const LOW: i32 = 260;

/// `w` is only there while the window has room, or while someone types in it.
#[allow(dead_code)]
pub fn only_with(win: &adw::ApplicationWindow, w: &impl IsA<gtk::Widget>) {
    watch(win, w.as_ref(), |w, room| {
        let typing = || w.root().and_then(|r| r.focus()).is_some_and(|f| f.is::<gtk::Text>() && f.is_ancestor(w));
        w.set_visible(room || typing());
    });
}

/// The floating tab bar, whose visibility says already whether the tabs are in the header: it isn't drawn or tapped meanwhile.
#[allow(dead_code)]
pub fn bar(win: &adw::ApplicationWindow, bar: &impl IsA<gtk::Widget>) {
    watch(win, bar.as_ref(), |b, room| b.set_child_visible(room));
}

/// A list (or a row of files) that stands in one column with the field you type in: while the window is low it may get smaller
/// than its scrollbar, which isn't drawn meanwhile. It still scrolls.
#[allow(dead_code)]
pub fn gives(win: &adw::ApplicationWindow, list: &gtk::ScrolledWindow) {
    watch(win, list.upcast_ref(), |w, room| {
        if let Some(list) = w.downcast_ref::<gtk::ScrolledWindow>() {
            list.set_vscrollbar_policy(if room { gtk::PolicyType::Automatic } else { gtk::PolicyType::External });
        }
    });
}

fn watch(win: &adw::ApplicationWindow, w: &gtk::Widget, f: fn(&gtk::Widget, bool)) {
    let w = w.downgrade();
    let start = move |win: &adw::ApplicationWindow| {
        let Some(s) = win.surface() else { return };
        let (w, before, id) = (w.clone(), Rc::new(Cell::new(true)), Rc::new(Cell::new(None::<glib::SignalHandlerId>)));
        let (own, before2, w2) = (id.clone(), before.clone(), w.clone());
        let handler = s.connect_layout(move |s, _, height| {
            if w2.upgrade().is_none() {
                // (The page it was on is closed.)
                if let Some(id) = own.take() {
                    s.disconnect(id);
                }
                return;
            }
            let room = height >= LOW;
            if before2.replace(room) != room {
                let w = w2.clone();
                glib::idle_add_local_once(move || {
                    if let Some(w) = w.upgrade() {
                        f(&w, room);
                    }
                });
            }
        });
        id.set(Some(handler));
        // (A page that opens while the keyboard is there already.)
        if (1..LOW).contains(&s.height()) {
            before.set(false);
            if let Some(w) = w.upgrade() {
                f(&w, false);
            }
        }
    };
    if win.surface().is_some() {
        start(win);
    } else {
        win.connect_realize(start);
    }
}

/// What the window shows, for `win.set_content`: it never asks for more height than the window's own least height. A window that
/// asks for more than the phone has gets it, and its lower end lies under the keyboard; and since its height is then the one
/// it asked for, nothing above would step aside.
#[allow(dead_code)]
pub fn whole(child: &impl IsA<gtk::Widget>) -> adw::Bin {
    let bin = adw::Bin::builder().child(child).overflow(gtk::Overflow::Hidden).build();
    bin.set_layout_manager(Some(glib::Object::new::<Whole>()));
    bin
}

glib::wrapper! {
    pub struct Whole(ObjectSubclass<whole_imp::Whole>) @extends gtk::LayoutManager;
}

mod whole_imp {
    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct Whole {
        /// For the tests: a look at the page is on its way.
        #[cfg(feature = "testhooks")]
        looks: std::cell::Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Whole {
        const NAME: &'static str = "CtrlWhole";
        type Type = super::Whole;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Whole {}

    impl LayoutManagerImpl for Whole {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, w: &gtk::Widget, o: gtk::Orientation, size: i32) -> (i32, i32, i32, i32) {
            let Some(c) = w.first_child() else { return (0, 0, -1, -1) };
            if o == gtk::Orientation::Vertical {
                return (0, c.measure(o, size).1, -1, -1);
            }
            // (The width it needs at all, whatever the height: with less height than it asks for it would say more.)
            let m = c.measure(o, -1);
            (m.0, m.1, -1, -1)
        }

        fn allocate(&self, w: &gtk::Widget, width: i32, height: i32, _: i32) {
            let Some(c) = w.first_child() else { return };
            let least = c.measure(gtk::Orientation::Vertical, width).0;
            #[cfg(feature = "testhooks")]
            if least > height && !self.looks.replace(true) {
                self.look(&c);
            }
            c.allocate(width, height.max(least), -1, None);
        }
    }

    // For the tests: GTK says nothing any more when a page asks for more height than the window has, so this does,
    // when it still does so after what steps aside is away.
    #[cfg(feature = "testhooks")]
    impl Whole {
        fn look(&self, c: &gtk::Widget) {
            let (me, c) = (self.obj().downgrade(), c.downgrade());
            glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
                let (Some(me), Some(c)) = (me.upgrade(), c.upgrade()) else { return };
                me.imp().looks.set(false);
                let Some(w) = c.parent().filter(|w| w.is_mapped()) else { return };
                let least = c.measure(gtk::Orientation::Vertical, w.width()).0;
                if least > w.height() {
                    eprintln!("TEST high: {} asks {least} of {} at {}", page(&c).unwrap_or_default(), w.height(), w.width());
                }
            });
        }
    }

    /// The title of the page in front, or "lock" when no page is shown.
    #[cfg(feature = "testhooks")]
    fn page(w: &gtk::Widget) -> Option<String> {
        use adw::prelude::*;
        let mut todo = vec![w.clone()];
        while let Some(w) = todo.pop() {
            if let Some(n) = w.downcast_ref::<adw::NavigationView>() {
                return Some(match n.visible_page() {
                    Some(p) if n.is_mapped() => format!("\"{}\"", p.title()),
                    _ => "lock".into(),
                });
            }
            let mut c = w.first_child();
            while let Some(x) = c {
                c = x.next_sibling();
                todo.push(x);
            }
        }
        None
    }
}
