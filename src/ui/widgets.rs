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
    // Android's 20 gutter on both sides.
    b.set_margin_start(20);
    b.set_margin_end(20);
    b.set_margin_top(8);
    b.set_margin_bottom(24);
    b
}

pub fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
        crate::ui::release::removed(&c);
    }
}

pub fn group(title: Option<&str>, footer: Option<&str>) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    if let Some(t) = title {
        // SectionLabel: mono, upper case, in the muted tone.
        g.set_title(&glib::markup_escape_text(&t.to_uppercase()));
        wrap_title(g.upcast_ref());
    }
    g.add_css_class("ctrl-group");
    if let Some(f) = footer {
        let l = label(f, &["dim-label", "caption"]);
        l.set_margin_top(8);
        l.set_margin_start(6);
        l.set_margin_end(6);
        g.add(&l);
    }
    g
}

/// A long heading goes over two lines (GTK's own cuts it off with "…").
fn wrap_title(w: &gtk::Widget) {
    let mut c = w.first_child();
    while let Some(ch) = c {
        match ch.downcast_ref::<gtk::Label>() {
            Some(l) if l.has_css_class("heading") => {
                l.set_ellipsize(gtk::pango::EllipsizeMode::None);
                l.set_wrap(true);
                l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            }
            Some(_) => {}
            None => wrap_title(&ch),
        }
        c = ch.next_sibling();
    }
}

/// A row's icon in its small rounded tile (GroupRow: 36, corners 12, the raised tone).
pub fn row_tile(name: &str) -> gtk::Image {
    let i = gtk::Image::from_icon_name(name);
    i.add_css_class("row-tile");
    i.set_valign(gtk::Align::Center);
    i
}

fn icon(row: &adw::ActionRow, name: Option<&str>, class: Option<&str>) {
    if let Some(n) = name {
        let i = row_tile(n);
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
        r.add_prefix(&row_tile(n));
    }
    r.connect_active_notify(move |r| {
        if r.widget_name() != "quiet" {
            // A light tick when flipped, like the system switches (islandToggle).
            crate::haptic::haptic(crate::app_id(), if r.is_active() { crate::haptic::ON } else { crate::haptic::OFF });
            on(r.is_active());
        }
    });
    r
}

/// The text of a menu's entry at large text: on two lines rather than wider than the window (such a menu loses its beginning or
/// doesn't open at all), and a word that is too long alone in smaller letters.
pub fn menu_text(l: &gtk::Label) {
    use gtk::prelude::*;
    let large = gtk::Settings::default().map_or(98304, |s| s.gtk_xft_dpi()).max(98304) as f64 / 98304.0;
    if large < 1.1 {
        return;
    }
    let room = (28.0 / large) as i32;
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::Word);
    l.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
    l.set_max_width_chars(room);
    let longest = l.text().split(|c: char| c.is_whitespace() || c == '\u{ad}').map(|w| w.chars().count() as i32).max().unwrap_or(0);
    if longest > room {
        // (An address or a name without spaces still breaks.)
        l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        let small = gtk::pango::AttrList::new();
        small.insert(gtk::pango::AttrFloat::new_scale(f64::max(room as f64 / longest as f64, 0.55)));
        l.set_attributes(Some(&small));
    }
}

/// The list of a choice row: long values over more lines instead of cut off.
pub fn wrap_list(r: &adw::ComboRow) {
    let text = |item: &gtk::ListItem| item.item().and_downcast::<gtk::StringObject>().map(|s| s.string()).unwrap_or_default();
    let list = gtk::SignalListItemFactory::new();
    list.connect_setup(|_, i| {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        b.append(&gtk::Label::builder().wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).xalign(0.0).hexpand(true).max_width_chars(22).build());
        b.append(&gtk::Image::from_icon_name("object-select-symbolic"));
        if let Some(i) = i.downcast_ref::<gtk::ListItem>() {
            i.set_child(Some(&b));
            i.connect_selected_notify(|i| {
                if let Some(c) = i.child().and_then(|b| b.last_child()) {
                    c.set_opacity(if i.is_selected() { 1.0 } else { 0.0 });
                }
            });
        }
    });
    list.connect_bind(move |_, i| {
        let Some(i) = i.downcast_ref::<gtk::ListItem>() else { return };
        let Some(b) = i.child() else { return };
        if let Some(l) = b.first_child().and_downcast::<gtk::Label>() {
            l.set_label(&text(i));
            menu_text(&l);
        }
        if let Some(c) = b.last_child() {
            c.set_opacity(if i.is_selected() { 1.0 } else { 0.0 });
        }
    });
    r.set_list_factory(Some(&list));
}

