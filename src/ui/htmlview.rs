// SPDX-License-Identifier: GPL-3.0-only
//! Shows a message's text without a web engine (HtmlView.kt shows HTML in a locked-down WebView; here the
//! HTML is sanitised into a simple document by [crate::mail::html_doc] and drawn in a GtkTextView):
//!
//! - no scripts, frames, forms or styles from the message can run or load: there's nothing to run them;
//! - pictures inside the message (cid:) show; pictures from the internet only when allowed, fetched by
//!   MailCtrl itself without cookies or a referrer;
//! - links never open by themselves: a tap asks first (the caller shows where it really goes);
//! - dark messages: while MailCtrl is dark, the message is drawn in the app's own colours; with
//!   "Show original colours" (or in light mode) on white paper with the message's colours.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::mail::html_doc::{Align, Doc, ImageSrc, Item, Size, Style};

pub struct RenderOpts {
    /// Drawn in the app's dark colours (the message's own colours left out).
    pub dark: bool,
    /// Pictures from the internet may load.
    pub remote: bool,
    pub inline_images: HashMap<String, (String, Vec<u8>)>,
}

/// A text view that never edits, wraps words, and hands link taps to [on_link].
fn view(on_link: Rc<dyn Fn(String)>) -> (gtk::TextView, Rc<RefCell<HashMap<String, String>>>) {
    let tv = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .left_margin(14)
        .right_margin(14)
        .top_margin(12)
        .bottom_margin(14)
        .pixels_below_lines(1)
        .css_classes(["html-view"])
        .build();
    let links: Rc<RefCell<HashMap<String, String>>> = Rc::new(RefCell::new(HashMap::new()));
    let click = gtk::GestureClick::new();
    click.set_button(1);
    {
        let (tv2, links) = (tv.clone(), links.clone());
        click.connect_released(move |g, n, x, y| {
            if n != 1 {
                return;
            }
            // Only a real tap without a text selection asks to open a link.
            if tv2.buffer().has_selection() {
                return;
            }
            let (bx, by) = tv2.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
            let Some(iter) = tv2.iter_at_location(bx, by) else { return };
            for tag in iter.tags() {
                if let Some(name) = tag.name() {
                    if let Some(url) = links.borrow().get(name.as_str()) {
                        g.set_state(gtk::EventSequenceState::Claimed);
                        on_link(url.clone());
                        return;
                    }
                }
            }
        });
    }
    tv.add_controller(click);
    // The hand pointer over links (with a mouse).
    let motion = gtk::EventControllerMotion::new();
    {
        let (tv2, links) = (tv.clone(), links.clone());
        motion.connect_motion(move |_, x, y| {
            let (bx, by) = tv2.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
            let over = tv2.iter_at_location(bx, by).is_some_and(|it| it.tags().iter().any(|t| t.name().is_some_and(|n| links.borrow().contains_key(n.as_str()))));
            tv2.set_cursor_from_name(Some(if over { "pointer" } else { "text" }));
        });
    }
    tv.add_controller(motion);
    (tv, links)
}

fn rgba(c: (u8, u8, u8)) -> gdk::RGBA {
    gdk::RGBA::new(c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0, 1.0)
}

fn accent(dark: bool) -> gdk::RGBA {
    if dark { rgba((0x81, 0x8C, 0xF8)) } else { rgba((0x5b, 0x2f, 0xc9)) }
}

/// Relative luminance, to keep text readable: text the same shade as its paper isn't drawn invisible.
fn luminance(c: (u8, u8, u8)) -> f64 {
    let f = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
}

struct Tags {
    table: gtk::TextTagTable,
    cache: HashMap<String, gtk::TextTag>,
    links: Rc<RefCell<HashMap<String, String>>>,
    dark: bool,
    paper: (u8, u8, u8),
    n: usize,
}

