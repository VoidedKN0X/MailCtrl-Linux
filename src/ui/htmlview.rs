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

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::i18n::t;
use crate::picsize;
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
    crate::ui::widgets::follows_width(&tv);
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

/// The most bytes all pictures of one message keep in memory together, and the most pixels they are decoded from.
const KEPT: u64 = 128_000_000;
const SOURCE: u64 = 600_000_000;

/// About the pixels a phone has across a message. The same for every window, so that [Room] counts the same everywhere.
const WIDE: u32 = 1050;

/// The size a picture is kept at: one at least twice as wide as [WIDE] is made smaller.
fn kept(w: u32, h: u32) -> (u32, u32) {
    if w < WIDE * 2 { (w, h) } else { (WIDE, (h as u64 * WIDE as u64 / w as u64).max(1) as u32) }
}

const TOO_LARGE: &str = "This picture is too large to show";

/// Whether a picture that didn't get a place is too large (not damaged, nor a drawing).
fn too_large(bytes: &[u8]) -> bool {
    picsize::sent_opens(bytes) || picsize::size(bytes).is_some_and(|(w, h)| !picsize::fits(w, h, picsize::SENT))
}

/// What is left of [KEPT] and [SOURCE] for the pictures of one message.
pub struct Room(Cell<(u64, u64)>);

impl Default for Room {
    fn default() -> Self {
        Room(Cell::new((KEPT, SOURCE)))
    }
}

impl Room {
    /// The size of a picture, when it opens and still has room; None: it is damaged, a drawing, or too large.
    pub fn take(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let (w, h) = picsize::sent_opens(bytes).then(|| picsize::size(bytes)).flatten()?;
        let (kw, kh) = kept(w, h);
        let (bytes, source) = self.0.get();
        self.0.set((bytes.checked_sub(picsize::pixels(kw, kh) * 4)?, source.checked_sub(picsize::pixels(w, h))?));
        Some((w, h))
    }
}

/// A picture's places in a message: the widgets (gone when the message is closed) and the size it asked for.
type Places = Vec<(glib::WeakRef<gtk::Picture>, Option<u32>, Option<u32>)>;

/// Decodes a picture (PNG, JPEG, GIF, WebP and what else the phone's loaders read) and shows it in all its places: one
/// at a time in the whole app, not on the main thread, and not at all once the message is closed.
async fn show(bytes: Vec<u8>, places: Places, wide: &Wide) {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    if places.iter().all(|p| p.0.upgrade().is_none()) {
        return;
    }
    let decoded = crate::rt::rt().spawn_blocking(move || {
        let _turn = picsize::turn_for(&bytes);
        let t = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()?;
        let (w, h) = (t.width(), t.height());
        Some((smaller(t, kept(w as u32, h as u32)), w, h))
    });
    let Ok(Some((tex, tw, th))) = decoded.await else { return };
    #[cfg(feature = "testhooks")]
    eprintln!("TEST picture {tw}x{th} kept {}x{}", tex.width(), tex.height());
    for (p, w, h) in places {
        if let Some(p) = p.upgrade() {
            p.set_paintable(Some(&tex));
            let (w, h) = asked(w, h, (tw as u32, th as u32));
            wide.size(&p, w, h);
        }
    }
}

/// [t] at the size it is [kept] at: each new pixel is the average of the ones it stands for.
fn smaller(t: gdk::Texture, (nw, nh): (u32, u32)) -> gdk::Texture {
    let (w, h) = (t.width() as usize, t.height() as usize);
    let (nw, nh) = (nw as usize, nh as usize);
    if nw == w {
        return t;
    }
    let mut d = gdk::TextureDownloader::new(&t);
    d.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
    let (px, stride) = d.download_bytes();
    drop((d, t));
    let mut out = Vec::with_capacity(nw * nh * 4);
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, (x + 1) * w / nw);
            let mut sum = [0u32; 4];
            for yy in y0..y1 {
                for p in px[yy * stride + x0 * 4..yy * stride + x1 * 4].chunks_exact(4) {
                    for c in 0..4 {
                        sum[c] += p[c] as u32;
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u32;
            out.extend(sum.map(|c| (c / n) as u8));
        }
    }
    gdk::MemoryTexture::new(nw as i32, nh as i32, gdk::MemoryFormat::R8g8b8a8Premultiplied, &glib::Bytes::from_owned(out), nw * 4).upcast()
}

/// How wide the pictures and lines of a message may be in a window this wide: a wider one would push the page off the
/// screen. (The page's margins, 20 and 4 on either side, and the message's own.)
fn widest(window: i32) -> i32 {
    window.clamp(300, 680) - 48 - 28
}