/// A choice from a list (GroupChoice): shows the current one, picks from a popover list.
pub fn choice_row<T: Clone + PartialEq + 'static>(title: &str, options: Vec<(T, String)>, selected: Option<T>, icon_name: Option<&str>, on: impl Fn(T) + 'static) -> adw::ComboRow {
    let names: Vec<&str> = options.iter().map(|(_, n)| n.as_str()).collect();
    let model = gtk::StringList::new(&names);
    // Plain text: a combo row doesn't read its title as markup, so an escaped "d'Internet" showed "&apos;".
    let r = adw::ComboRow::builder()
        .title(title)
        .use_markup(false)
        .model(&model)
        .build();
    wrap_list(&r);
    r.set_title_lines(0);
    if let Some(n) = icon_name {
        r.add_prefix(&row_tile(n));
    }
    let idx = selected.and_then(|s| options.iter().position(|(v, _)| *v == s)).unwrap_or(gtk::INVALID_LIST_POSITION as usize);
    r.set_selected(idx as u32);
    // The chosen value under the title, whole (Android's GroupChoice: GroupRow(title, current)), instead
    // of cut short beside it ("Blocked…"): the row's own value label hidden, the subtitle kept up to date here.
    r.set_use_subtitle(true);
    if let Some((_, n)) = options.get(idx) {
        r.set_subtitle(n);
    }
    r.connect_selected_notify(move |r| {
        if let Some((v, n)) = options.get(r.selected() as usize) {
            r.set_subtitle(n);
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

/// A sub screen's top bar (CtrlSubTopBar): a 44 square back button with a thin edge, then the title in
/// bold on the left, and actions on the right (pack_end).
#[derive(Clone)]
pub struct BackBar {
    pub hb: adw::HeaderBar,
    pub back: gtk::Button,
    title: super::title_slot::Slot,
}

impl BackBar {
    /// [on_back]: None goes back a page (navigation.pop).
    pub fn new(title: &str, on_back: Option<Box<dyn Fn()>>) -> BackBar {
        let hb = adw::HeaderBar::builder().show_back_button(false).show_start_title_buttons(false).show_end_title_buttons(false).css_classes(["ctrl-backbar"]).build();
        hb.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        let back = gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text(t("Back")).css_classes(["square-button"]).valign(gtk::Align::Center).build();
        match on_back {
            Some(f) => {
                back.connect_clicked(move |_| f());
            }
            None => back.set_action_name(Some("navigation.pop")),
        }
        hb.pack_start(&back);
        // (Up to three lines when it doesn't fit on one, in large text.)
        let tl = gtk::Label::builder().label(title).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).natural_wrap_mode(gtk::NaturalWrapMode::None).lines(3).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["back-title"]).valign(gtk::Align::Center).build();
        // (Beside the buttons at the other end, not under them.)
        let title = super::title_slot::Slot::around(&tl);
        hb.pack_start(&title);
        BackBar { hb, back, title }
    }

    /// The title, or another widget in its place (a selection count).
    pub fn title_label(&self) -> &impl IsA<gtk::Widget> {
        &self.title
    }

    pub fn pack_start(&self, w: &impl IsA<gtk::Widget>) {
        self.hb.pack_start(w);
    }

    pub fn pack_end(&self, w: &impl IsA<gtk::Widget>) {
        self.hb.pack_end(w);
    }
}

/// A square top-bar action (CtrlSquareButton): 44, the card tone with a thin edge.
pub fn square_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon_name).tooltip_text(tooltip).css_classes(["square-button"]).valign(gtk::Align::Center).build()
}

