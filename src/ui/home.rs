// SPDX-License-Identifier: GPL-3.0-only
//! The three tabs on the floating glass tab bar (AppRoot.kt): Inbox, Folders and Search. Your profile
//! picture at the top right of every tab opens You.

use std::rc::Rc;

use adw::prelude::*;

use crate::data::accounts;
use crate::i18n::t;
use crate::ui::window::Window;

/// The profile picture: the first account's initial on its colour.
pub fn profile_button(win: &Window) -> gtk::Button {
    let a = accounts::all().into_iter().next();
    let l = gtk::Label::builder().label(a.as_ref().map(|a| a.initial()).unwrap_or_else(|| "@".into())).css_classes(["account-tile"]).build();
    if let Some(a) = &a {
        l.add_css_class(&format!("av{}", accounts::color_index(a)));
    }
    let b = gtk::Button::builder().child(&l).css_classes(["flat", "circular"]).tooltip_text(t("You")).valign(gtk::Align::Center).build();
    let w = win.clone();
    b.connect_clicked(move |_| w.push(&crate::ui::you::page(&w)));
    b
}

pub fn page(win: &Window) -> adw::NavigationPage {
    let stack = adw::ViewStack::new();
    let tabs: [(&str, &str, &str); 3] = [
        ("inbox", t("Inbox"), "mailctrl-inbox-symbolic"),
        ("folders", t("Folders"), "mailctrl-folders-symbolic"),
        ("search", t("Search"), "mailctrl-search-symbolic"),
    ];
    let mut headers = vec![];
    for (name, title, icon) in tabs {
        let h = adw::HeaderBar::new();
        h.set_show_title(false);
        let content: gtk::Widget = match name {
            "inbox" => crate::ui::inbox::tab(win, &h),
            "folders" => crate::ui::folders::tab(win, &h),
            _ => crate::ui::search::tab(win, &h),
        };
        h.pack_end(&profile_button(win));
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&h);
        tv.set_content(Some(&content));
        stack.add_titled_with_icon(&tv, Some(name), title, icon);
        headers.push(h);
    }
    let switcher = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Narrow).build();
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.add_css_class("ctrl-tabbar");
    bar.set_halign(gtk::Align::Center);
    bar.set_valign(gtk::Align::End);
    bar.append(&switcher);
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&stack));
    overlay.add_overlay(&bar);
    // Tablets and landscape: the tabs move to the header.
    let wide = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MinWidth, 700.0, adw::LengthUnit::Sp));
    wide.add_setter(&bar, "visible", Some(&false.to_value()));
    for h in &headers {
        let top = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).visible(false).build();
        h.set_title_widget(Some(&top));
        wide.add_setter(&top, "visible", Some(&true.to_value()));
    }
    win.widget().add_breakpoint(wide);
    {
        let s = stack.clone();
        win.hooks().select_tab = Some(Rc::new(move |name: &str| s.set_visible_child_name(name)));
    }
    // For checking screens on a device: MAILCTRL_TAB=folders, MAILCTRL_PAGE=you|settings|…
    if let Ok(tab) = std::env::var("MAILCTRL_TAB") {
        stack.set_visible_child_name(&tab);
    }
    if let Ok(p) = std::env::var("MAILCTRL_PAGE") {
        unsafe { std::env::remove_var("MAILCTRL_PAGE") };
        let w = win.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
            // Never past the lock screen.
            if !crate::data::lock::is_locked() {
                crate::ui::you::open_named(&w, &p);
            }
        });
    }
    adw::NavigationPage::builder().title("MailCtrl").tag("home").child(&overlay).build()
}
