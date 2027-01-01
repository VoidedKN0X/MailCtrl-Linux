// SPDX-License-Identifier: GPL-3.0-only
//! Dates, sizes and avatars as MailCtrl shows them (Mail.kt shortTime/fullTime, Avatar).

use gtk::glib;
use gtk::prelude::*;

use crate::i18n::{f, plural, t};

fn local(ms: i64) -> Option<glib::DateTime> {
    glib::DateTime::from_unix_local(ms / 1000).ok()
}

/// The time today, the day this year, the date otherwise ("14:05", "13 Dec", "13/12/2025").
pub fn short_time(ms: i64) -> String {
    let (Some(d), Ok(now)) = (local(ms), glib::DateTime::now_local()) else { return String::new() };
    if d.year() == now.year() && d.day_of_year() == now.day_of_year() {
        d.format("%H:%M").map(|s| s.to_string()).unwrap_or_default()
    } else if d.year() == now.year() {
        crate::i18n::format_date(&d, "%e %b").trim().to_string()
    } else {
        crate::i18n::numeric_date(&d)
    }
}

/// The full date and time ("Sat 13 Dec 2026, 14:05").
pub fn full_time(ms: i64) -> String {
    local(ms).map(|d| crate::i18n::format_date(&d, "%a %e %b %Y, %H:%M").replace("  ", " ")).unwrap_or_default()
}

/// A time to come, short ("Mon 15 Dec, 08:00", "today 18:00").
pub fn short_when(ms: i64) -> String {
    let (Some(d), Ok(now)) = (local(ms), glib::DateTime::now_local()) else { return String::new() };
    if d.year() == now.year() && d.day_of_year() == now.day_of_year() {
        return d.format("%H:%M").map(|s| s.to_string()).unwrap_or_default();
    }
    crate::i18n::format_date(&d, "%a %e %b, %H:%M").replace("  ", " ")
}

/// "5 minutes ago", "2 hours ago", or the date.
pub fn relative(ms: i64) -> String {
    let secs = (crate::mail::now_ms() - ms) / 1000;
    if secs < 60 {
        t("just now").to_string()
    } else if secs < 3600 {
        plural(secs / 60, "{n} minute ago", "{n} minutes ago", &[])
    } else if secs < 86_400 {
        plural(secs / 3600, "{n} hour ago", "{n} hours ago", &[])
    } else {
        short_time(ms)
    }
}

/// An attachment's size; the server reports the encoded size, about a third more than the file.
pub fn size(bytes: i64) -> String {
    if bytes < 0 {
        return String::new();
    }
    let b = bytes as f64;
    if b < 1024.0 {
        f("{n} B", &[("n", &bytes)])
    } else if b < 1024.0 * 1024.0 {
        f("{n} KB", &[("n", &format!("{:.0}", b / 1024.0))])
    } else {
        f("{n} MB", &[("n", &decimal(&format!("{:.1}", b / 1024.0 / 1024.0)))])
    }
}

/// A number with the phone's decimal mark ("1,5" in Dutch, French and German).
pub fn decimal(s: &str) -> String {
    if crate::i18n::lang() == "en" { s.to_string() } else { s.replace('.', ",") }
}

/// The encoded size of an attachment as the file's size.
pub fn attachment_size(encoded: i64) -> String {
    if encoded < 0 { String::new() } else { size(encoded * 3 / 4) }
}

/// The first letter of a name or address, for its avatar.
pub fn initial(name: &str) -> String {
    name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into())
}

/// An avatar: the first letter on a steady colour picked from [key].
pub fn avatar(name: &str, key: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(initial(name)).css_classes(["avatar", class]).halign(gtk::Align::Center).valign(gtk::Align::Start).build();
    l.add_css_class(&format!("av{}", crate::data::accounts::color_index_for_key(key)));
    l
}
