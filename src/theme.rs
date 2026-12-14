// SPDX-License-Identifier: GPL-3.0-only
//! Ctrl Tonal, the series' look (CtrlTheme.kt, Tonal.kt, Pulse.kt, Island.kt): every screen is built
//! from deep tones of one colour family (soft light ones in light mode), with cards as solid rounded
//! blocks one tone above the background and a see-through floating tab bar in the bar tone.
//!
//! The tones are worked out from one colour, as on Android: the system accent (libadwaita's, set in
//! the phone's settings) when "Colour from wallpaper" is on and the desktop offers one, otherwise
//! MailCtrl's own indigo. Light or dark: System (Phosh's setting through libadwaita's
//! StyleManager), Light, Dark or Black. The palette is written as CSS variables and swapped whenever
//! any of that changes.

use std::cell::{Cell, RefCell};


/// MailCtrl's own colour, the seed of every tone when wallpaper colours are off (CtrlColors.TonalSeed).
const SEED: Rgb = Rgb(0x81 as f32 / 255.0, 0x8C as f32 / 255.0, 0xF8 as f32 / 255.0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb(pub f32, pub f32, pub f32);

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

impl Rgb {
    fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", byte(self.0), byte(self.1), byte(self.2))
    }
    fn rgba(self, a: f32) -> String {
        format!("rgba({}, {}, {}, {a})", byte(self.0), byte(self.1), byte(self.2))
    }
    /// Mixes towards [o] by [f] (Compose's lerp).
    pub fn lerp(self, o: Rgb, f: f32) -> Rgb {
        Rgb(self.0 + (o.0 - self.0) * f, self.1 + (o.1 - self.1) * f, self.2 + (o.2 - self.2) * f)
    }
}

fn rgb(hex: u32) -> Rgb {
    Rgb(((hex >> 16) & 0xFF) as f32 / 255.0, ((hex >> 8) & 0xFF) as f32 / 255.0, (hex & 0xFF) as f32 / 255.0)
}

fn hue(c: Rgb) -> f32 {
    let Rgb(r, g, b) = c;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if d == 0.0 {
        return 0.0;
    }
    let h = if max == r {
        ((g - b) / d) % 6.0
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    if h < 0.0 { h + 360.0 } else { h }
}

fn hsl(hue: f32, s: f32, l: f32) -> Rgb {
    let h = ((hue % 360.0) + 360.0) % 360.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgb(r + m, g + m, b + m)
}

/// Ctrl Tonal's tones (Tonal.kt): dark mode is deep and close to black: [background] is the darkest
/// tone, cards sit one step up on [surface], small things (icon tiles, chips) one more on [raised],
/// and floating bars on [highest].
#[derive(Clone, Copy, Debug)]
pub struct Tonal {
    pub background: Rgb,
    pub surface: Rgb,
    pub raised: Rgb,
    pub highest: Rgb,
    pub primary: Rgb,
    pub on_primary: Rgb,
    pub primary_container: Rgb,
    pub on_primary_container: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
}

impl Tonal {
    /// Worked out from one colour: hue kept, tones set per role (Tonal.fromSeed).
    pub fn from_seed(seed: Rgb, dark: bool) -> Tonal {
        let h = hue(seed);
        if dark {
            Tonal {
                background: hsl(h, 0.18, 0.055),
                surface: hsl(h, 0.13, 0.11),
                raised: hsl(h, 0.12, 0.145),
                highest: hsl(h, 0.11, 0.19),
                primary: hsl(h, 0.75, 0.80),
                on_primary: hsl(h, 0.55, 0.18),
                primary_container: hsl(h, 0.42, 0.27),
                on_primary_container: hsl(h, 0.80, 0.90),
                text: hsl(h, 0.12, 0.92),
                muted: hsl(h, 0.10, 0.72),
            }
        } else {
            Tonal {
                background: hsl(h, 0.30, 0.975),
                surface: hsl(h, 0.25, 0.935),
                raised: hsl(h, 0.22, 0.905),
                highest: hsl(h, 0.20, 0.88),
                primary: hsl(h, 0.60, 0.33),
                on_primary: Rgb(1.0, 1.0, 1.0),
                primary_container: hsl(h, 0.60, 0.86),
                on_primary_container: hsl(h, 0.60, 0.15),
                text: hsl(h, 0.15, 0.10),
                muted: hsl(h, 0.10, 0.35),
            }
        }
    }
}

/// The colours in use now, for what is drawn in code (the unread ring).
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// The accent as a fill (CtrlColors.Accent / PulseColors.Glow): the ring, switches, the Write button.
    pub accent: Rgb,
    /// The ring's track (CtrlHeroRing).
    pub ring_track: Rgb,
}

pub const CHOICES: [(&str, &str); 4] = [("system", "System"), ("light", "Light"), ("dark", "Dark"), ("black", "Black")];

