// SPDX-License-Identifier: GPL-3.0-only
//! A sheet as high as what is in it (the same file in every Ctrl app that has it).
//!
//! A dialog with a content width keeps the height it opened with: rows added after that, even in the
//! same step, ended up below the edge of the screen, with one row in sight. libadwaita measures again
//! only when the dialog follows its content, and then it follows the width too.

use adw::prelude::*;

/// Call it once the dialog has its child. `width`: how wide it is where there is room for it; a phone
/// gives it the whole width.
pub fn follow(d: &adw::Dialog, width: i32) {
    let Some(child) = d.child() else { return };
    d.set_child(None::<&gtk::Widget>);
    // Nothing to see, no size it needs: it only says how wide the dialog would like to be.
    let wish = gtk::Picture::builder().paintable(&gtk::gdk::Paintable::new_empty(width, 1)).can_shrink(true).can_target(false).valign(gtk::Align::Start).accessible_role(gtk::AccessibleRole::Presentation).build();
    let o = gtk::Overlay::builder().child(&child).build();
    o.add_overlay(&wish);
    o.set_measure_overlay(&wish, true);
    d.set_child(Some(&o));
    d.set_follows_content_size(true);
}
