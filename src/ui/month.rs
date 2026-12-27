// SPDX-License-Identifier: GPL-3.0-only
//! A month to pick a day from. GTK's own calendar takes its names from the C library, which on postmarketOS only knows
//! English, and with large text it is wider than the screen. The same file in every Ctrl app that needs it.
//!
//! style.css: .ctrl-month button { min-width: 0; min-height: 40px; padding: 0; border-radius: 12px; }
//!            .ctrl-month button.today { color: var(--accent-color); box-shadow: inset 0 0 0 1px currentColor; }
//!            .ctrl-month button.picked { background: var(--accent-bg-color); color: var(--accent-fg-color); }

use std::cell::RefCell;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

/// A date in the app's language, from a strftime pattern.
type Words = fn(&glib::DateTime, &str) -> String;

#[derive(Clone)]
pub struct Month(Rc<Inner>);

struct Inner {
    root: gtk::Box,
    title: gtk::Label,
    grid: gtk::Grid,
    /// The day that is picked, and the first day of the month on show.
    day: RefCell<glib::DateTime>,
    first: RefCell<glib::DateTime>,
    words: Words,
    today: String,
}

fn date(y: i32, m: i32, d: i32) -> Option<glib::DateTime> {
    glib::DateTime::from_local(y, m, d, 12, 0, 0.0).ok()
}

/// The 1st of the month that is `by` months from `d`'s.
fn first_of(d: &glib::DateTime, by: i32) -> Option<glib::DateTime> {
    let n = d.year() * 12 + d.month() - 1 + by;
    date(n.div_euclid(12), n.rem_euclid(12) + 1, 1)
}

/// How many days `d`'s month has.
fn days_in(d: &glib::DateTime) -> i32 {
    first_of(d, 1).and_then(|n| n.add_days(-1).ok()).map_or(28, |l| l.day_of_month())
}