pub fn pill(text: &str, suggested: bool, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = gtk::Button::builder().label(text).css_classes(["pill"]).build();
    crate::ui::fit::button(&b);
    if suggested {
        b.add_css_class("suggested-action");
    }
    b.connect_clicked(on);
    b
}

pub fn button(text: &str, icon_name: Option<&str>, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = match icon_name {
        Some(i) => {
            let c = adw::ButtonContent::builder().can_shrink(true).label(text).icon_name(i).build();
            gtk::Button::builder().child(&c).build()
        }
        None => gtk::Button::with_label(text),
    };
    b.connect_clicked(on);
    b
}

pub fn flat(text: &str, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = gtk::Button::builder().label(text).css_classes(["flat"]).build();
    crate::ui::fit::button(&b);
    b.connect_clicked(on);
    b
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

/// The buttons of a dialog that checks something first. An AlertDialog closes the moment one of its own
/// responses is tapped, and a closed dialog is soon freed (release.rs): after a slow check it came back
/// with buttons that did nothing. These keep it open. Returns the button that goes on.
pub fn staying_buttons(d: &adw::AlertDialog, body: &gtk::Box, action: &str) -> gtk::Button {
    let ok = gtk::Button::builder().label(action).css_classes(["suggested-action"]).build();
    let cancel = gtk::Button::with_label(t("Cancel"));
    let weak = d.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    let b = vbox(10);
    b.set_margin_top(8);
    b.append(&ok);
    b.append(&cancel);
    body.append(&b);
    ok
}

/// The buttons of a question show their whole text, on two lines when it's long in large text.
pub fn whole_buttons(w: &gtk::Widget) {
    if let Some(l) = w.downcast_ref::<gtk::Button>().and_then(|b| b.child()).and_downcast::<gtk::Label>() {
        l.set_ellipsize(gtk::pango::EllipsizeMode::None);
        l.set_wrap(true);
        l.set_justify(gtk::Justification::Center);
        // (The dialog counts with one line: the room for a second one is asked for when its width is known.)
        l.add_tick_callback(|l, _| {
            if l.width() == 0 {
                return gtk::glib::ControlFlow::Continue;
            }
            l.set_height_request(-1); // (what was asked for a longer text)
            l.set_height_request(l.measure(gtk::Orientation::Vertical, l.width()).1);
            gtk::glib::ControlFlow::Break
        });
        return;
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        whole_buttons(&ch);
        c = ch.next_sibling();
    }
}

/// A confirmation dialog (ConfirmDialog in Ui.kt).
pub fn confirm(parent: &impl IsA<gtk::Widget>, title: &str, body: &str, confirm_label: &str, danger: bool, on: impl Fn() + 'static) {
    let d = adw::AlertDialog::new(Some(title), Some(body));
    d.connect_map(|d| whole_buttons(d.upcast_ref()));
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

/// Asks about messages that couldn't go to Trash ([crate::actions::delete]): the only way they go for good.
pub fn ask_for_good(win: &crate::ui::window::Window, left: Vec<crate::mail::MessageHeader>) {
    if left.is_empty() {
        return;
    }
    // The Undo time went by first: locked meanwhile, nothing is asked over the lock page, and it's said after unlocking.
    if crate::data::lock::is_locked() || crate::ui::cover::shown(win.widget()) {
        return crate::actions::came_back(left.len());
    }
    let body = crate::i18n::plural(left.len() as i64, "This message can't go to Trash: this account has none, or it's in there already. Nothing was deleted yet. Deleting for good can't be undone.", "These {n} messages can't go to Trash: this account has none, or they're in there already. Nothing was deleted yet. Deleting for good can't be undone.", &[]);
    let w = win.clone();
    confirm(win.widget(), t("Delete for good?"), &body, t("Delete for good"), true, move || {
        let (w, left) = (w.clone(), left.clone());
        crate::rt::spawn_local(async move {
            if let Err(e) = crate::rt::run(async move { crate::actions::delete_for_good(left).await }).await {
                w.toast(&e.message());
            }
        });
    });
}

/// How wide a sheet asks to be: [most], or the window where that's narrower. (Its height is measured at this width: at 480
/// on a phone the text took fewer lines than on the page, and the buttons stood on the edge of the screen.)
pub fn sheet_width(parent: &impl IsA<gtk::Widget>, most: i32) -> i32 {
    match parent.as_ref().root().map_or(0, |r| r.width()) {
        w if w > 0 => w.min(most),
        _ => most,
    }
}

/// A bottom sheet on the phone (CtrlSheet): a dialog with a title and scrolling content.
pub fn sheet(parent: &impl IsA<gtk::Widget>, title: &str, content: &impl IsA<gtk::Widget>) -> adw::Dialog {
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    hb.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    tv.add_top_bar(&hb);
    let s = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).child(content).build();
    tv.set_content(Some(&s));
    let d = adw::Dialog::builder().child(&tv).build();
    crate::ui::sheet::follow(&d, sheet_width(parent, 480));
    d.present(Some(parent));
    d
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

/// Keys (GTK's notation, with | between several) that do [f] while [w] is on the screen.
pub fn on_keys(w: &impl IsA<gtk::Widget>, keys: &str, f: impl Fn() + 'static) {
    let c = gtk::ShortcutController::new();
    c.set_scope(gtk::ShortcutScope::Global);
    c.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string(keys),
        Some(gtk::CallbackAction::new(move |w, _| {
            if !w.is_mapped() {
                return glib::Propagation::Proceed;
            }
            f();
            glib::Propagation::Stop
        })),
    ));
    w.add_controller(c);
}

