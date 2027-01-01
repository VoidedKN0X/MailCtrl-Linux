// SPDX-License-Identifier: GPL-3.0-only
//! Picking a time for "Send later" and "Snooze" (WhenPicker.kt): the ready-made times, or a date and time.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::data::later::{self, Preset};
use crate::i18n::{f, t};
use crate::ui::number;
use crate::ui::widgets::*;
use crate::ui::window::Window;

pub fn pick(win: &Window, title: &str, on_pick: impl Fn(i64) + 'static) {
    let on_pick: Rc<dyn Fn(i64)> = Rc::new(on_pick);
    let mut acts: Vec<(&str, &str, Rc<dyn Fn()>)> = vec![];
    let labels: Vec<String> = later::presets()
        .iter()
        .map(|(p, ms)| {
            let l = match p {
                Preset::LaterToday => t("Later today"),
                Preset::ThisEvening => t("This evening"),
                Preset::TomorrowMorning => t("Tomorrow morning"),
                Preset::NextWeek => t("Next week"),
            };
            format!("{l}  ·  {}", crate::ui::fmt::short_when(*ms))
        })
        .collect();
    for ((_, ms), text) in later::presets().into_iter().zip(labels.into_iter().map(|s| &*Box::leak(s.into_boxed_str()))) {
        let f = on_pick.clone();
        acts.push(("mailctrl-schedule-symbolic", text, Rc::new(move || f(ms))));
    }
    let (w, f) = (win.clone(), on_pick.clone());
    acts.push(("x-office-calendar-symbolic", t("Pick a date and time"), Rc::new(move || custom(&w, f.clone()))));
    crate::ui::list::action_sheet(win, title, None, acts);
}

fn custom(win: &Window, on_pick: Rc<dyn Fn(i64)>) {
    let now = glib::DateTime::now_local().unwrap();
    let soon = now.add_hours(1).unwrap_or(now.clone());
    let b = vbox(12);
    let cal = super::month::Month::new(&now, crate::i18n::format_date, [t("Previous year"), t("Previous month"), t("Next month"), t("Next year")], t("Today"));
    b.append(cal.widget());
    let row = hbox(8);
    row.set_halign(gtk::Align::Center);
    let (hour, h) = number::clock(0.0, 23.0, soon.hour() as f64);
    let (minute, m) = number::clock(0.0, 59.0, 0.0);
    // ("+" and "-" go by five minutes; any minute can be typed.)
    minute.set_increments(5.0, 10.0);
    // (GTK's own field opens no keyboard when it is tapped.)
    super::passing::by(&hour);
    super::passing::by(&minute);
    row.append(&hour);
    row.append(&gtk::Label::builder().label(":").css_classes(["title-2"]).build());
    row.append(&minute);
    b.append(&row);
    let err = label("", &["error", "caption"]);
    b.append(&err);
    let d = adw::AlertDialog::new(Some(t("Pick a date and time")), None);
    d.set_extra_child(Some(&b));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("OK"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_close_response("cancel");
    d.set_prefer_wide_layout(false);
    for field in [&h, &m] {
        let (h, m, err, d) = (h.clone(), m.clone(), err.clone(), d.downgrade());
        field.on_change(move || {
            let time = number::time(&h, &m);
            err.set_label(&match &time {
                Ok(_) => String::new(),
                Err(typed) => f("There is no time {time}.", &[("time", typed)]),
            });
            if let Some(d) = d.upgrade() {
                d.set_response_enabled("ok", time.is_ok());
            }
        });
    }
    let w = win.clone();
    d.connect_response(None, move |d, r| {
        let ("ok", Ok((hour, minute))) = (r, number::time(&h, &m)) else { return };
        let day = cal.date();
        let at = glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), hour as i32, minute as i32, 0.0).ok().map(|x| x.to_unix() * 1000).unwrap_or(0);
        if at < crate::mail::now_ms() + 60_000 {
            err.set_label(t("Pick a time at least a minute from now."));
            d.present(Some(w.widget()));
            return;
        }
        on_pick(at);
    });
    d.present(Some(win.widget()));
}