thread_local! {
    /// ("Colour from wallpaper", "Reduce transparency"), as on Android.
    static OPTIONS: Cell<(bool, bool)> = const { Cell::new((true, false)) };
    static CHOICE: RefCell<String> = const { RefCell::new(String::new()) };
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static CURRENT: Cell<Option<Palette>> = const { Cell::new(None) };
    static LISTENERS: RefCell<Vec<Box<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
}

/// The seed: the system accent when "Colour from wallpaper" is on and the desktop has one.
fn seed() -> (Rgb, bool) {
    let sm = adw::StyleManager::default();
    let (wallpaper, _) = OPTIONS.with(|o| o.get());
    if wallpaper && sm.is_system_supports_accent_colors() {
        let c = sm.accent_color_rgba();
        return (Rgb(c.red(), c.green(), c.blue()), true);
    }
    (SEED, false)
}

pub fn palette() -> Palette {
    CURRENT.with(|c| c.get()).unwrap_or(Palette { dark: true, accent: SEED, ring_track: rgb(0x16171B) })
}

/// Runs [f] whenever the palette changes (light/dark, accent, options).
pub fn on_change(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

/// Account names in light mode: the account colour, darker so it reads on a light card.
const LIGHT_INKS: &str = ".ink0 { color: color-mix(in srgb, #818CF8 55%, black); }
.ink1 { color: color-mix(in srgb, #7FC8F8 55%, black); }
.ink2 { color: color-mix(in srgb, #8BD8C6 55%, black); }
.ink3 { color: color-mix(in srgb, #F4C76B 55%, black); }
.ink4 { color: color-mix(in srgb, #F2A0A0 55%, black); }
.ink5 { color: color-mix(in srgb, #A6D68A 55%, black); }
.ink6 { color: color-mix(in srgb, #F2B880 55%, black); }
.ink7 { color: color-mix(in srgb, #9FB4F2 55%, black); }
";

/// The CSS variables of the current look.
fn css(dark: bool, black: bool) -> (String, Palette) {
    let (seed, from_system) = seed();
    let (_, reduce) = OPTIONS.with(|o| o.get());
    let t = Tonal::from_seed(seed, dark);
    // The fill accent: MailCtrl's indigo, or the wallpaper's (Material You's dark primary, tone 80).
    let accent = if from_system { Tonal::from_seed(seed, true).primary } else { SEED };
    let bg = if black && dark { Rgb(0.0, 0.0, 0.0) } else { t.background };
    // The page colour under the page inside the bars' blur (HazeStyle backgroundColor).
    crate::ui::blurbar::set_backdrop(bg.0, bg.1, bg.2);
    // The fixed parts of the Ctrl palette (CtrlColors.BaseDark / BaseLight, CtrlHeroRing's track).
    let (border, inactive, error, on_error, knob_off, ring_track, warning) = if dark {
        (rgb(0x1F2025), rgb(0x7A7E87), rgb(0xFB7185), rgb(0x000000), rgb(0x7A7E87), rgb(0x16171B), rgb(0xFBCB6B))
    } else {
        (rgb(0xD9DCE2), rgb(0x747882), rgb(0xD12B4A), rgb(0xFFFFFF), rgb(0x747882), rgb(0xE6E8EC), rgb(0xB45309))
    };
    // MailCtrl's own fixed colours (Theme.kt BaseDark / BaseLight): good, the error container and its text.
    let (ok, error_box, on_error_box) = if dark { (rgb(0x34D399), rgb(0x3A1A1C), rgb(0xFFD9D9)) } else { (rgb(0x15803D), rgb(0xFBE3E3), rgb(0x5C1111)) };
    // The floating tab bar: the highest tone, see-through (42%), or solid with "Reduce transparency".
    let bar = if reduce { t.highest.hex() } else { t.highest.rgba(0.42) };
    let edge = if dark { "rgba(255, 255, 255, 0.07)" } else { "rgba(255, 255, 255, 0.6)" };
    let css = format!(
        ":root {{
  --accent-bg-color: {accent};
  --accent-fg-color: #000000;
  --accent-color: {primary};
  --window-bg-color: {bg};
  --window-fg-color: {text};
  --view-bg-color: {bg};
  --view-fg-color: {text};
  --headerbar-bg-color: {bg};
  --headerbar-fg-color: {text};
  --headerbar-backdrop-color: {bg};
  --headerbar-shade-color: transparent;
  --headerbar-border-color: transparent;
  --card-bg-color: {surface};
  --card-fg-color: {text};
  --popover-bg-color: {surface};
  --popover-fg-color: {text};
  --dialog-bg-color: {surface};
  --dialog-fg-color: {text};
  --sidebar-bg-color: {bg};
  --thumbnail-bg-color: {surface};
  --destructive-bg-color: {error};
  --destructive-fg-color: {on_error};
  --destructive-color: {error};
  --error-bg-color: {error};
  --error-fg-color: {on_error};
  --error-color: {error};
  --ctrl-surface: {surface};
  --ctrl-raised: {raised};
  --ctrl-highest: {highest};
  --ctrl-divider: {raised};
  --ctrl-border: {border};
  --ctrl-muted: {muted};
  --ctrl-inactive: {inactive};
  --ctrl-strong: {primary};
  --ctrl-on-strong: {on_primary};
  --ctrl-tab-fill: {container};
  --ctrl-tab-ink: {on_container};
  --ctrl-bar: {bar};
  --ctrl-bar-edge: {edge};
  --ctrl-switch-off: {highest};
  --ctrl-knob-off: {knob_off};
  --ctrl-track: {raised};
  --ctrl-pin-empty: {highest};
  --ctrl-warning: {warning};
  --ctrl-chip: {chip};
  --ctrl-chip-border: {highest};
  --ctrl-error-container: {error_box};
  --ctrl-on-error-container: {on_error_box};
  --ctrl-ok: {ok};
  --ctrl-warn: {warning};
}}
{inks}",
        accent = accent.hex(),
        primary = t.primary.hex(),
        bg = bg.hex(),
        text = t.text.hex(),
        surface = t.surface.hex(),
        raised = t.raised.hex(),
        highest = t.highest.hex(),
        muted = t.muted.hex(),
        on_primary = t.on_primary.hex(),
        container = t.primary_container.hex(),
        on_container = t.on_primary_container.hex(),
        border = border.hex(),
        inactive = inactive.hex(),
        error = error.hex(),
        on_error = on_error.hex(),
        knob_off = knob_off.hex(),
        warning = warning.hex(),
        chip = accent.rgba(if dark { 0.12 } else { 0.18 }),
        error_box = error_box.hex(),
        on_error_box = on_error_box.hex(),
        ok = ok.hex(),
        inks = if dark { String::new() } else { LIGHT_INKS.to_string() },
    );
    (css, Palette { dark, accent, ring_track })
}

fn load_palette() {
    let Some(display) = gtk::gdk::Display::default() else { return };
    let dark = adw::StyleManager::default().is_dark();
    let black = CHOICE.with(|c| c.borrow().as_str() == "black");
    let (text, pal) = css(dark, black);
    CURRENT.with(|c| c.set(Some(pal)));
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&text);
    PROVIDER.with(|p| {
        if let Some(old) = p.borrow_mut().take() {
            gtk::style_context_remove_provider_for_display(&display, &old);
        }
        // Above libadwaita's own colours, below the app's rules.
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION - 1);
        p.replace(Some(provider));
    });
    LISTENERS.with(|l| l.borrow().iter().for_each(|f| f()));
}

/// Call once at startup with the GResource prefix holding the CSS rules.
pub fn init(resource_prefix: &str, choice: &str, wallpaper: bool, reduce_transparency: bool) {
    OPTIONS.with(|o| o.set((wallpaper, reduce_transparency)));
    // The blur behind the floating bars (blurbar.rs): off with "Reduce transparency".
    crate::ui::blurbar::set_enabled(!reduce_transparency);
    let sm = adw::StyleManager::default();
    sm.connect_dark_notify(|_| load_palette());
    // The phone's accent colour changed in its settings.
    sm.connect_accent_color_notify(|_| load_palette());
    if let Some(display) = gtk::gdk::Display::default() {
        for file in ["style.css"] {
            if gtk::gio::resources_lookup_data(&format!("{resource_prefix}/{file}"), gtk::gio::ResourceLookupFlags::NONE).is_err() {
                continue;
            }
            let rules = gtk::CssProvider::new();
            rules.load_from_resource(&format!("{resource_prefix}/{file}"));
            gtk::style_context_add_provider_for_display(&display, &rules, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
    }
    apply(choice);
}

pub fn apply(choice: &str) {
    CHOICE.with(|c| c.replace(choice.to_string()));
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match choice {
        "light" => adw::ColorScheme::ForceLight,
        "dark" | "black" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    });
    load_palette();
}

/// "Colour from wallpaper" and "Reduce transparency" (as on Android).
pub fn set_options(wallpaper: bool, reduce_transparency: bool) {
    OPTIONS.with(|o| o.set((wallpaper, reduce_transparency)));
    // The blur behind the floating bars (blurbar.rs): off with "Reduce transparency".
    crate::ui::blurbar::set_enabled(!reduce_transparency);
    load_palette();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indigo_tones_match_android() {
        let d = Tonal::from_seed(SEED, true);
        assert_eq!(d.background.hex(), "#0C0C11");
        assert_eq!(d.surface.hex(), "#181920");
        assert_eq!(d.primary.hex(), "#A6ADF2");
        assert_eq!(d.primary_container.hex(), "#282D62");
        let l = Tonal::from_seed(SEED, false);
        assert_eq!(l.background.hex(), "#F7F7FB");
        assert_eq!(l.primary.hex(), "#222B87");
        assert_eq!(l.highest.hex(), "#DADBE7");
    }
}
