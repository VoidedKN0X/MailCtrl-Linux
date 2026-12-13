// SPDX-License-Identifier: GPL-3.0-only
//! The Ctrl building blocks (Ctrl.kt, Ui.kt): grouped rows, switches, choices, cards, chips,
//! dialogs and bottom sheets, on libadwaita.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::i18n::t;

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().label(text).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).xalign(0.0).build();
    for c in classes {
        l.add_css_class(c);
    }
    l
}

pub fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

/// A page's scrolling column, clamped to a readable width, with room for the tab bar.
pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let clamp = adw::Clamp::builder().maximum_size(640).child(child).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&clamp).build()
}

pub fn column() -> gtk::Box {
    let b = vbox(12);
    b.set_margin_start(12);
    b.set_margin_end(12);
    b.set_margin_top(8);
    b.set_margin_bottom(24);
    b
}

pub fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

pub fn group(title: Option<&str>, footer: Option<&str>) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    if let Some(t) = title {
        g.set_title(&glib::markup_escape_text(t));
    }
    if let Some(f) = footer {
        let l = label(f, &["dim-label", "caption"]);
        l.set_margin_top(8);
        l.set_margin_start(6);
        l.set_margin_end(6);
        g.add(&l);
    }
    g
}

fn icon(row: &adw::ActionRow, name: Option<&str>, class: Option<&str>) {
    if let Some(n) = name {
        let i = gtk::Image::from_icon_name(n);
        if let Some(c) = class {
            i.add_css_class(c);
        }
        row.add_prefix(&i);
    }
}

/// A row: title, subtitle, optional icon; [on] makes it tappable (with a chevron when [chevron]).
pub fn row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>) -> adw::ActionRow {
    let r = adw::ActionRow::builder().title(glib::markup_escape_text(title)).use_markup(true).build();
    r.set_title_lines(0);
    if let Some(s) = subtitle.filter(|s| !s.is_empty()) {
        r.set_subtitle(&glib::markup_escape_text(s));
        r.set_subtitle_lines(0);
    }
    icon(&r, icon_name, None);
    r
}

pub fn row_tinted(title: &str, subtitle: Option<&str>, icon_name: &str, class: &str) -> adw::ActionRow {
    let r = row(title, subtitle, None);
    icon(&r, Some(icon_name), Some(class));
    r
}

pub fn nav_row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>, on: impl Fn() + 'static) -> adw::ActionRow {
    let r = row(title, subtitle, icon_name);
    r.set_activatable(true);
    r.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    r.connect_activated(move |_| on());
    r
}

pub fn action_row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>, on: impl Fn() + 'static) -> adw::ActionRow {
    let r = row(title, subtitle, icon_name);
    r.set_activatable(true);
    r.connect_activated(move |_| on());
    r
}

pub fn danger_row(title: &str, subtitle: Option<&str>, icon_name: &str, on: impl Fn() + 'static) -> adw::ActionRow {
    let r = row_tinted(title, subtitle, icon_name, "error");
    r.add_css_class("error");
    r.set_activatable(true);
    r.connect_activated(move |_| on());
    r
}

/// A switch row that only calls [on] when the user flips it (not when set from code).
pub fn switch_row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>, active: bool, on: impl Fn(bool) + 'static) -> adw::SwitchRow {
    let r = adw::SwitchRow::builder().title(glib::markup_escape_text(title)).active(active).build();
    r.set_title_lines(0);
    if let Some(s) = subtitle.filter(|s| !s.is_empty()) {
        r.set_subtitle(&glib::markup_escape_text(s));
        r.set_subtitle_lines(0);
    }
    if let Some(n) = icon_name {
        r.add_prefix(&gtk::Image::from_icon_name(n));
    }
    r.connect_active_notify(move |r| {
        if r.widget_name() != "quiet" {
            on(r.is_active());
        }
    });
    r
}

/// Sets a switch without calling its handler.
pub fn set_quietly(r: &adw::SwitchRow, on: bool) {
    r.set_widget_name("quiet");
    r.set_active(on);
    r.set_widget_name("");
}

/// A choice from a list (GroupChoice): shows the current one, picks from a popover list.
pub fn choice_row<T: Clone + PartialEq + 'static>(title: &str, options: Vec<(T, String)>, selected: Option<T>, icon_name: Option<&str>, on: impl Fn(T) + 'static) -> adw::ComboRow {
    let names: Vec<&str> = options.iter().map(|(_, n)| n.as_str()).collect();
    let model = gtk::StringList::new(&names);
    let r = adw::ComboRow::builder().title(glib::markup_escape_text(title)).model(&model).build();
    r.set_title_lines(0);
    if let Some(n) = icon_name {
        r.add_prefix(&gtk::Image::from_icon_name(n));
    }
    let idx = selected.and_then(|s| options.iter().position(|(v, _)| *v == s)).unwrap_or(gtk::INVALID_LIST_POSITION as usize);
    r.set_selected(idx as u32);
    r.connect_selected_notify(move |r| {
        if let Some((v, _)) = options.get(r.selected() as usize) {
            on(v.clone());
        }
    });
    r
}

/// A row of filter chips (toggle buttons), one selected.
pub fn chips<T: Clone + PartialEq + 'static>(items: Vec<(T, String)>, selected: Option<T>, on: impl Fn(T) + 'static) -> gtk::ScrolledWindow {
    let b = chip_row(items, selected, on);
    gtk::ScrolledWindow::builder().child(&b).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build()
}

