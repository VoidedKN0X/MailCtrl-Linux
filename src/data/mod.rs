// SPDX-License-Identifier: GPL-3.0-only
//! What MailCtrl keeps on the phone.

pub mod addressbook;
pub mod accounts;
pub mod away;
pub mod backup;
pub mod cache;
pub mod draft_files;
pub mod drafts;
pub mod filters;
pub mod later;
pub mod lists;
pub mod fprint;
pub mod guard;
pub mod lock;
#[allow(dead_code)]
pub mod lockstate;
pub mod pending;
pub mod pgpkeys;
pub mod prefs;
pub mod reset;
pub mod save_as;
pub mod secret;
pub mod smimecerts;
pub mod unopened;

pub(crate) use crate::intact;

use std::path::PathBuf;

/// ~/.local/share/mailctrl: lists, copies of messages and other sealed files.
pub fn data_dir() -> PathBuf {
    gtk::glib::user_data_dir().join("mailctrl")
}

/// ~/.config/mailctrl: settings and accounts (no secrets).
pub fn config_dir() -> PathBuf {
    gtk::glib::user_config_dir().join("mailctrl")
}

/// ~/.cache/mailctrl: attachment files written to open or save them.
pub fn cache_dir() -> PathBuf {
    gtk::glib::user_cache_dir().join("mailctrl")
}

/// ~/.local/share/mailctrl/sealed: what is encrypted with the data key.
pub fn sealed_dir() -> PathBuf {
    data_dir().join("sealed")
}

/// No account is left, or everything was erased: what was kept of files that couldn't be read goes too.
pub fn forget_unreadable() {
    for d in [config_dir(), data_dir(), sealed_dir()] {
        intact::forget(&d);
    }
}
