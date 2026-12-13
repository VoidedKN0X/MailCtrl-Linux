// SPDX-License-Identifier: GPL-3.0-only
//! Light or dark, as on Android: System (follows the phone: Phosh's dark setting comes
//! through libadwaita's StyleManager), Light, Dark or Black. The Ctrl palette is loaded
//! for whichever libadwaita shows, and swapped when that changes.

use std::cell::RefCell;


thread_local! {
    static OPTIONS: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
    static PALETTE: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static PREFIX: RefCell<String> = const { RefCell::new(String::new()) };
}

pub const CHOICES: [(&str, &str); 4] = [("system", "System"), ("light", "Light"), ("dark", "Dark"), ("black", "Black")];

fn load_palette(dark: bool) {
    let Some(display) = gtk::gdk::Display::default() else { return };
    let prefix = PREFIX.with(|p| p.borrow().clone());
    let css = gtk::CssProvider::new();
    let bytes = gtk::gio::resources_lookup_data(&format!("{prefix}/{}", if dark { "theme-dark.css" } else { "theme-light.css" }), gtk::gio::ResourceLookupFlags::NONE).ok();
    let mut text = bytes.map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
    let (system_accent, reduce) = OPTIONS.with(|o| o.get());
    if system_accent {
        // The phone's accent colour (libadwaita's) instead of the Ctrl violet.
        text = text.lines().filter(|l| !l.contains("--accent-")).collect::<Vec<_>>().join("\n");
    }
    if reduce {
        // Solid panels instead of glass.
        text.push_str("\n.ctrl-tabbar { background: var(--card-bg-color); }\n");
    }
    css.load_from_string(&text);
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

/// "Colour from the system" and "Reduce transparency" (as on Android).
pub fn set_options(system_accent: bool, reduce_transparency: bool) {
    OPTIONS.with(|o| o.set((system_accent, reduce_transparency)));
    load_palette(adw::StyleManager::default().is_dark());
}