impl Tags {
    fn for_style(&mut self, s: &Style) -> gtk::TextTag {
        let key = format!("{s:?}");
        if let Some(t) = self.cache.get(&key) {
            return t.clone();
        }
        self.n += 1;
        let name = format!("s{}", self.n);
        let tag = gtk::TextTag::new(Some(&name));
        if s.bold || matches!(s.size, Size::Huge | Size::Larger) {
            tag.set_weight(700);
        }
        if s.italic {
            tag.set_style(gtk::pango::Style::Italic);
        }
        if s.underline || s.link.is_some() {
            tag.set_underline(gtk::pango::Underline::Single);
        }
        if s.strike {
            tag.set_strikethrough(true);
        }
        if s.mono || s.pre {
            tag.set_family(Some("monospace"));
        }
        tag.set_scale(match s.size {
            Size::Small => 0.85,
            Size::Normal => 1.0,
            Size::Large => 1.15,
            Size::Larger => 1.35,
            Size::Huge => 1.6,
        });
        if s.sup {
            tag.set_rise(4 * gtk::pango::SCALE);
            tag.set_scale(0.8);
        }
        if s.sub {
            tag.set_rise(-3 * gtk::pango::SCALE);
            tag.set_scale(0.8);
        }
        let indent = (s.indent as i32) * 18 + (s.quote as i32) * 14;
        if indent > 0 {
            tag.set_left_margin(14 + indent);
        }
        if s.quote > 0 && self.dark {
            tag.set_foreground_rgba(Some(&gdk::RGBA::new(0.62, 0.64, 0.68, 1.0)));
        }
        tag.set_justification(match s.align {
            Align::Left => gtk::Justification::Left,
            Align::Center => gtk::Justification::Center,
            Align::Right => gtk::Justification::Right,
        });
        // A word that is too long for the screen breaks without a hyphen: it would look like part of an address.
        tag.set_insert_hyphens(false);
        if let Some(url) = &s.link {
            tag.set_foreground_rgba(Some(&accent(self.dark)));
            self.links.borrow_mut().insert(name.clone(), url.clone());
        } else if !self.dark {
            if let Some(c) = s.color {
                // The message's own colours, unless they'd vanish on the paper.
                if (luminance(c) - luminance(s.background.unwrap_or(self.paper))).abs() > 0.08 {
                    tag.set_foreground_rgba(Some(&rgba(c)));
                }
            } else if s.quote > 0 {
                tag.set_foreground_rgba(Some(&rgba((0x44, 0x44, 0x44))));
            }
            if let Some(b) = s.background {
                if b != self.paper {
                    tag.set_background_rgba(Some(&rgba(b)));
                }
            }
        }
        self.table.add(&tag);
        self.cache.insert(key, tag.clone());
        tag
    }
}

/// Bytes of a picture as a texture (PNG, JPEG, GIF, WebP and what else the phone's loaders read).
pub fn texture(bytes: &[u8]) -> Option<gdk::Texture> {
    gdk::Texture::from_bytes(&glib::Bytes::from(bytes)).ok()
}

fn picture(tex: Option<&gdk::Texture>, w: Option<u32>, h: Option<u32>, max: i32) -> gtk::Picture {
    let p = gtk::Picture::builder().can_shrink(true).content_fit(gtk::ContentFit::Contain).build();
    let (iw, ih) = match tex {
        Some(t) => {
            p.set_paintable(Some(t));
            (w.map(|x| x as i32).unwrap_or(t.width()), h.map(|x| x as i32).unwrap_or(t.height()))
        }
        None => (w.unwrap_or(24) as i32, h.unwrap_or(24) as i32),
    };
    size(&p, iw, ih, max);
    p
}

fn size(p: &gtk::Picture, iw: i32, ih: i32, max: i32) {
    let iw = iw.max(1);
    let ih = ih.max(1);
    let wd = iw.min(max);
    let hd = (ih as f64 * wd as f64 / iw as f64).round() as i32;
    p.set_size_request(wd, hd.max(1));
}