/// What a screen reader says for a button, instead of the text on it.
fn named(b: &gtk::Button, name: &str) {
    b.reset_relation(gtk::AccessibleRelation::LabelledBy);
    b.update_property(&[gtk::accessible::Property::Label(name)]);
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

impl Month {
    /// `day` is picked at first; `arrows`: the names of the four of them (a year back, a month back, a month on, a year on);
    /// `today`: what a screen reader says with today's date.
    pub fn new(day: &glib::DateTime, words: Words, arrows: [&str; 4], today: &str) -> Month {
        let title = gtk::Label::builder().hexpand(true).wrap(true).justify(gtk::Justification::Center).css_classes(["heading"]).build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("ctrl-month");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let buttons = arrows.map(|name| {
            gtk::Button::builder().tooltip_text(name).css_classes(["flat"]).valign(gtk::Align::Center).width_request(40).build()
        });
        buttons[0].set_label("\u{ab}");
        buttons[1].set_icon_name("go-previous-symbolic");
        buttons[2].set_icon_name("go-next-symbolic");
        buttons[3].set_label("\u{bb}");
        for (b, name) in buttons.iter().zip(arrows) {
            named(b, name);
        }
        head.append(&buttons[0]);
        head.append(&buttons[1]);
        // (In large text there is no room for the month between the arrows: it stands above them.)
        if gtk::Settings::default().is_some_and(|s| s.gtk_xft_dpi() as f64 > 1.15 * 98304.0) {
            root.append(&title);
            head.append(&gtk::Box::builder().hexpand(true).build());
        } else {
            head.append(&title);
        }
        head.append(&buttons[2]);
        head.append(&buttons[3]);
        let grid = gtk::Grid::builder().column_homogeneous(true).row_spacing(2).build();
        root.append(&head);
        root.append(&grid);
        let day = date(day.year(), day.month(), day.day_of_month()).unwrap_or_else(|| day.clone());
        let first = first_of(&day, 0).unwrap_or_else(|| day.clone());
        let m = Month(Rc::new(Inner { root, title, grid, day: RefCell::new(day), first: RefCell::new(first), words, today: today.to_string() }));
        for (b, by) in buttons.iter().zip([-12, -1, 1, 12]) {
            let w = Rc::downgrade(&m.0);
            b.connect_clicked(move |_| {
                let Some(m) = w.upgrade().map(Month) else { return };
                let to = first_of(&m.0.first.borrow(), by);
                if let Some(to) = to {
                    m.0.first.replace(to);
                    m.draw();
                }
            });
        }
        m.draw();
        m
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.0.root
    }

    /// The day that is picked (at noon).
    pub fn date(&self) -> glib::DateTime {
        self.0.day.borrow().clone()
    }

    fn draw(&self) {
        let i = &self.0;
        while let Some(c) = i.grid.first_child() {
            i.grid.remove(&c);
        }
        let first = i.first.borrow().clone();
        i.title.set_label(&capital(&(i.words)(&first, "%B %Y")));
        // From Monday; one letter each, so that they fit in large text.
        let before = first.day_of_week() - 1;
        for n in 0..7 {
            let Ok(d) = first.add_days(n - before) else { continue };
            let name = (i.words)(&d, "%A");
            let l = gtk::Label::new(Some(&name.chars().take(1).flat_map(char::to_uppercase).collect::<String>()));
            l.add_css_class("dim-label");
            l.update_property(&[gtk::accessible::Property::Label(&name)]);
            i.grid.attach(&l, n, 0, 1, 1);
        }
        let today = glib::DateTime::now_local().ok().map(|d| d.ymd());
        let picked = i.day.borrow().ymd();
        for n in 1..=days_in(&first) {
            let Some(d) = date(first.year(), first.month(), n) else { continue };
            let b = gtk::Button::builder().label(n.to_string()).css_classes(["flat"]).hexpand(true).build();
            let name = (i.words)(&d, "%A %-d %B %Y");
            named(&b, &name);
            if today == Some(d.ymd()) {
                named(&b, &format!("{name}, {}", i.today));
                b.add_css_class("today");
            }
            if picked == d.ymd() {
                b.add_css_class("picked");
                b.update_state(&[gtk::accessible::State::Selected(Some(true))]);
            }
            let w = Rc::downgrade(&self.0);
            b.connect_clicked(move |b| {
                let Some(m) = w.upgrade() else { return };
                let mut c = m.grid.first_child();
                while let Some(x) = c {
                    x.remove_css_class("picked");
                    if x.is::<gtk::Button>() {
                        x.update_state(&[gtk::accessible::State::Selected(Some(false))]);
                    }
                    c = x.next_sibling();
                }
                b.add_css_class("picked");
                b.update_state(&[gtk::accessible::State::Selected(Some(true))]);
                m.day.replace(d.clone());
            });
            let at = before + n - 1;
            i.grid.attach(&b, at % 7, 1 + at / 7, 1, 1);
        }
        // Always six rows, or the arrows would move away under a finger that taps several times.
        for row in (before + days_in(&first) - 1) / 7 + 1..6 {
            let b = gtk::Button::builder().label("0").css_classes(["flat"]).opacity(0.0).can_target(false).can_focus(false).build();
            b.update_state(&[gtk::accessible::State::Hidden(true)]);
            i.grid.attach(&b, 0, 1 + row, 1, 1);
        }
    }
}

#[cfg(test)]
mod month_tests {
    use super::*;

    #[test]
    fn months_and_their_days() {
        let of = |y, m, d| date(y, m, d).unwrap();
        assert_eq!(first_of(&of(2026, 12, 27), 1).unwrap().ymd(), (2027, 1, 1));
        assert_eq!(first_of(&of(2026, 1, 31), -1).unwrap().ymd(), (2025, 12, 1));
        assert_eq!(first_of(&of(2028, 2, 29), -12).unwrap().ymd(), (2027, 2, 1));
        assert_eq!(first_of(&of(2026, 12, 27), 12).unwrap().ymd(), (2027, 12, 1));
        assert_eq!(days_in(&of(2028, 2, 10)), 29);
        assert_eq!(days_in(&of(2026, 2, 10)), 28);
        assert_eq!(days_in(&of(2026, 12, 1)), 31);
        assert_eq!(capital("décembre 2026"), "Décembre 2026");
    }
}