/// For checking flows on a device: MAILCTRL_AUTO=ok answers the next dialog with "ok" after 3 seconds.
pub fn auto_respond(d: &adw::AlertDialog) {
    if crate::hook!("MAILCTRL_AUTO").as_deref() != Ok("ok") {
        return;
    }
    crate::unhook!("MAILCTRL_AUTO");
    let d = d.clone();
    glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
        d.emit_by_name::<()>("response", &[&"ok"]);
        d.close();
    });
}

/// A text view knows how tall its text is only once it has its width, and what it stands in doesn't ask again: after the
/// screen was turned, the last lines of a text were gone or had a gap below them. So it asks when its width changes.
pub fn follows_width(view: &gtk::TextView) {
    use gtk::prelude::*;
    let Some(a) = view.hadjustment() else { return };
    let (width, view) = (std::cell::Cell::new(0.0), view.downgrade());
    a.connect_page_size_notify(move |a| {
        let before = width.replace(a.page_size());
        if let (Some(v), true) = (view.upgrade(), before != a.page_size()) {
            // (After this layout.)
            v.add_tick_callback(|v, _| {
                v.queue_resize();
                gtk::glib::ControlFlow::Break
            });
        }
    });
}

/// A text view without a scroller of its own only knows its own lines: while you type past the edge, its page stays where it
/// is and you no longer see what you write. So after each change you make, the page follows the line with the cursor, if that
/// is out of sight or under the floating tab bar.
pub fn follows_cursor(view: &gtk::TextView) {
    use gtk::prelude::*;
    let (view, asked) = (view.downgrade(), std::rc::Rc::new(std::cell::Cell::new(false)));
    let Some(buffer) = view.upgrade().map(|v| v.buffer()) else { return };
    // (Typing, Enter, deleting and pasting; not a text the app puts in.)
    buffer.connect_end_user_action(move |_| {
        let Some(v) = view.upgrade().filter(|v| v.has_focus() && !asked.replace(true)) else { return };
        // The text, and with it the page, gets its new height in the frames after this.
        let (asked, height, frames) = (asked.clone(), std::cell::Cell::new(-1.0), std::cell::Cell::new(0));
        v.add_tick_callback(move |v, _| {
            frames.set(frames.get() + 1);
            let page = v.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>();
            let upper = page.as_ref().map_or(0.0, |p| p.vadjustment().upper());
            if frames.get() < 3 || (height.replace(upper) != upper && frames.get() < 12) {
                return gtk::glib::ControlFlow::Continue;
            }
            asked.set(false);
            if let Some(page) = page {
                line_in_sight(v, &page);
            }
            gtk::glib::ControlFlow::Break
        });
    });
}

