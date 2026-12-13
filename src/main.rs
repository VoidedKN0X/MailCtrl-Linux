// SPDX-License-Identifier: GPL-3.0-only
//! MailCtrl for Linux phones: your email over IMAP and SMTP, private and Google-free, on GTK4/libadwaita.

mod actions;
mod bg;
mod crypto;
mod data;
mod events;
mod http;
mod i18n;
mod mail;
mod rt;
mod theme;

pub const APP_ID: &str = "com.vknxworks.MailCtrl";

/// MailCtrl locked: decrypted things leave memory.
pub fn on_locked() {
    crypto::service::forget();
    mail::client::forget_bodies();
    mail::store::prune_attachments(5 * 60_000);
    if rt::rt().block_on(data::accounts::any_sealed()) {
        mail::client::close_all();
    }
}

fn main() {}