/// The pictures and lines of one message, which follow when the phone is turned: a message opened on its side was wider than
/// the screen upright.
struct Wide {
    max: Cell<i32>,
    pictures: RefCell<Vec<(glib::WeakRef<gtk::Picture>, i32, i32)>>,
    lines: RefCell<Vec<glib::WeakRef<gtk::Separator>>>,
}

impl Wide {
    /// `p` shows a picture of this size, or less where there is no room for it.
    fn size(&self, p: &gtk::Picture, iw: i32, ih: i32) {
        let (iw, ih) = (iw.max(1), ih.max(1));
        let mut all = self.pictures.borrow_mut();
        all.retain(|(q, ..)| q.upgrade().is_some_and(|q| &q != p));
        all.push((p.downgrade(), iw, ih));
        fit(p, iw, ih, self.max.get());
    }

    fn turned(&self, max: i32) {
        if self.max.replace(max) == max {
            return;
        }
        for (p, iw, ih) in self.pictures.borrow().iter() {
            if let Some(p) = p.upgrade() {
                fit(&p, *iw, *ih, max);
            }
        }
        for l in self.lines.borrow().iter().filter_map(|l| l.upgrade()) {
            l.set_size_request(max, 1);
        }
    }
}

/// The size a picture is shown at: what the message asks for. With only its width or only its height, the other goes along,
/// as in a browser (else there's a gap above and below it).
fn asked(w: Option<u32>, h: Option<u32>, (tw, th): (u32, u32)) -> (i32, i32) {
    let along = |x: u32, of: u32, to: u32| ((x as u64 * to as u64 / of.max(1) as u64).clamp(1, 100_000)) as u32;
    let (w, h) = match (w, h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, along(w, tw, th)),
        (None, Some(h)) => (along(h, th, tw), h),
        (None, None) => (tw, th),
    };
    (w.min(100_000) as i32, h.min(100_000) as i32)
}

fn fit(p: &gtk::Picture, iw: i32, ih: i32, max: i32) {
    let wd = iw.min(max);
    let hd = (ih as f64 * wd as f64 / iw as f64).round() as i32;
    p.set_size_request(wd, hd.max(1));
}