fn line_in_sight(v: &gtk::TextView, page: &gtk::ScrolledWindow) {
    use gtk::prelude::*;
    let line = v.cursor_locations(None).0;
    let (x, y) = v.buffer_to_window_coords(gtk::TextWindowType::Widget, line.x(), line.y());
    let at = |w: &gtk::Widget, x: i32, y: i32| v.compute_point(w, &gtk::graphene::Point::new(x as f32, y as f32));
    let Some(top) = at(page.upcast_ref(), x, y).map(|p| f64::from(p.y())) else { return };
    let (a, bottom) = (page.vadjustment(), top + f64::from(line.height()));
    let room = a.page_size();
    // The tab bar lies over the middle of the end of the page.
    let covered = || {
        let root = v.root()?.upcast::<gtk::Widget>();
        let p = at(&root, v.width() / 2, y + line.height() / 2)?;
        let on = root.pick(f64::from(p.x()), f64::from(p.y()), gtk::PickFlags::INSENSITIVE)?;
        Some(on != *v.upcast_ref::<gtk::Widget>() && !on.is_ancestor(v) && !v.is_ancestor(&on))
    };
    let by = if top < 0.0 {
        top - 8.0
    } else if bottom > room {
        bottom + 8.0 - room
    } else if top > room / 2.0 && covered().unwrap_or(false) {
        (bottom + 96.0 - room).clamp(0.0, top)
    } else {
        return;
    };
    a.set_value(a.value() + by);
}

/// Smaller letters when the widest word of `l` is wider than `room`.
pub fn word_fits(l: &gtk::Label, room: i32) {
    l.set_attributes(None);
    l.set_wrap_mode(gtk::pango::WrapMode::Word);
    let mut scale = 1.0;
    for _ in 0..3 {
        let word = l.measure(gtk::Orientation::Horizontal, -1).0;
        if word <= room || room <= 0 {
            break;
        }
        scale = f64::max(scale * room as f64 / word as f64 * 0.98, 0.65);
        let small = gtk::pango::AttrList::new();
        small.insert(gtk::pango::AttrFloat::new_scale(scale));
        l.set_attributes(Some(&small));
    }
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
}

/// The name in the tab bar's pill: smaller letters when the bar, with the icons beside it, would be wider than the window.
pub fn tab_fits(bar: &gtk::Box, name: &gtk::Label) {
    let bar = bar.downgrade();
    crate::ui::fit::when_sized(name, move |l, width| {
        let Some(bar) = bar.upgrade() else { return };
        l.set_attributes(None);
        l.set_ellipsize(gtk::pango::EllipsizeMode::None);
        let wide = |w: &gtk::Widget| w.measure(gtk::Orientation::Horizontal, -1).0;
        // (56: the bar's margins, which its BlurBar has.)
        word_fits(l, width - 56 - (wide(bar.upcast_ref()) - wide(l.upcast_ref())));
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    });
}

/// The name of a field for a screen reader, where the field shows it as a hint only.
pub fn said_as(e: &impl IsA<gtk::Editable>, name: &str) {
    let e: &gtk::Editable = e.as_ref();
    // (An entry has the focus itself; in an entry row it is the text in it, named by a label that may be empty.)
    e.update_property(&[gtk::accessible::Property::Label(name)]);
    if let Some(typed) = e.delegate().and_downcast::<gtk::Text>() {
        typed.reset_relation(gtk::AccessibleRelation::LabelledBy);
        typed.update_property(&[gtk::accessible::Property::Label(name)]);
    }
}
