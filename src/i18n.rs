// SPDX-License-Identifier: GPL-3.0-only
//! Translations: English, Dutch, French and German, following the phone's language
//! (as on Android). The tables come from the Android app's strings, compiled in.

use std::collections::HashMap;
use std::sync::OnceLock;

static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();

fn language() -> &'static str {
    for name in gtk::glib::language_names() {
        let n = name.as_str();
        for l in ["nl", "fr", "de"] {
            if n == l || n.starts_with(&format!("{l}_")) {
                return l;
            }
        }
        if n.starts_with("en") || n == "C" {
            return "en";
        }
    }
    "en"
}

fn table() -> &'static HashMap<&'static str, &'static str> {
    TABLE.get_or_init(|| {
        let src = match language() {
            "nl" => include_str!("../data/i18n/nl.json"),
            "fr" => include_str!("../data/i18n/fr.json"),
            "de" => include_str!("../data/i18n/de.json"),
            _ => "{}",
        };
        let map: HashMap<String, String> = serde_json::from_str(src).unwrap_or_default();
        map.into_iter().map(|(k, v)| (&*Box::leak(k.into_boxed_str()), &*Box::leak(v.into_boxed_str()))).collect()
    })
}

/// The text in the phone's language.
pub fn t(s: &'static str) -> &'static str {
    table().get(s).copied().unwrap_or(s)
}

/// A translated sentence with values: `{name}` placeholders, filled by name.
pub fn f(template: &'static str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = t(template).to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), &value.to_string());
    }
    out
}

/// A counted sentence: [one] for 1 (and 0 in French), [other] otherwise. `{n}` is filled with [count].
pub fn plural(count: i64, one: &'static str, other: &'static str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let single = count == 1 || (count == 0 && language() == "fr");
    let mut out = f(if single { one } else { other }, args);
    out = out.replace("{n}", &count.to_string());
    out
}

/// The UI language: "en", "nl", "fr" or "de".
pub fn lang() -> &'static str {
    static L: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    L.get_or_init(language)
}

/// A date in the phone's language: GLib's %a, %A, %b and %B come from the C library, which on
/// postmarketOS (musl) only knows English, so the names come from here.
pub fn format_date(d: &gtk::glib::DateTime, fmt: &str) -> String {
    const DAYS: [[&str; 7]; 4] = [
        ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"],
        ["maandag", "dinsdag", "woensdag", "donderdag", "vrijdag", "zaterdag", "zondag"],
        ["lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche"],
        ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"],
    ];
    const DAYS_SHORT: [[&str; 7]; 4] = [
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
        ["ma", "di", "wo", "do", "vr", "za", "zo"],
        ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."],
        ["Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa.", "So."],
    ];
    const MONTHS: [[&str; 12]; 4] = [
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"],
        ["januari", "februari", "maart", "april", "mei", "juni", "juli", "augustus", "september", "oktober", "november", "december"],
        ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"],
        ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"],
    ];
    const MONTHS_SHORT: [[&str; 12]; 4] = [
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
        ["jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec"],
        ["janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc."],
        ["Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.", "Dez."],
    ];
    let l = match lang() {
        "nl" => 1,
        "fr" => 2,
        "de" => 3,
        _ => 0,
    };
    let wd = (d.day_of_week().clamp(1, 7) - 1) as usize;
    let mo = (d.month().clamp(1, 12) - 1) as usize;
    let mut out = String::new();
    let mut rest = fmt;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        // GLib's modifiers (%-d, %_H, %Ob, …) go with the conversion after them.
        let mut spec_len = rest[i + 1..].chars().next().map(char::len_utf8).unwrap_or(0);
        if rest[i + 1..].starts_with(['-', '_', '0', 'O', 'E']) {
            spec_len += rest[i + 2..].chars().next().map(char::len_utf8).unwrap_or(0);
        }
        let full = &rest[i + 1..i + 1 + spec_len];
        let spec = full.chars().last();
        let name = match spec {
            Some('a') => Some(DAYS_SHORT[l][wd]),
            Some('A') => Some(DAYS[l][wd]),
            Some('b') => Some(MONTHS_SHORT[l][mo]),
            Some('B') => Some(MONTHS[l][mo]),
            _ => None,
        };
        match (name, spec) {
            (Some(n), _) => out.push_str(n),
            // GLib pads %e with a figure space (U+2007), which shows as a wide gap.
            (None, Some('e')) if full == "e" => out.push_str(&d.day_of_month().to_string()),
            (None, Some(_)) => out.push_str(&d.format(&format!("%{full}")).map(|s| s.to_string()).unwrap_or_default()),
            (None, None) => out.push('%'),
        }
        rest = &rest[i + 1 + spec_len..];
    }
    out.push_str(rest);
    out
}

/// A date in figures, in the order and with the separator of the phone's language (GLib's %x is
/// the C library's, which on musl is always the American month/day/year).
pub fn numeric_date(d: &gtk::glib::DateTime) -> String {
    let fmt = match lang() {
        "nl" => "%d-%m-%Y",
        "de" => "%d.%m.%Y",
        _ => "%d/%m/%Y",
    };
    d.format(fmt).map(|s| s.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod date_tests {
    #[test]
    fn formats_dates() {
        let d = gtk::glib::DateTime::from_utc(2026, 12, 14, 9, 5, 0.0).unwrap();
        // English (tests run in English): names from the table, the rest from GLib.
        assert_eq!(super::format_date(&d, "%a %e %b %Y, %H:%M"), "Mon 14 Dec 2026, 09:05");
        let d9 = gtk::glib::DateTime::from_utc(2026, 12, 9, 9, 5, 0.0).unwrap();
        assert_eq!(super::format_date(&d9, "%a %e %b").replace("  ", " "), "Wed 9 Dec");
        // Never the C library's American month/day/year.
        assert_eq!(super::numeric_date(&d9), "09/12/2026");
    }
}
