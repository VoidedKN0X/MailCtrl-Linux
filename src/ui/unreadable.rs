// SPDX-License-Identifier: GPL-3.0-only
//! Says once what of the app's own files couldn't be read (intact.rs). Shared by the Ctrl apps for Linux
//! (~/ctrl-tools/linux-shared/unreadable.rs).
//!
//! From the window only, when its first page shows. Behind the app lock the message waits like any dialog
//! (cover.rs). [what]: each file with what it is, in words; only those that couldn't be read are named.

use std::path::PathBuf;

use adw::prelude::*;

use crate::i18n::t;
use crate::intact;

pub fn tell(win: &impl IsA<gtk::Widget>, what: &[(PathBuf, &str)]) {
    let mut dirs: Vec<_> = what.iter().filter_map(|(p, _)| p.parent()).collect();
    dirs.sort();
    dirs.dedup();
    // (Every folder's note is taken, also after the first.)
    if dirs.into_iter().filter(|d| intact::take_notice(d)).count() == 0 {
        return;
    }
    let mut lines: Vec<&str> = what.iter().filter(|(p, _)| !intact::complete(p)).map(|(_, l)| *l).collect();
    lines.push(t("What couldn't be read was not deleted."));
    let d = adw::AlertDialog::new(Some(t("Something saved couldn't be read")), Some(&lines.join("\n\n")));
    d.add_response("ok", t("OK"));
    d.present(Some(win));
}