/// The chips without their own scrolling.
pub fn chip_row<T: Clone + PartialEq + 'static>(items: Vec<(T, String)>, selected: Option<T>, on: impl Fn(T) + 'static) -> gtk::Box {
    let b = hbox(8);
    let on = Rc::new(on);
    let mut first: Option<gtk::ToggleButton> = None;
    for (v, name) in items {
        let tb = gtk::ToggleButton::builder().label(&name).css_classes(["chip"]).build();
        if let Some(f) = &first {
            tb.set_group(Some(f));
        } else {
            first = Some(tb.clone());
        }
        tb.set_active(selected.as_ref() == Some(&v));
        let on = on.clone();
        tb.connect_toggled(move |b| {
            if b.is_active() {
                on(v.clone());
            }
        });
        b.append(&tb);
    }
    b
}

pub fn pill(text: &str, suggested: bool, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = gtk::Button::builder().label(text).css_classes(["pill"]).build();
    if suggested {
        b.add_css_class("suggested-action");
    }
    b.connect_clicked(on);
    b
}

pub fn button(text: &str, icon_name: Option<&str>, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = match icon_name {
        Some(i) => {
            let c = adw::ButtonContent::builder().label(text).icon_name(i).build();
            gtk::Button::builder().child(&c).build()
        }
        None => gtk::Button::with_label(text),
    };
    b.connect_clicked(on);
    b
}

pub fn flat(text: &str, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = gtk::Button::builder().label(text).css_classes(["flat"]).build();
    b.connect_clicked(on);
    b
}

/// A box of buttons that wraps to the next line.
pub fn flow() -> gtk::FlowBox {
    gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).column_spacing(8).row_spacing(8).homogeneous(false).max_children_per_line(4).build()
}

pub fn code(text: &str, remove: bool) -> gtk::Label {
    let l = label(text, &["code"]);
    if remove {
        l.add_css_class("remove");
    }
    l.set_selectable(true);
    l
}

pub fn spinner() -> adw::Spinner {
    let s = adw::Spinner::new();
    s.set_size_request(32, 32);
    s.set_halign(gtk::Align::Center);
    s.set_margin_top(32);
    s
}

pub fn empty(icon_name: &str, title: &str, body: &str) -> adw::StatusPage {
    adw::StatusPage::builder().icon_name(icon_name).title(title).description(glib::markup_escape_text(body)).vexpand(true).build()
}

/// A confirmation dialog (ConfirmDialog in Ui.kt).
pub fn confirm(parent: &impl IsA<gtk::Widget>, title: &str, body: &str, confirm_label: &str, danger: bool, on: impl Fn() + 'static) {
    let d = adw::AlertDialog::new(Some(title), Some(body));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", confirm_label)]);
    d.set_response_appearance("ok", if danger { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested });
    d.set_default_response(Some("cancel"));
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            on();
        }
    });
    d.present(Some(parent));
    auto_respond(&d);
}

/// A bottom sheet on the phone (CtrlSheet): a dialog with a title and scrolling content.
pub fn sheet(parent: &impl IsA<gtk::Widget>, title: &str, content: &impl IsA<gtk::Widget>) -> adw::Dialog {
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    hb.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    tv.add_top_bar(&hb);
    let s = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).child(content).build();
    tv.set_content(Some(&s));
    let d = adw::Dialog::builder().child(&tv).content_width(480).build();
    d.present(Some(parent));
    d
}

pub fn entry_row(title: &str, text: &str) -> adw::EntryRow {
    let e = adw::EntryRow::builder().title(title).text(text).build();
    e
}

/// A multi-line text field with a title and a note below (the DNS server lists, client IDs).
pub fn text_area(text: &str, mono: bool, min_lines: i32) -> (gtk::Frame, gtk::TextView) {
    let tv = gtk::TextView::builder().wrap_mode(gtk::WrapMode::WordChar).top_margin(10).bottom_margin(10).left_margin(12).right_margin(12).accepts_tab(false).build();
    tv.buffer().set_text(text);
    if mono {
        tv.add_css_class("mono");
    }
    tv.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::LOWERCASE);
    tv.set_size_request(-1, min_lines * 22 + 20);
    let fr = gtk::Frame::builder().child(&tv).css_classes(["card"]).build();
    (fr, tv)
}

pub fn text_of(tv: &gtk::TextView) -> String {
    let b = tv.buffer();
    b.text(&b.start_iter(), &b.end_iter(), false).to_string()
}

/// Opens a link in the browser (doesn't count as leaving for the app lock).
pub fn open_uri(parent: &impl IsA<gtk::Window>, uri: &str) {
    crate::data::lock::expect_return();
    gtk::UriLauncher::new(uri).launch(Some(parent), gtk::gio::Cancellable::NONE, |_| {});
}

pub fn copy(text: &str) {
    if let Some(d) = gtk::gdk::Display::default() {
        d.clipboard().set_text(text);
    }
}

/// A short label that never wraps (numbers next to a row).
pub fn nowrap(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    for c in classes {
        l.add_css_class(c);
    }
    l
}

/// For checking flows on a device: MAILCTRL_AUTO=ok answers the next dialog with "ok" after 3 seconds.
pub fn auto_respond(d: &adw::AlertDialog) {
    if std::env::var("MAILCTRL_AUTO").as_deref() != Ok("ok") {
        return;
    }
    unsafe { std::env::remove_var("MAILCTRL_AUTO") };
    let d = d.clone();
    glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
        d.emit_by_name::<()>("response", &[&"ok"]);
        d.close();
    });
}
