// SPDX-License-Identifier: GPL-3.0-only
//! Light or dark, as on Android: System (follows the phone: Phosh's dark setting comes
//! through libadwaita's StyleManager), Light, Dark or Black. The Ctrl palette is loaded
//! for whichever libadwaita shows, and swapped when that changes.

use std::cell::RefCell;

use adw::prelude::*;

thread_local! {
    static PALETTE: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static PREFIX: RefCell<String> = const { RefCell::new(String::new()) };
}

pub const CHOICES: [(&str, &str); 4] = [("system", "System"), ("light", "Light"), ("dark", "Dark"), ("black", "Black")];

fn load_palette(dark: bool) {
    let Some(display) = gtk::gdk::Display::default() else { return };
    let prefix = PREFIX.with(|p| p.borrow().clone());
    let css = gtk::CssProvider::new();
    css.load_from_resource(&format!("{prefix}/{}", if dark { "theme-dark.css" } else { "theme-light.css" }));
    PALETTE.with(|p| {
        if let Some(old) = p.borrow_mut().take() {
            gtk::style_context_remove_provider_for_display(&display, &old);
        }
        // Above libadwaita's own colours, below the app's rules.
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION - 1);
        p.replace(Some(css));
    });
}

/// Call once at startup with the GResource prefix holding the CSS files.
pub fn init(resource_prefix: &str, choice: &str) {
    PREFIX.with(|p| p.replace(resource_prefix.to_string()));
    let sm = adw::StyleManager::default();
    sm.connect_dark_notify(|sm| load_palette(sm.is_dark()));
    if let Some(display) = gtk::gdk::Display::default() {
        let rules = gtk::CssProvider::new();
        rules.load_from_resource(&format!("{resource_prefix}/style.css"));
        gtk::style_context_add_provider_for_display(&display, &rules, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    apply(choice);
}

pub fn apply(choice: &str) {
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match choice {
        "light" => adw::ColorScheme::ForceLight,
        "dark" | "black" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    });
    load_palette(sm.is_dark());
}