/// Draws [doc] in a text view. [max_width]: the widest a picture may be.
pub fn render(doc: &Doc, opts: &RenderOpts, max_width: i32, on_link: Rc<dyn Fn(String)>) -> gtk::Widget {
    let (tv, links) = view(on_link);
    let buf = tv.buffer();
    let paper = if opts.dark { (0, 0, 0) } else { doc.background.unwrap_or((255, 255, 255)) };
    let mut tags = Tags { table: buf.tag_table(), cache: HashMap::new(), links, dark: opts.dark, paper, n: 0 };
    let mut pending_remote: Vec<(gtk::Picture, String, Option<u32>, Option<u32>)> = vec![];
    for item in &doc.items {
        match item {
            Item::Text { text, style } => {
                let tag = tags.for_style(style);
                let mut end = buf.end_iter();
                buf.insert_with_tags(&mut end, text, &[&tag]);
            }
            Item::Rule => {
                let mut end = buf.end_iter();
                let anchor = buf.create_child_anchor(&mut end);
                let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                sep.set_size_request(max_width - 28, 1);
                sep.set_margin_top(6);
                sep.set_margin_bottom(6);
                tv.add_child_at_anchor(&sep, &anchor);
            }
            Item::Image { src, alt, width, height, style } => {
                let tex = match src {
                    ImageSrc::Cid(id) => opts.inline_images.get(id).or_else(|| opts.inline_images.get(&id.trim_matches(|c| c == '<' || c == '>').to_string())).and_then(|(_, b)| texture(b)),
                    ImageSrc::Data { bytes, .. } => texture(bytes),
                    ImageSrc::Remote(_) => None,
                };
                let remote = matches!(src, ImageSrc::Remote(_));
                if tex.is_none() && !(remote && opts.remote) {
                    // Blocked or missing: its description, if it has one.
                    if !alt.trim().is_empty() {
                        let mut s = style.clone();
                        s.italic = true;
                        let tag = tags.for_style(&s);
                        let mut end = buf.end_iter();
                        buf.insert_with_tags(&mut end, &format!("[{}]", alt.trim()), &[&tag]);
                    }
                    continue;
                }
                let mut end = buf.end_iter();
                let anchor = buf.create_child_anchor(&mut end);
                let pic = picture(tex.as_ref(), *width, *height, max_width - 28);
                if !alt.is_empty() {
                    pic.set_alternative_text(Some(alt));
                }
                if let Some(url) = &style.link {
                    // A picture in a link opens it too (after asking).
                    let tag = tags.for_style(style);
                    let start = buf.iter_at_child_anchor(&anchor);
                    let mut e2 = start;
                    e2.forward_char();
                    buf.apply_tag(&tag, &start, &e2);
                    let _ = url;
                }
                tv.add_child_at_anchor(&pic, &anchor);
                if let ImageSrc::Remote(url) = src {
                    pending_remote.push((pic, url.clone(), *width, *height));
                }
            }
        }
    }
    // Pictures from the internet, fetched now that they're allowed.
    for (pic, url, w, h) in pending_remote {
        let max = max_width - 28;
        crate::rt::spawn_local(async move {
            let r = crate::rt::run(async move { crate::http::fetch("GET", &url, &[("Accept", "image/*")], b"", 8 * 1024 * 1024, 4).await }).await;
            if let Ok(resp) = r {
                if let Some(t) = texture(&resp.body) {
                    pic.set_paintable(Some(&t));
                    size(&pic, w.map(|x| x as i32).unwrap_or(t.width()), h.map(|x| x as i32).unwrap_or(t.height()), max);
                }
            }
        });
    }
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("html-box");
    if !opts.dark {
        frame.add_css_class("paper");
        tv.add_css_class("html-paper");
        if let Some(bg) = doc.background {
            // One style rule per colour for the whole run (a provider per message added up for ever).
            thread_local! {
                static BG_CLASSES: std::cell::RefCell<std::collections::HashSet<(u8, u8, u8)>> = std::cell::RefCell::new(Default::default());
            }
            if BG_CLASSES.with(|c| c.borrow_mut().insert((bg.0, bg.1, bg.2))) {
                let p = gtk::CssProvider::new();
                p.load_from_string(&format!("textview.bg-{0:02x}{1:02x}{2:02x}, textview.bg-{0:02x}{1:02x}{2:02x} text {{ background: rgb({0},{1},{2}); }}", bg.0, bg.1, bg.2));
                gtk::style_context_add_provider_for_display(&tv.display(), &p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
            }
            tv.add_css_class(&format!("bg-{:02x}{:02x}{:02x}", bg.0, bg.1, bg.2));
        }
    }
    frame.append(&tv);
    relayout(&tv);
    frame.upcast()
}


/// A plain-text message, with web links and addresses you can tap (each one asks first).
pub fn render_text(text: &str, on_link: Rc<dyn Fn(String)>) -> gtk::Widget {
    let (tv, links) = view(on_link);
    let buf = tv.buffer();
    let dark = adw::StyleManager::default().is_dark();
    let mut last = 0;
    for (i, (start, end, url)) in crate::mail::html_doc::linkify(text).into_iter().enumerate() {
        if start < last || end > text.len() {
            continue;
        }
        let mut e = buf.end_iter();
        buf.insert(&mut e, &text[last..start]);
        let name = format!("l{i}");
        let tag = gtk::TextTag::new(Some(&name));
        tag.set_underline(gtk::pango::Underline::Single);
        tag.set_foreground_rgba(Some(&accent(dark)));
        buf.tag_table().add(&tag);
        links.borrow_mut().insert(name, url);
        let mut e = buf.end_iter();
        buf.insert_with_tags(&mut e, &text[start..end], &[&tag]);
        last = end;
    }
    let mut e = buf.end_iter();
    buf.insert(&mut e, &text[last..]);
    let all = gtk::TextTag::builder().insert_hyphens(false).build();
    buf.tag_table().add(&all);
    buf.apply_tag(&all, &buf.start_iter(), &buf.end_iter());
    relayout(&tv);
    tv.upcast()
}

/// A text view added to a screen that's already showing keeps the height of its unwrapped text until it's
/// measured again: measured again once it has its width.
fn relayout(tv: &gtk::TextView) {
    for ms in [50u64, 250] {
        let weak = tv.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
            if let Some(tv) = weak.upgrade() {
                tv.queue_resize();
            }
        });
    }
}