/// Draws [doc] in a text view. [window]: how wide the window is now.
pub fn render(doc: &Doc, opts: &RenderOpts, window: i32, on_link: Rc<dyn Fn(String)>) -> gtk::Widget {
    let (tv, links) = view(on_link);
    let buf = tv.buffer();
    let paper = if opts.dark { (0, 0, 0) } else { doc.background.unwrap_or((255, 255, 255)) };
    let mut tags = Tags { table: buf.tag_table(), cache: HashMap::new(), links, dark: opts.dark, paper, n: 0 };
    let wide = Rc::new(Wide { max: Cell::new(widest(window)), pictures: RefCell::default(), lines: RefCell::default() });
    {
        let wide = wide.clone();
        crate::ui::fit::when_sized(&tv, move |_, window| wide.turned(widest(window)));
    }
    let room = Rc::new(Room::default());
    // Pictures inside the message, each with all its places (the same one can stand there many times).
    let mut inside: Vec<(Option<&str>, &[u8], Option<(u32, u32)>, Places)> = vec![];
    let mut pending_remote: Vec<(glib::WeakRef<gtk::Box>, glib::WeakRef<gtk::Picture>, String, Option<u32>, Option<u32>)> = vec![];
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
                sep.set_size_request(wide.max.get(), 1);
                wide.lines.borrow_mut().push(sep.downgrade());
                sep.set_margin_top(6);
                sep.set_margin_bottom(6);
                tv.add_child_at_anchor(&sep, &anchor);
            }
            Item::Image { src, alt, width, height, style } => {
                let found = match src {
                    ImageSrc::Cid(id) => {
                        let id = if opts.inline_images.contains_key(id) { id } else { id.trim_matches(|c| c == '<' || c == '>') };
                        opts.inline_images.get(id).map(|(_, b)| (Some(id), &b[..]))
                    }
                    ImageSrc::Data { bytes, .. } => Some((None, &bytes[..])),
                    ImageSrc::Remote(_) => None,
                };
                let found = found.map(|(id, b)| {
                    inside.iter().position(|i| id.is_some() && i.0 == id).unwrap_or_else(|| {
                        inside.push((id, b, room.take(b), vec![]));
                        inside.len() - 1
                    })
                });
                let known = found.and_then(|n| inside[n].2);
                let remote = matches!(src, ImageSrc::Remote(_));
                if known.is_none() && !(remote && opts.remote) {
                    if found.is_some_and(|n| too_large(inside[n].1)) {
                        let mut s = style.clone();
                        s.italic = true;
                        let tag = tags.for_style(&s);
                        let mut end = buf.end_iter();
                        buf.insert_with_tags(&mut end, &format!("[{}]", t(TOO_LARGE)), &[&tag]);
                        continue;
                    }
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
                let pic = gtk::Picture::builder().can_shrink(true).content_fit(gtk::ContentFit::Contain).build();
                let (w, h) = known.map_or((width.unwrap_or(24) as i32, height.unwrap_or(24) as i32), |real| asked(*width, *height, real));
                wide.size(&pic, w, h);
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
                if let ImageSrc::Remote(url) = src {
                    let place = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    place.append(&pic);
                    tv.add_child_at_anchor(&place, &anchor);
                    pending_remote.push((place.downgrade(), pic.downgrade(), url.clone(), *width, *height));
                } else if let Some(n) = found {
                    tv.add_child_at_anchor(&pic, &anchor);
                    inside[n].3.push((pic.downgrade(), *width, *height));
                }
            }
        }
    }
    let inside: Vec<_> = inside.into_iter().filter(|i| !i.3.is_empty()).map(|(_, b, _, places)| (b.to_vec(), places)).collect();
    if !inside.is_empty() {
        let wide = wide.clone();
        crate::rt::spawn_local(async move {
            for (bytes, places) in inside {
                show(bytes, places, &wide).await;
            }
        });
    }
    // Pictures from the internet, fetched now that they're allowed.
    for (place, pic, url, w, h) in pending_remote {
        let (room, wide) = (room.clone(), wide.clone());
        crate::rt::spawn_local(async move {
            let r = crate::rt::run(async move { crate::http::fetch("GET", &url, &[("Accept", "image/*")], b"", 8 * 1024 * 1024, 4).await }).await;
            let Ok(resp) = r else { return };
            if room.take(&resp.body).is_some() {
                show(resp.body, vec![(pic, w, h)], &wide).await;
            } else if too_large(&resp.body) {
                if let (Some(place), Some(pic)) = (place.upgrade(), pic.upgrade()) {
                    place.remove(&pic);
                    place.append(&gtk::Label::builder().label(format!("[{}]", t(TOO_LARGE))).wrap(true).xalign(0.0).build());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_keeps_its_shape_when_only_one_side_is_asked_for() {
        assert_eq!(asked(Some(600), None, (1200, 500)), (600, 250));
        assert_eq!(asked(None, Some(50), (1200, 500)), (120, 50));
        assert_eq!(asked(Some(30), Some(40), (1200, 500)), (30, 40));
        assert_eq!(asked(None, None, (1200, 500)), (1200, 500));
        assert_eq!(asked(Some(u32::MAX), None, (1, u32::MAX)), (100_000, 100_000));
        assert_eq!(asked(Some(9), None, (0, 0)), (9, 1));
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\n\0\0\0\x0DIHDR".as_slice(), &w.to_be_bytes(), &h.to_be_bytes(), &[8, 0, 0, 0, 0]].concat()
    }

    #[test]
    fn pictures_of_a_message_fit_in_memory_together() {
        let room = Room::default();
        assert_eq!(room.take(&png(60000, 60000)), None);
        assert!(too_large(&png(60000, 60000)));
        for b in [&b"<svg width=\"9\" height=\"9\">"[..], b"hello", b""] {
            assert_eq!(room.take(b), None);
            assert!(!too_large(b));
        }
        assert_eq!(room.0.get(), (KEPT, SOURCE));
        assert_eq!(kept(3000, 4000), (1050, 1400));
        assert_eq!(kept(2099, 4000), (2099, 4000));
        assert_eq!(kept(65_000_000, 1), (1050, 1));
        // Twelve photos of a phone all show; very tall ones have an end, and so does the work.
        assert!((0..12).all(|_| room.take(&png(3000, 4000)) == Some((3000, 4000))));
        assert!((0..1000).filter(|_| room.take(&png(1000, 8000)).is_some()).count() < 4);
        assert!(too_large(&png(1000, 8000)));
        assert!(room.take(&png(20, 20)).is_some());
        let room = Room::default();
        assert_eq!((0..1000).filter(|_| room.take(&png(10000, 6000)).is_some()).count(), 10);
    }

    #[test]
    fn a_smaller_picture_has_the_same_colours() {
        // 7 x 4 becomes 3 x 1: 2, 2 and 3 pixels wide.
        let (w, h) = (7usize, 4usize);
        let px: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| if x < 4 { [200, 100, y as u8 * 2, 255] } else { [0, 0, 40, 255] })).collect();
        let t = gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::R8g8b8a8Premultiplied, &glib::Bytes::from_owned(px), w * 4).upcast::<gdk::Texture>();
        let s = smaller(t.clone(), (3, 1));
        assert_eq!((s.width(), s.height()), (3, 1));
        let mut d = gdk::TextureDownloader::new(&s);
        d.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
        assert_eq!(&d.download_bytes().0[..12], &[200, 100, 3, 255, 200, 100, 3, 255, 0, 0, 40, 255]);
        assert_eq!(smaller(t, (7, 4)).width(), 7);
    }
}
