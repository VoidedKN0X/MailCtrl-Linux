//! Mail HTML → a small, styled document model, without a browser engine.
//!
//! The HTML of a message is read by a tolerant tokenizer into a light tree (scripts, styles, forms, frames,
//! plugins and hidden preheaders never make it into the output), and the tree is walked (iteratively, no
//! recursion) into a flat list of [`Item`]s: runs of text with a [`Style`], pictures and rules. Nothing in here
//! fetches anything: remote pictures are reported as [`ImageSrc::Remote`] and the caller decides.
//!
//! Text model: `'\n'` ends a line; a blank line is `"\n\n"`; never more than two `'\n'` in a row. A
//! [`Item::Rule`] stands on a line of its own: the text before it ends with `'\n'` and the text after it starts
//! with `'\n'` (unless the rule is first or last).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

// ------------------------------------------------------------------------------------------------
// Public model
// ------------------------------------------------------------------------------------------------

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// h1 = Huge, h2 = Larger, h3 = Large, h4..h6 = Normal (bold). `<font size>` 1-2 = Small, 3 = Normal, 4 = Large,
/// 5 = Larger, 6-7 = Huge. CSS font-size: < 13px Small, < 17.5px Normal, < 22px Large, < 28px Larger, else Huge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Size {
    Small,
    #[default]
    Normal,
    Large,
    Larger,
    Huge,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub mono: bool,
    pub sup: bool,
    pub sub: bool,
    pub size: Size,
    /// Absolute href as written (http, https, mailto, tel; `//host` becomes `https://host`).
    pub link: Option<String>,
    pub color: Option<Rgb>,
    pub background: Option<Rgb>,
    /// Blockquote depth.
    pub quote: u8,
    /// List (and `<dd>`) nesting depth.
    pub indent: u8,
    pub align: Align,
    /// Whitespace kept as written (`<pre>`, `white-space: pre/pre-wrap`).
    pub pre: bool,
    /// Never set: hidden content is dropped instead.
    pub hidden_preheader: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ImageSrc {
    /// Decoded content id (no angle brackets).
    Cid(String),
    Data { mime: String, bytes: Vec<u8> },
    /// http(s) URL.
    Remote(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// Inline run; `'\n'` marks line/paragraph breaks.
    Text { text: String, style: Style },
    Image { src: ImageSrc, alt: String, width: Option<u32>, height: Option<u32>, style: Style },
    /// `<hr>`: a line of its own.
    Rule,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub items: Vec<Item>,
    /// Body bgcolor / style background.
    pub background: Option<Rgb>,
}

/// Converts mail HTML into a [`Doc`]. Never panics; linear-ish in the input size.
pub fn convert(html: &str) -> Doc {
    let tree = parse(html);
    render(&tree)
}

/// True when the HTML refers to pictures, styles or backgrounds on the internet (same semantics as the
/// Android app's `REMOTE` regex: `(?i)(\bsrc\s*=|\bsrcset\s*=|\bbackground\s*=|\bposter\s*=|url\s*\(|@import)\s*["']?\s*(https?:)?//`).
pub fn has_remote(html: &str) -> bool {
    let b = html.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        let c = b[i].to_ascii_lowercase();
        let hit = match c {
            b's' | b'b' | b'p' => {
                if i > 0 && is_word_byte(b[i - 1]) {
                    false
                } else {
                    [&b"srcset"[..], b"src", b"background", b"poster"].iter().any(|kw| {
                        if !starts_ci(&b[i..], kw) {
                            return false;
                        }
                        let j = skip_ws(b, i + kw.len());
                        j < n && b[j] == b'=' && remote_tail(b, j + 1)
                    })
                }
            }
            b'u' => {
                if starts_ci(&b[i..], b"url") {
                    let j = skip_ws(b, i + 3);
                    j < n && b[j] == b'(' && remote_tail(b, j + 1)
                } else {
                    false
                }
            }
            b'@' => starts_ci(&b[i..], b"@import") && remote_tail(b, i + 7),
            _ => false,
        };
        if hit {
            return true;
        }
        i += 1;
    }
    false
}

pub fn any_remote(pages: &[String]) -> bool {
    pages.iter().any(|h| has_remote(h))
}

/// Readable plain text of an HTML message (for quoting in a reply/forward, search and previews).
pub fn to_plain_text(html: &str) -> String {
    doc_to_plain(&convert(html))
}

/// Web links (http, https, `www.` → `https://…`) and e-mail addresses (→ `mailto:…`) in plain text, as byte
/// ranges with the link to open, sorted by position. Trailing punctuation and unbalanced closing brackets are not
/// part of a link.
pub fn linkify(text: &str) -> Vec<(usize, usize, String)> {
    let b = text.as_bytes();
    let n = b.len();
    let mut hits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0;
    while i < n {
        let c = b[i] | 0x20;
        if c == b'h' || c == b'w' {
            let prev = text[..i].chars().next_back();
            let boundary = prev.is_none_or(|p| !p.is_alphanumeric() && p != '_' && p != '@');
            if boundary {
                let http = starts_ci(&b[i..], b"http://") || starts_ci(&b[i..], b"https://");
                let www = !http
                    && starts_ci(&b[i..], b"www.")
                    && prev.is_none_or(|p| !matches!(p, '.' | '/' | '-' | ':' | '%'));
                if http || www {
                    let end = trim_url_end(text, i, url_scan_end(text, i));
                    let raw = &text[i..end];
                    if url_valid(raw, http) {
                        let url = if http { raw.to_string() } else { format!("https://{raw}") };
                        hits.push((i, end, url));
                        i = end;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    // E-mail addresses; like the Android app, an address wins over a web link it overlaps.
    let mut mails: Vec<(usize, usize, String)> = Vec::new();
    let mut from = 0;
    while let Some(p) = text[from..].find('@') {
        let at = from + p;
        from = at + 1;
        let mut s = at;
        while s > 0 && at - s < 256 && is_local_byte(b[s - 1]) {
            s -= 1;
        }
        while s < at && b[s] == b'.' {
            s += 1;
        }
        if s == at {
            continue;
        }
        let mut e = at + 1;
        while e < n && e - at <= 255 && (b[e].is_ascii_alphanumeric() || b[e] == b'.' || b[e] == b'-') {
            e += 1;
        }
        while e > at + 1 && (b[e - 1] == b'.' || b[e - 1] == b'-') {
            e -= 1;
        }
        let domain = &text[at + 1..e];
        if !domain_valid(domain) {
            continue;
        }
        mails.push((s, e, format!("mailto:{}", &text[s..e])));
        from = e;
    }
    if !mails.is_empty() {
        // Both lists are sorted and free of overlaps within themselves: one sweep drops the web links an
        // address overlaps.
        let mut k = 0;
        hits.retain(|h| {
            while k < mails.len() && mails[k].1 <= h.0 {
                k += 1;
            }
            !(k < mails.len() && mails[k].0 < h.1)
        });
        hits.extend(mails);
        hits.sort_by_key(|h| h.0);
    }
    hits
}

// ------------------------------------------------------------------------------------------------
// Small byte helpers
// ------------------------------------------------------------------------------------------------

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'\x0b')
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && is_ws(b[i]) {
        i += 1;
    }
    i
}

fn starts_ci(hay: &[u8], pat: &[u8]) -> bool {
    hay.len() >= pat.len() && hay[..pat.len()].eq_ignore_ascii_case(pat)
}

/// `\s*["']?\s*(https?:)?//` at `i`.
fn remote_tail(b: &[u8], i: usize) -> bool {
    let mut j = skip_ws(b, i);
    if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
        j = skip_ws(b, j + 1);
    }
    let rest = &b[j.min(b.len())..];
    if rest.starts_with(b"//") {
        return true;
    }
    (starts_ci(rest, b"http://") && rest[5..].starts_with(b"//")) || (starts_ci(rest, b"https://") && rest[6..].starts_with(b"//"))
}

fn find_sub(b: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    let mut i = from;
    while i < b.len() {
        let p = b[i..].iter().position(|&c| c == pat[0])?;
        let s = i + p;
        if b[s..].starts_with(pat) {
            return Some(s);
        }
        i = s + 1;
    }
    None
}

fn skip_to_gt(b: &[u8], from: usize) -> usize {
    match b.get(from..).and_then(|r| r.iter().position(|&c| c == b'>')) {
        Some(p) => from + p + 1,
        None => b.len(),
    }
}

// ------------------------------------------------------------------------------------------------
// Tree
// ------------------------------------------------------------------------------------------------

const NONE: u32 = u32::MAX;
/// Open elements deeper than this are ignored (their content goes to the deepest open one).
const MAX_DEPTH: usize = 256;

struct Elem {
    tag: String,
    attrs: Vec<(String, String)>,
    css: Css,
    dropped: bool,
    has_block: bool,
}

impl Elem {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

enum Kind {
    Root,
    Text(String),
    Elem(Box<Elem>),
}

struct Node {
    kind: Kind,
    parent: u32,
    first: u32,
    last: u32,
    next: u32,
}

struct Tree {
    nodes: Vec<Node>,
}

/// Dropped with their content; the tokenizer skips their content as raw text.
const RAW_DROP: &[&str] = &["script", "style", "title", "textarea", "iframe", "noembed", "noframes", "noscript"];
/// Dropped with their content.
const DROP: &[&str] = &[
    "head", "meta", "link", "base", "frame", "frameset", "object", "embed", "applet", "param", "input", "select",
    "option", "optgroup", "datalist", "svg", "math", "template", "audio", "video", "canvas", "map", "area", "source",
    "track", "keygen", "basefont", "bgsound", "xml", "dialog",
];
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta", "param", "source", "track",
    "wbr", "frame", "basefont", "bgsound",
];
const HEAD_OK: &[&str] = &["meta", "link", "style", "script", "title", "base", "noscript", "template", "basefont", "bgsound", "xml"];
const CLOSES_P: &[&str] = &[
    "address", "article", "aside", "blockquote", "center", "details", "dir", "div", "dl", "fieldset", "figcaption",
    "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "main", "menu", "nav",
    "ol", "p", "pre", "section", "summary", "table", "ul", "li", "dd", "dt", "xmp", "listing",
];
const BLOCK_TAGS: &[&str] = &[
    "p", "div", "section", "article", "header", "footer", "main", "aside", "nav", "center", "h1", "h2", "h3", "h4",
    "h5", "h6", "ul", "ol", "li", "dl", "dt", "dd", "blockquote", "pre", "xmp", "listing", "hr", "table", "tr",
    "caption", "address", "figure", "figcaption", "form", "fieldset", "legend", "details", "summary", "hgroup", "dir",
    "menu", "tbody", "thead", "tfoot", "td", "th", "body",
];
const SCOPE: &[&str] = &["td", "th", "table", "caption", "html", "template", "object", "applet", "marquee"];
const P_SCOPE: &[&str] = &["td", "th", "table", "caption", "html", "template", "object", "applet", "marquee", "button"];
const LI_SCOPE: &[&str] = &["ul", "ol", "td", "th", "table", "caption", "html", "template", "object", "applet", "marquee"];
const DL_SCOPE: &[&str] = &["dl", "td", "th", "table", "caption", "html", "template", "object", "applet", "marquee"];
const TABLE_SCOPE: &[&str] = &["table", "html", "template"];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

struct Builder {
    nodes: Vec<Node>,
    stack: Vec<u32>,
    body_seen: bool,
    head_seen: bool,
    head_open: bool,
}

impl Builder {
    fn new() -> Self {
        Builder {
            nodes: vec![Node { kind: Kind::Root, parent: NONE, first: NONE, last: NONE, next: NONE }],
            stack: Vec::new(),
            body_seen: false,
            head_seen: false,
            head_open: false,
        }
    }

    fn cur(&self) -> u32 {
        self.stack.last().copied().unwrap_or(0)
    }

    fn tag(&self, i: u32) -> &str {
        match &self.nodes[i as usize].kind {
            Kind::Elem(e) => &e.tag,
            _ => "",
        }
    }

    fn append(&mut self, kind: Kind) -> u32 {
        let parent = self.cur();
        let idx = self.nodes.len() as u32;
        self.nodes.push(Node { kind, parent, first: NONE, last: NONE, next: NONE });
        let last = self.nodes[parent as usize].last;
        if last == NONE {
            self.nodes[parent as usize].first = idx;
        } else {
            self.nodes[last as usize].next = idx;
        }
        self.nodes[parent as usize].last = idx;
        idx
    }

    /// Position in the stack of an open element named in `names`, not crossing one named in `bounds`; the nearest
    /// one, or with `lowest` the outermost one before the boundary.
    fn find(&self, names: &[&str], bounds: &[&str], lowest: bool) -> Option<usize> {
        let mut found = None;
        for pos in (0..self.stack.len()).rev() {
            let t = self.tag(self.stack[pos]);
            if names.contains(&t) {
                found = Some(pos);
                if !lowest {
                    break;
                }
            } else if bounds.contains(&t) {
                break;
            }
        }
        found
    }

    fn close(&mut self, names: &[&str], bounds: &[&str], lowest: bool) {
        if let Some(p) = self.find(names, bounds, lowest) {
            self.stack.truncate(p);
        }
    }

    fn pop_head(&mut self) {
        if self.head_open {
            self.head_open = false;
            if let Some(p) = (0..self.stack.len()).find(|&p| self.tag(self.stack[p]) == "head") {
                self.stack.truncate(p);
            }
        }
    }

    fn start_tag(&mut self, name: String, attrs: Vec<(String, String)>, self_closing: bool) {
        let name = if name == "image" { "img".to_string() } else { name };
        let n = name.as_str();
        if self.head_open && !HEAD_OK.contains(&n) && !n.contains(':') {
            self.pop_head();
        }
        match n {
            "html" => return,
            "body" => {
                if self.body_seen {
                    return;
                }
                self.body_seen = true;
                self.pop_head();
            }
            "head" => {
                if self.head_seen || self.body_seen {
                    return;
                }
                self.head_seen = true;
                self.head_open = true;
            }
            _ => {}
        }
        if RAW_DROP.contains(&n) {
            return;
        }
        if CLOSES_P.contains(&n) {
            self.close(&["p"], P_SCOPE, false);
        }
        match n {
            "li" => self.close(&["li"], LI_SCOPE, false),
            "dt" | "dd" => self.close(&["dt", "dd"], DL_SCOPE, false),
            "td" | "th" => self.close(&["td", "th"], &["tr", "table", "html", "template"], true),
            "tr" => self.close(&["tr", "td", "th"], &["table", "tbody", "thead", "tfoot", "html", "template"], true),
            "tbody" | "thead" | "tfoot" => {
                self.close(&["tbody", "thead", "tfoot", "tr", "td", "th", "caption"], TABLE_SCOPE, true)
            }
            "a" => self.close(&["a"], SCOPE, false),
            "option" | "optgroup" => {
                if self.tag(self.cur()) == "option" {
                    self.stack.pop();
                }
            }
            _ if HEADINGS.contains(&n) => {
                if HEADINGS.contains(&self.tag(self.cur())) {
                    self.stack.pop();
                }
            }
            _ => {}
        }
        let css = attrs.iter().find(|(k, _)| k == "style").map(|(_, v)| parse_css(v)).unwrap_or_default();
        let dropped = DROP.contains(&n) || css.hidden || attrs.iter().any(|(k, _)| k == "hidden");
        let void = VOID.contains(&n);
        let idx = self.append(Kind::Elem(Box::new(Elem { tag: name, attrs, css, dropped, has_block: false })));
        if !void && !self_closing && self.stack.len() < MAX_DEPTH {
            self.stack.push(idx);
        }
    }

    fn end_tag(&mut self, name: &str) {
        match name {
            "br" => self.start_tag("br".to_string(), Vec::new(), true),
            "html" | "body" => {}
            "head" => self.pop_head(),
            "p" => self.close(&["p"], P_SCOPE, false),
            "li" => self.close(&["li"], LI_SCOPE, false),
            "dd" | "dt" => self.close(&[name], DL_SCOPE, false),
            "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" | "caption" => self.close(&[name], TABLE_SCOPE, false),
            "table" => self.close(&["table"], &["html", "template"], false),
            _ if HEADINGS.contains(&name) => self.close(HEADINGS, SCOPE, false),
            _ => self.close(&[name], SCOPE, false),
        }
    }

    fn text(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let decoded = decode_entities(raw, false);
        let cleaned = clean_zero_width(&decoded);
        if self.head_open {
            if cleaned.bytes().all(is_ws) {
                return;
            }
            self.pop_head();
        }
        let cur = self.cur();
        let mut s: &str = &cleaned;
        if matches!(self.tag(cur), "pre" | "listing") && self.nodes[cur as usize].first == NONE {
            s = s.strip_prefix("\r\n").or_else(|| s.strip_prefix('\n')).unwrap_or(s);
        }
        self.raw_text(s);
    }

    fn raw_text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let cur = self.cur();
        let last = self.nodes[cur as usize].last;
        if last != NONE
            && let Kind::Text(t) = &mut self.nodes[last as usize].kind
        {
            t.push_str(s);
            return;
        }
        self.append(Kind::Text(s.to_string()));
    }

    fn finish(mut self) -> Tree {
        for i in (1..self.nodes.len()).rev() {
            let parent = self.nodes[i].parent;
            let blk = match &self.nodes[i].kind {
                Kind::Elem(e) if !e.dropped => e.has_block || is_block_elem(e),
                _ => false,
            };
            if blk && let Kind::Elem(pe) = &mut self.nodes[parent as usize].kind {
                pe.has_block = true;
            }
        }
        Tree { nodes: self.nodes }
    }
}

fn is_block_elem(e: &Elem) -> bool {
    BLOCK_TAGS.contains(&e.tag.as_str()) || e.css.display == Some(Display::Block)
}

/// The tokenizer: feeds a [`Builder`]. Tolerant of everything; unclosed tags at the end are dropped.
fn parse(html: &str) -> Tree {
    let b = html.as_bytes();
    let n = b.len();
    let mut tb = Builder::new();
    let mut i = 0;
    while i < n {
        let lt = b[i..].iter().position(|&c| c == b'<').map_or(n, |p| i + p);
        if lt > i {
            tb.text(&html[i..lt]);
        }
        if lt >= n {
            break;
        }
        i = lt;
        match b.get(i + 1).copied() {
            Some(c) if c.is_ascii_alphabetic() => {
                let Some((name, attrs, self_closing, end)) = parse_tag(html, i + 1, true) else { break };
                i = end;
                let raw = RAW_DROP.contains(&name.as_str()) || name == "xmp";
                let xmp = name == "xmp";
                let nm = name.clone();
                tb.start_tag(name, attrs, self_closing);
                if raw && !self_closing {
                    match find_end_tag(b, i, &nm) {
                        Some(s) => {
                            if xmp {
                                tb.raw_text(&html[i..s]);
                            }
                            i = skip_to_gt(b, s + 2);
                        }
                        None => {
                            if xmp {
                                tb.raw_text(&html[i..]);
                            }
                            i = n;
                        }
                    }
                    if xmp {
                        tb.end_tag("xmp");
                    }
                }
            }
            Some(b'/') => match b.get(i + 2).copied() {
                Some(c) if c.is_ascii_alphabetic() => {
                    let Some((name, _, _, end)) = parse_tag(html, i + 2, false) else { break };
                    i = end;
                    tb.end_tag(&name);
                }
                Some(b'>') => i += 3,
                Some(_) => i = skip_to_gt(b, i + 2),
                None => {
                    tb.text("</");
                    i = n;
                }
            },
            Some(b'!') => {
                if b[i..].starts_with(b"<!--") {
                    let s = i + 4;
                    i = if b[s..].starts_with(b">") {
                        s + 1
                    } else if b[s..].starts_with(b"->") {
                        s + 2
                    } else {
                        find_sub(b, s, b"-->").map_or(n, |p| p + 3)
                    };
                } else if starts_ci(&b[i..], b"<![cdata[") {
                    i = find_sub(b, i + 9, b"]]>").map_or(n, |p| p + 3);
                } else {
                    i = skip_to_gt(b, i + 2);
                }
            }
            Some(b'?') => i = skip_to_gt(b, i + 2),
            _ => {
                tb.text("<");
                i += 1;
            }
        }
    }
    tb.finish()
}

type RawTag = (String, Vec<(String, String)>, bool, usize);

/// Parses a tag whose name starts at `i`; returns name, attributes, self-closing and the index after `>`, or
/// None when the input ends inside the tag.
fn parse_tag(s: &str, mut i: usize, want_attrs: bool) -> Option<RawTag> {
    let b = s.as_bytes();
    let n = b.len();
    let ns = i;
    while i < n && !is_ws(b[i]) && b[i] != b'/' && b[i] != b'>' {
        i += 1;
    }
    let name = s[ns..i].to_ascii_lowercase();
    let mut attrs: Vec<(String, String)> = Vec::new();
    loop {
        i = skip_ws(b, i);
        if i >= n {
            return None;
        }
        match b[i] {
            b'>' => return Some((name, attrs, false, i + 1)),
            b'/' => {
                i += 1;
                if i < n && b[i] == b'>' {
                    return Some((name, attrs, true, i + 1));
                }
                continue;
            }
            _ => {}
        }
        let a0 = i;
        if b[i] == b'=' {
            i += 1;
        }
        while i < n && !is_ws(b[i]) && b[i] != b'/' && b[i] != b'>' && b[i] != b'=' {
            i += 1;
        }
        let aname = &s[a0..i];
        i = skip_ws(b, i);
        let mut val: Option<&str> = None;
        if i < n && b[i] == b'=' {
            i = skip_ws(b, i + 1);
            if i >= n {
                return None;
            }
            match b[i] {
                q @ (b'"' | b'\'') => {
                    let vs = i + 1;
                    let p = b[vs..].iter().position(|&c| c == q)?;
                    val = Some(&s[vs..vs + p]);
                    i = vs + p + 1;
                }
                b'>' => {}
                _ => {
                    let vs = i;
                    while i < n && !is_ws(b[i]) && b[i] != b'>' {
                        i += 1;
                    }
                    val = Some(&s[vs..i]);
                }
            }
        }
        if want_attrs && attrs.len() < 64 {
            let aname = aname.to_ascii_lowercase();
            if !attrs.iter().any(|(k, _)| *k == aname) {
                let v = val.map(|v| decode_entities(v, true).into_owned()).unwrap_or_default();
                attrs.push((aname, v));
            }
        }
    }
}

fn find_end_tag(b: &[u8], from: usize, name: &str) -> Option<usize> {
    let nb = name.as_bytes();
    let mut i = from;
    while let Some(s) = find_sub(b, i, b"</") {
        let ns = s + 2;
        let ne = ns + nb.len();
        if ne <= b.len() && b[ns..ne].eq_ignore_ascii_case(nb) && (ne == b.len() || is_ws(b[ne]) || b[ne] == b'/' || b[ne] == b'>') {
            return Some(s);
        }
        i = ns;
    }
    None
}

// ------------------------------------------------------------------------------------------------
// Entities and text cleaning
// ------------------------------------------------------------------------------------------------

fn decode_entities(s: &str, attr: bool) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let b = s.as_bytes();
    let n = b.len();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while let Some(p) = b[i..].iter().position(|&c| c == b'&') {
        let amp = i + p;
        let mut j = amp + 1;
        if j < n && b[j] == b'#' {
            j += 1;
            let hex = j < n && (b[j] | 0x20) == b'x';
            if hex {
                j += 1;
            }
            let ds = j;
            let mut val: u32 = 0;
            while j < n {
                let d = if hex { (b[j] as char).to_digit(16) } else { (b[j] as char).to_digit(10) };
                let Some(d) = d else { break };
                val = val.saturating_mul(if hex { 16 } else { 10 }).saturating_add(d).min(0x110000);
                j += 1;
            }
            if j == ds {
                i = amp + 1;
                continue;
            }
            if j < n && b[j] == b';' {
                j += 1;
            }
            out.push_str(&s[last..amp]);
            out.push(numeric_char(val));
            last = j;
            i = j;
            continue;
        }
        let ns = j;
        while j < n && j - ns < 32 && b[j].is_ascii_alphanumeric() {
            j += 1;
        }
        if j == ns {
            i = amp + 1;
            continue;
        }
        let name = &s[ns..j];
        if j < n
            && b[j] == b';'
            && let Some(&c) = entities().get(name)
        {
            out.push_str(&s[last..amp]);
            out.push(c);
            last = j + 1;
            i = j + 1;
            continue;
        }
        // Legacy references without ';' (Latin-1 ones and amp/lt/gt/quot), longest first.
        let mut done = false;
        for k in (2..=name.len().min(6)).rev() {
            let Some(&c) = entities().get(&name[..k]) else { continue };
            if c as u32 > 0xFF {
                continue;
            }
            if attr && b.get(ns + k).is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'=') {
                break;
            }
            out.push_str(&s[last..amp]);
            out.push(c);
            last = ns + k;
            i = last;
            done = true;
            break;
        }
        if !done {
            i = amp + 1;
        }
    }
    out.push_str(&s[last..]);
    Cow::Owned(out)
}

fn numeric_char(v: u32) -> char {
    const CP1252: [u32; 32] = [
        0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0xFFFD,
        0x017D, 0xFFFD, 0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A,
        0x0153, 0xFFFD, 0x017E, 0x0178,
    ];
    let v = match v {
        0x80..=0x9F => CP1252[(v - 0x80) as usize],
        0 | 0x01..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F => 0xFFFD,
        _ => v,
    };
    char::from_u32(v).unwrap_or('\u{FFFD}')
}

/// Zero-width spacers (U+200B, U+FEFF, U+034F, soft hyphen) go; ZWNJ/ZWJ go too unless they sit between two
/// non-ASCII letters/symbols (emoji sequences, Persian, Indic scripts), where they mean something.
fn clean_zero_width(s: &str) -> Cow<'_, str> {
    let is_zw = |c: char| matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{034F}' | '\u{00AD}');
    if !s.chars().any(is_zw) {
        return Cow::Borrowed(s);
    }
    let chars: Vec<char> = s.chars().collect();
    let joinable = |c: Option<&char>| c.is_some_and(|&c| !c.is_ascii() && !c.is_whitespace() && !is_zw(c));
    let mut out = String::with_capacity(s.len());
    for (k, &c) in chars.iter().enumerate() {
        if is_zw(c) {
            let keep = matches!(c, '\u{200C}' | '\u{200D}')
                && k > 0
                && joinable(chars.get(k - 1))
                && joinable(chars.get(k + 1));
            if !keep {
                continue;
            }
        }
        out.push(c);
    }
    Cow::Owned(out)
}

fn entities() -> &'static HashMap<&'static str, char> {
    static MAP: OnceLock<HashMap<&'static str, char>> = OnceLock::new();
    MAP.get_or_init(|| ENTITIES.iter().map(|&(k, v)| (k, char::from_u32(v).unwrap_or('\u{FFFD}'))).collect())
}

#[rustfmt::skip]
const ENTITIES: &[(&str, u32)] = &[
    ("quot",34),("amp",38),("apos",39),("lt",60),("gt",62),("QUOT",34),("AMP",38),("LT",60),("GT",62),
    ("nbsp",160),("iexcl",161),("cent",162),("pound",163),("curren",164),("yen",165),("brvbar",166),("sect",167),
    ("uml",168),("copy",169),("COPY",169),("ordf",170),("laquo",171),("not",172),("shy",173),("reg",174),("REG",174),
    ("macr",175),("deg",176),("plusmn",177),("sup2",178),("sup3",179),("acute",180),("micro",181),("para",182),
    ("middot",183),("cedil",184),("sup1",185),("ordm",186),("raquo",187),("frac14",188),("frac12",189),("frac34",190),
    ("iquest",191),("Agrave",192),("Aacute",193),("Acirc",194),("Atilde",195),("Auml",196),("Aring",197),("AElig",198),
    ("Ccedil",199),("Egrave",200),("Eacute",201),("Ecirc",202),("Euml",203),("Igrave",204),("Iacute",205),("Icirc",206),
    ("Iuml",207),("ETH",208),("Ntilde",209),("Ograve",210),("Oacute",211),("Ocirc",212),("Otilde",213),("Ouml",214),
    ("times",215),("Oslash",216),("Ugrave",217),("Uacute",218),("Ucirc",219),("Uuml",220),("Yacute",221),("THORN",222),
    ("szlig",223),("agrave",224),("aacute",225),("acirc",226),("atilde",227),("auml",228),("aring",229),("aelig",230),
    ("ccedil",231),("egrave",232),("eacute",233),("ecirc",234),("euml",235),("igrave",236),("iacute",237),("icirc",238),
    ("iuml",239),("eth",240),("ntilde",241),("ograve",242),("oacute",243),("ocirc",244),("otilde",245),("ouml",246),
    ("divide",247),("oslash",248),("ugrave",249),("uacute",250),("ucirc",251),("uuml",252),("yacute",253),("thorn",254),
    ("yuml",255),
    ("OElig",338),("oelig",339),("Scaron",352),("scaron",353),("Yuml",376),("fnof",402),("circ",710),("tilde",732),
    ("ensp",8194),("emsp",8195),("emsp13",8196),("emsp14",8197),("numsp",8199),("puncsp",8200),("thinsp",8201),
    ("hairsp",8202),("ZeroWidthSpace",8203),("zwnj",8204),("zwj",8205),("lrm",8206),("rlm",8207),("hyphen",8208),
    ("dash",8208),("ndash",8211),("mdash",8212),("horbar",8213),("Vert",8214),("lsquo",8216),("rsquo",8217),
    ("rsquor",8217),("sbquo",8218),("lsquor",8218),("ldquo",8220),("rdquo",8221),("rdquor",8221),("bdquo",8222),
    ("ldquor",8222),("dagger",8224),("Dagger",8225),("bull",8226),("bullet",8226),("nldr",8229),("hellip",8230),
    ("mldr",8230),("permil",8240),("prime",8242),("Prime",8243),("lsaquo",8249),("rsaquo",8250),("oline",8254),
    ("frasl",8260),("MediumSpace",8287),("NoBreak",8288),("euro",8364),("image",8465),("weierp",8472),("copysr",8471),
    ("real",8476),("trade",8482),("TRADE",8482),("ohm",937),("alefsym",8501),
    ("larr",8592),("uarr",8593),("rarr",8594),("darr",8595),("harr",8596),("crarr",8629),("leftarrow",8592),
    ("rightarrow",8594),("lArr",8656),("uArr",8657),("rArr",8658),("dArr",8659),("hArr",8660),
    ("forall",8704),("part",8706),("exist",8707),("empty",8709),("nabla",8711),("isin",8712),("notin",8713),("ni",8715),
    ("prod",8719),("sum",8721),("minus",8722),("lowast",8727),("radic",8730),("prop",8733),("infin",8734),("ang",8736),
    ("and",8743),("or",8744),("cap",8745),("cup",8746),("int",8747),("there4",8756),("sim",8764),("cong",8773),
    ("asymp",8776),("ne",8800),("equiv",8801),("le",8804),("ge",8805),("sub",8834),("sup",8835),("nsub",8836),
    ("sube",8838),("supe",8839),("oplus",8853),("otimes",8855),("perp",8869),("sdot",8901),("lceil",8968),
    ("rceil",8969),("lfloor",8970),("rfloor",8971),("lang",10216),("rang",10217),("loz",9674),("spades",9824),
    ("clubs",9827),("hearts",9829),("diams",9830),("starf",9733),("star",9734),("phone",9742),("female",9792),
    ("male",9794),("check",10003),("cross",10007),
    ("Alpha",913),("Beta",914),("Gamma",915),("Delta",916),("Epsilon",917),("Zeta",918),("Eta",919),("Theta",920),
    ("Iota",921),("Kappa",922),("Lambda",923),("Mu",924),("Nu",925),("Xi",926),("Omicron",927),("Pi",928),("Rho",929),
    ("Sigma",931),("Tau",932),("Upsilon",933),("Phi",934),("Chi",935),("Psi",936),("Omega",937),
    ("alpha",945),("beta",946),("gamma",947),("delta",948),("epsilon",949),("zeta",950),("eta",951),("theta",952),
    ("iota",953),("kappa",954),("lambda",955),("mu",956),("nu",957),("xi",958),("omicron",959),("pi",960),("rho",961),
    ("sigmaf",962),("sigma",963),("tau",964),("upsilon",965),("phi",966),("chi",967),("psi",968),("omega",969),
    ("thetasym",977),("upsih",978),("piv",982),
    ("Ccaron",268),("ccaron",269),("Dcaron",270),("dcaron",271),("Ecaron",282),("ecaron",283),("Ncaron",327),
    ("ncaron",328),("Rcaron",344),("rcaron",345),("Tcaron",356),("tcaron",357),("Zcaron",381),("zcaron",382),
    ("Uring",366),("uring",367),("Lstrok",321),("lstrok",322),("Nacute",323),("nacute",324),("Sacute",346),
    ("sacute",347),("Zacute",377),("zacute",378),("Zdot",379),("zdot",380),("Aogon",260),("aogon",261),("Eogon",280),
    ("eogon",281),("Cacute",262),("cacute",263),("Odblac",336),("odblac",337),("Udblac",368),("udblac",369),
    ("Gbreve",286),("gbreve",287),("Idot",304),("imath",305),("Scedil",350),("scedil",351),
    ("NewLine",10),("Tab",9),("excl",33),("num",35),("dollar",36),("percnt",37),("lpar",40),("rpar",41),("ast",42),
    ("plus",43),("comma",44),("period",46),("sol",47),("colon",58),("semi",59),("equals",61),("quest",63),
    ("commat",64),("lsqb",91),("bsol",92),("rsqb",93),("Hat",94),("lowbar",95),("grave",96),("lcub",123),
    ("verbar",124),("vert",124),("rcub",125),("half",189),("centerdot",183),
];

// ------------------------------------------------------------------------------------------------
// CSS (inline style attributes only) and colours
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Display {
    Block,
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum FontSize {
    Abs(Size),
    Px(f32),
    Rel(f32),
    Step(i8),
}

#[derive(Clone, Debug, Default)]
struct Css {
    color: Option<Rgb>,
    background: Option<Rgb>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: bool,
    strike: bool,
    align: Option<Align>,
    mono: bool,
    font_size: Option<FontSize>,
    pre: Option<bool>,
    hidden: bool,
    display: Option<Display>,
    width: Option<u32>,
    height: Option<u32>,
    margin_top_zero: bool,
    margin_bottom_zero: bool,
}

fn parse_css(s: &str) -> Css {
    let mut c = Css::default();
    let (mut mt, mut mb) = (None::<bool>, None::<bool>);
    let (mut max_h0, mut overflow_hidden) = (false, false);
    for decl in s.split(';') {
        let Some((p, v)) = decl.split_once(':') else { continue };
        let p = p.trim().to_ascii_lowercase();
        let mut v = v.trim();
        let lv0 = v.to_ascii_lowercase();
        if let Some(pos) = lv0.find("!important") {
            v = v[..pos].trim();
        }
        let lv = v.to_ascii_lowercase();
        let lv = lv.as_str();
        match p.as_str() {
            "color" => {
                if let Some(col) = parse_color(lv) {
                    c.color = Some(col);
                }
            }
            "background-color" => {
                if let Some(col) = parse_color(lv) {
                    c.background = Some(col);
                }
            }
            "background" => {
                if let Some(col) = color_in_shorthand(lv) {
                    c.background = Some(col);
                }
            }
            "font-weight" => {
                c.bold = match lv {
                    "bold" | "bolder" => Some(true),
                    "normal" | "lighter" => Some(false),
                    _ => lv.parse::<f32>().ok().map(|w| w >= 600.0),
                }
            }
            "font-style" => {
                c.italic = match lv {
                    "italic" | "oblique" => Some(true),
                    "normal" => Some(false),
                    _ => None,
                }
            }
            "text-decoration" | "text-decoration-line" => {
                c.underline |= lv.contains("underline");
                c.strike |= lv.contains("line-through");
            }
            "text-align" => {
                c.align = match lv {
                    "center" | "-webkit-center" | "-moz-center" => Some(Align::Center),
                    "right" | "end" | "-webkit-right" => Some(Align::Right),
                    "left" | "start" | "justify" | "-webkit-left" => Some(Align::Left),
                    _ => None,
                }
            }
            "font-family" => {
                c.mono |= ["monospace", "courier", "consolas", "menlo", "monaco", "lucida console", "source code"]
                    .iter()
                    .any(|m| lv.contains(m));
            }
            "font-size" => {
                let fs = parse_font_size(lv);
                if let Some(FontSize::Px(px)) = fs
                    && px <= 1.0
                {
                    c.hidden = true;
                }
                if matches!(fs, Some(FontSize::Rel(r)) if r <= 0.0) {
                    c.hidden = true;
                }
                c.font_size = fs;
            }
            "display" => match lv {
                "none" => c.hidden = true,
                "block" | "flex" | "grid" | "list-item" | "table" => c.display = Some(Display::Block),
                "inline" | "inline-block" | "inline-flex" => c.display = Some(Display::Inline),
                _ => {}
            },
            "visibility" => c.hidden |= lv == "hidden" || lv == "collapse",
            "opacity" => c.hidden |= lv.parse::<f32>().is_ok_and(|o| o <= 0.0) || lv == "0%",
            "max-height" => max_h0 = is_zero_len(lv),
            "overflow" | "overflow-y" => overflow_hidden |= lv == "hidden",
            "white-space" => {
                c.pre = match lv {
                    "pre" | "pre-wrap" | "break-spaces" => Some(true),
                    "normal" | "nowrap" | "pre-line" => Some(false),
                    _ => None,
                }
            }
            "width" => c.width = parse_px(lv),
            "height" => c.height = parse_px(lv),
            "margin" => {
                let t: Vec<&str> = lv.split_whitespace().collect();
                if let Some(first) = t.first() {
                    mt = Some(is_zero_len(first));
                    mb = Some(is_zero_len(t.get(2).unwrap_or(first)));
                }
            }
            "margin-top" => mt = Some(is_zero_len(lv)),
            "margin-bottom" => mb = Some(is_zero_len(lv)),
            _ => {}
        }
    }
    if max_h0 && overflow_hidden {
        c.hidden = true;
    }
    c.margin_top_zero = mt == Some(true);
    c.margin_bottom_zero = mb == Some(true);
    c
}

fn split_number(v: &str) -> Option<(f32, &str)> {
    let end = v.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(v.len());
    let num = v[..end].parse::<f32>().ok()?;
    if !num.is_finite() {
        return None;
    }
    Some((num, v[end..].trim()))
}

fn is_zero_len(v: &str) -> bool {
    split_number(v).is_some_and(|(n, _)| n == 0.0)
}

/// "600", "600px" (CSS: px only, or 0).
fn parse_px(v: &str) -> Option<u32> {
    let (n, unit) = split_number(v.trim())?;
    if n < 0.0 || !(unit.is_empty() || unit.eq_ignore_ascii_case("px")) {
        return None;
    }
    Some(n.min(1e6) as u32)
}

fn parse_font_size(lv: &str) -> Option<FontSize> {
    Some(match lv {
        "xx-small" | "x-small" => FontSize::Abs(Size::Small),
        "small" | "medium" => FontSize::Abs(Size::Normal),
        "large" => FontSize::Abs(Size::Large),
        "x-large" => FontSize::Abs(Size::Larger),
        "xx-large" | "xxx-large" => FontSize::Abs(Size::Huge),
        "smaller" => FontSize::Step(-1),
        "larger" => FontSize::Step(1),
        _ => {
            let (n, unit) = split_number(lv)?;
            match unit {
                "px" => FontSize::Px(n),
                "" if n == 0.0 => FontSize::Px(0.0),
                "pt" => FontSize::Px(n * 4.0 / 3.0),
                "em" => FontSize::Rel(n),
                "rem" => FontSize::Px(n * 16.0),
                "%" => FontSize::Rel(n / 100.0),
                _ => return None,
            }
        }
    })
}

fn size_px(s: Size) -> f32 {
    match s {
        Size::Small => 12.0,
        Size::Normal => 16.0,
        Size::Large => 19.0,
        Size::Larger => 24.0,
        Size::Huge => 32.0,
    }
}

fn px_size(px: f32) -> Size {
    if px < 13.0 {
        Size::Small
    } else if px < 17.5 {
        Size::Normal
    } else if px < 22.0 {
        Size::Large
    } else if px < 28.0 {
        Size::Larger
    } else {
        Size::Huge
    }
}

fn step_size(s: Size, d: i8) -> Size {
    const ORDER: [Size; 5] = [Size::Small, Size::Normal, Size::Large, Size::Larger, Size::Huge];
    let i = ORDER.iter().position(|&x| x == s).unwrap_or(1) as i32 + d as i32;
    ORDER[i.clamp(0, 4) as usize]
}

fn apply_size(cur: Size, fs: FontSize) -> Size {
    match fs {
        FontSize::Abs(s) => s,
        FontSize::Px(px) => px_size(px),
        FontSize::Rel(f) => px_size(size_px(cur) * f),
        FontSize::Step(d) => step_size(cur, d),
    }
}

/// `<font size>`: 1..7, or +n / -n relative to 3.
fn font_tag_size(v: &str) -> Option<Size> {
    let v = v.trim();
    let n: i32 = if let Some(r) = v.strip_prefix('+') {
        3 + r.trim().parse::<i32>().ok()?
    } else if let Some(r) = v.strip_prefix('-') {
        3 - r.trim().parse::<i32>().ok()?
    } else {
        v.parse().ok()?
    };
    Some(match n.clamp(1, 7) {
        1 | 2 => Size::Small,
        3 => Size::Normal,
        4 => Size::Large,
        5 => Size::Larger,
        _ => Size::Huge,
    })
}

/// A CSS colour value: #rgb, #rgba, #rrggbb, #rrggbbaa, rgb()/rgba() (alpha < 0.3 → None), names;
/// `transparent` → None.
fn parse_color(v: &str) -> Option<Rgb> {
    let l = v.trim().to_ascii_lowercase();
    if let Some(h) = l.strip_prefix('#') {
        return parse_hex(h);
    }
    if l.starts_with("rgb") {
        return parse_rgb_fn(&l);
    }
    named_color(&l)
}

/// Colour attributes (bgcolor, color) also accept bare hex digits.
fn parse_legacy_color(v: &str) -> Option<Rgb> {
    let t = v.trim();
    parse_color(t).or_else(|| {
        if (t.len() == 3 || t.len() == 6) && t.bytes().all(|c| c.is_ascii_hexdigit()) { parse_hex(t) } else { None }
    })
}

fn parse_hex(h: &str) -> Option<Rgb> {
    if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let d = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|x| x * 17);
    let dd = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    let (rgb, a) = match h.len() {
        3 => ((d(0)?, d(1)?, d(2)?), 255),
        4 => ((d(0)?, d(1)?, d(2)?), d(3)?),
        6 => ((dd(0)?, dd(2)?, dd(4)?), 255),
        8 => ((dd(0)?, dd(2)?, dd(4)?), dd(6)?),
        _ => return None,
    };
    if (a as f32) / 255.0 < 0.3 { None } else { Some(rgb) }
}

fn parse_rgb_fn(l: &str) -> Option<Rgb> {
    let open = l.find('(')?;
    let close = l[open..].find(')').map_or(l.len(), |p| open + p);
    let parts: Vec<&str> =
        l[open + 1..close].split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
    if parts.len() < 3 {
        return None;
    }
    let comp = |p: &str| -> Option<u8> {
        let v = if let Some(pc) = p.strip_suffix('%') { pc.parse::<f32>().ok()? * 2.55 } else { p.parse::<f32>().ok()? };
        if !v.is_finite() {
            return None;
        }
        Some(v.round().clamp(0.0, 255.0) as u8)
    };
    let rgb = (comp(parts[0])?, comp(parts[1])?, comp(parts[2])?);
    if let Some(a) = parts.get(3) {
        let a = if let Some(pc) = a.strip_suffix('%') { pc.parse::<f32>().ok()? / 100.0 } else { a.parse::<f32>().ok()? };
        if a.is_nan() || a < 0.3 {
            return None;
        }
    }
    Some(rgb)
}

/// The colour in a `background` shorthand (never a picture).
fn color_in_shorthand(lv: &str) -> Option<Rgb> {
    let mut rest = String::with_capacity(lv.len());
    let mut s = lv;
    while let Some(p) = s.find("url(") {
        rest.push_str(&s[..p]);
        rest.push(' ');
        s = s[p..].find(')').map_or("", |q| &s[p + q + 1..]);
    }
    rest.push_str(s);
    if let Some(p) = rest.find("rgb") {
        return parse_rgb_fn(&rest[p..]);
    }
    for tok in rest.split(|c: char| c.is_whitespace() || c == ',') {
        if tok.starts_with('#') {
            return parse_color(tok);
        }
        if tok == "transparent" {
            return None;
        }
        if let Some(c) = named_color(tok) {
            return Some(c);
        }
    }
    None
}

fn named_color(name: &str) -> Option<Rgb> {
    let i = COLORS.binary_search_by(|(k, _)| k.cmp(&name)).ok()?;
    let v = COLORS[i].1;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// CSS named colours, sorted by name.
#[rustfmt::skip]
const COLORS: &[(&str, u32)] = &[
    ("aliceblue",0xf0f8ff),("antiquewhite",0xfaebd7),("aqua",0x00ffff),("aquamarine",0x7fffd4),("azure",0xf0ffff),
    ("beige",0xf5f5dc),("bisque",0xffe4c4),("black",0x000000),("blanchedalmond",0xffebcd),("blue",0x0000ff),
    ("blueviolet",0x8a2be2),("brown",0xa52a2a),("burlywood",0xdeb887),("cadetblue",0x5f9ea0),("chartreuse",0x7fff00),
    ("chocolate",0xd2691e),("coral",0xff7f50),("cornflowerblue",0x6495ed),("cornsilk",0xfff8dc),("crimson",0xdc143c),
    ("cyan",0x00ffff),("darkblue",0x00008b),("darkcyan",0x008b8b),("darkgoldenrod",0xb8860b),("darkgray",0xa9a9a9),
    ("darkgreen",0x006400),("darkgrey",0xa9a9a9),("darkkhaki",0xbdb76b),("darkmagenta",0x8b008b),
    ("darkolivegreen",0x556b2f),("darkorange",0xff8c00),("darkorchid",0x9932cc),("darkred",0x8b0000),
    ("darksalmon",0xe9967a),("darkseagreen",0x8fbc8f),("darkslateblue",0x483d8b),("darkslategray",0x2f4f4f),
    ("darkslategrey",0x2f4f4f),("darkturquoise",0x00ced1),("darkviolet",0x9400d3),("deeppink",0xff1493),
    ("deepskyblue",0x00bfff),("dimgray",0x696969),("dimgrey",0x696969),("dodgerblue",0x1e90ff),("firebrick",0xb22222),
    ("floralwhite",0xfffaf0),("forestgreen",0x228b22),("fuchsia",0xff00ff),("gainsboro",0xdcdcdc),
    ("ghostwhite",0xf8f8ff),("gold",0xffd700),("goldenrod",0xdaa520),("gray",0x808080),("green",0x008000),
    ("greenyellow",0xadff2f),("grey",0x808080),("honeydew",0xf0fff0),("hotpink",0xff69b4),("indianred",0xcd5c5c),
    ("indigo",0x4b0082),("ivory",0xfffff0),("khaki",0xf0e68c),("lavender",0xe6e6fa),("lavenderblush",0xfff0f5),
    ("lawngreen",0x7cfc00),("lemonchiffon",0xfffacd),("lightblue",0xadd8e6),("lightcoral",0xf08080),
    ("lightcyan",0xe0ffff),("lightgoldenrodyellow",0xfafad2),("lightgray",0xd3d3d3),("lightgreen",0x90ee90),
    ("lightgrey",0xd3d3d3),("lightpink",0xffb6c1),("lightsalmon",0xffa07a),("lightseagreen",0x20b2aa),
    ("lightskyblue",0x87cefa),("lightslategray",0x778899),("lightslategrey",0x778899),("lightsteelblue",0xb0c4de),
    ("lightyellow",0xffffe0),("lime",0x00ff00),("limegreen",0x32cd32),("linen",0xfaf0e6),("magenta",0xff00ff),
    ("maroon",0x800000),("mediumaquamarine",0x66cdaa),("mediumblue",0x0000cd),("mediumorchid",0xba55d3),
    ("mediumpurple",0x9370db),("mediumseagreen",0x3cb371),("mediumslateblue",0x7b68ee),("mediumspringgreen",0x00fa9a),
    ("mediumturquoise",0x48d1cc),("mediumvioletred",0xc71585),("midnightblue",0x191970),("mintcream",0xf5fffa),
    ("mistyrose",0xffe4e1),("moccasin",0xffe4b5),("navajowhite",0xffdead),("navy",0x000080),("oldlace",0xfdf5e6),
    ("olive",0x808000),("olivedrab",0x6b8e23),("orange",0xffa500),("orangered",0xff4500),("orchid",0xda70d6),
    ("palegoldenrod",0xeee8aa),("palegreen",0x98fb98),("paleturquoise",0xafeeee),("palevioletred",0xdb7093),
    ("papayawhip",0xffefd5),("peachpuff",0xffdab9),("peru",0xcd853f),("pink",0xffc0cb),("plum",0xdda0dd),
    ("powderblue",0xb0e0e6),("purple",0x800080),("rebeccapurple",0x663399),("red",0xff0000),("rosybrown",0xbc8f8f),
    ("royalblue",0x4169e1),("saddlebrown",0x8b4513),("salmon",0xfa8072),("sandybrown",0xf4a460),("seagreen",0x2e8b57),
    ("seashell",0xfff5ee),("sienna",0xa0522d),("silver",0xc0c0c0),("skyblue",0x87ceeb),("slateblue",0x6a5acd),
    ("slategray",0x708090),("slategrey",0x708090),("snow",0xfffafa),("springgreen",0x00ff7f),("steelblue",0x4682b4),
    ("tan",0xd2b48c),("teal",0x008080),("thistle",0xd8bfd8),("tomato",0xff6347),("turquoise",0x40e0d0),
    ("violet",0xee82ee),("wheat",0xf5deb3),("white",0xffffff),("whitesmoke",0xf5f5f5),("yellow",0xffff00),
    ("yellowgreen",0x9acd32),
];

// ------------------------------------------------------------------------------------------------
// URLs and pictures
// ------------------------------------------------------------------------------------------------

/// Link targets kept: http, https, mailto, tel (and `//host` as https). Everything else (relative, `#anchor`,
/// javascript:, data:, vbscript:, file:, …) is dropped.
fn clean_href(h: &str) -> Option<String> {
    let h: String = h.trim().chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    if h.starts_with("//") {
        return if h.len() > 2 { Some(format!("https:{h}")) } else { None };
    }
    let colon = h.find(':')?;
    let scheme = &h[..colon];
    if scheme.is_empty() || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)) {
        return None;
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "mailto" | "tel" if h.len() > colon + 1 => Some(h),
        _ => None,
    }
}

fn parse_img_src(src: &str) -> Option<ImageSrc> {
    let s = src.trim();
    let b = s.as_bytes();
    if starts_ci(b, b"cid:") {
        let id = String::from_utf8_lossy(&percent_decode(&s[4..])).into_owned();
        let id = id.trim().trim_start_matches('<').trim_end_matches('>').to_string();
        return if id.is_empty() { None } else { Some(ImageSrc::Cid(id)) };
    }
    if starts_ci(b, b"data:") {
        let (meta, payload) = s[5..].split_once(',')?;
        let mut parts = meta.split(';');
        let mime = parts.next()?.trim().to_ascii_lowercase();
        if !mime.starts_with("image/") || mime.len() <= 6 {
            return None;
        }
        let base64 = parts.any(|p| p.trim().eq_ignore_ascii_case("base64"));
        let bytes = if base64 { base64_decode(payload)? } else { percent_decode(payload) };
        return if bytes.is_empty() { None } else { Some(ImageSrc::Data { mime, bytes }) };
    }
    if starts_ci(b, b"http://") || starts_ci(b, b"https://") {
        return if s.len() > 8 { Some(ImageSrc::Remote(s.to_string())) } else { None };
    }
    if s.starts_with("//") && s.len() > 2 {
        return Some(ImageSrc::Remote(format!("https:{s}")));
    }
    None
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Standard or URL-safe base64; whitespace ignored, padding optional. None when anything else is in it.
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits, mut count) = (0u32, 0u32, 0usize);
    let mut ended = false;
    for &c in s.as_bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                ended = true;
                continue;
            }
            b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' => continue,
            b'%' => return None,
            _ => return None,
        };
        if ended {
            return None;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        count += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if count % 4 == 1 {
        return None;
    }
    Some(out)
}

// ------------------------------------------------------------------------------------------------
// Rendering: tree → items
// ------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Emitter {
    items: Vec<Item>,
    /// Newlines wanted before the next content (1 = new line, 2 = blank line).
    pending_break: u8,
    /// The current line holds something (text, a space, a picture, a rule).
    line_has_content: bool,
    trailing_nl: u8,
    /// A list marker was just written: block starts inside the item stay on its line.
    after_marker: bool,
}

fn newline_style(s: &Style) -> Style {
    Style { link: None, underline: false, strike: false, sup: false, sub: false, ..s.clone() }
}

impl Emitter {
    fn request_break(&mut self, n: u8) {
        if !self.after_marker && n > self.pending_break {
            self.pending_break = n;
        }
    }

    fn ends_with_space(&self) -> bool {
        matches!(self.items.last(), Some(Item::Text { text, .. }) if text.ends_with(' '))
    }

    /// A collapsible space: written now, trimmed again if the line ends right after it.
    fn space(&mut self, st: &Style) {
        if self.pending_break == 0 && self.line_has_content && !self.ends_with_space() {
            self.append(" ", st);
        }
    }

    fn append(&mut self, s: &str, st: &Style) {
        if let Some(Item::Text { text, style }) = self.items.last_mut()
            && style == st
        {
            text.push_str(s);
            return;
        }
        self.items.push(Item::Text { text: s.to_string(), style: st.clone() });
    }

    fn prepare(&mut self, st: &Style) {
        if self.pending_break > 0 {
            let n = self.pending_break;
            self.pending_break = 0;
            if !self.items.is_empty() {
                self.ensure(n, st);
            }
        }
        self.after_marker = false;
    }

    fn word(&mut self, w: &str, st: &Style) {
        self.prepare(st);
        self.append(w, st);
        self.line_has_content = true;
        self.trailing_nl = 0;
    }

    fn count_trailing_nl(&self) -> u8 {
        let mut n = 0u8;
        for it in self.items.iter().rev() {
            let Item::Text { text, .. } = it else { break };
            let k = text.bytes().rev().take_while(|&c| c == b'\n').count();
            n = n.saturating_add(k.min(3) as u8);
            if k < text.len() || n >= 3 {
                break;
            }
        }
        n
    }

    fn trim_trailing(&mut self) {
        while let Some(Item::Text { text, .. }) = self.items.last_mut() {
            let t = text.trim_end_matches([' ', '\u{a0}', '\t']).len();
            text.truncate(t);
            if text.is_empty() {
                self.items.pop();
            } else {
                break;
            }
        }
    }

    fn push_nl(&mut self, next: &Style) {
        let st = match self.items.last() {
            Some(Item::Text { style, .. }) | Some(Item::Image { style, .. }) => newline_style(style),
            _ => newline_style(next),
        };
        self.append("\n", &st);
        self.trailing_nl = self.trailing_nl.saturating_add(1);
    }

    /// Ends the current line if it has anything, then adds newlines up to `n` in a row (at most 2).
    fn ensure(&mut self, n: u8, next: &Style) {
        if self.line_has_content {
            self.end_line(next);
        }
        self.trailing_nl = self.count_trailing_nl();
        while self.trailing_nl < n.min(2) {
            self.push_nl(next);
        }
    }

    fn end_line(&mut self, next: &Style) {
        self.trim_trailing();
        self.trailing_nl = self.count_trailing_nl();
        if self.trailing_nl < 2 && !self.items.is_empty() {
            self.push_nl(next);
        }
        self.line_has_content = false;
    }

    /// `<br>` and newlines in preformatted text.
    fn newline(&mut self, st: &Style) {
        self.prepare(st);
        if self.items.is_empty() {
            return;
        }
        if self.line_has_content {
            self.end_line(st);
        } else if self.trailing_nl < 2 {
            self.push_nl(st);
        }
    }

    fn image(&mut self, item: Item, st: &Style) {
        self.prepare(st);
        self.items.push(item);
        self.line_has_content = true;
        self.trailing_nl = 0;
    }

    fn rule(&mut self, st: &Style) {
        self.after_marker = false;
        self.request_break(1);
        self.prepare(st);
        if self.line_has_content {
            self.end_line(st);
        }
        self.items.push(Item::Rule);
        self.line_has_content = true;
        self.trailing_nl = 0;
        self.request_break(1);
    }

    fn finish(mut self) -> Vec<Item> {
        while let Some(Item::Text { text, .. }) = self.items.last_mut() {
            let t = text.trim_end_matches(char::is_whitespace).len();
            text.truncate(t);
            if text.is_empty() {
                self.items.pop();
            } else {
                break;
            }
        }
        while let Some(Item::Text { text, .. }) = self.items.first_mut() {
            let t = text.trim_start_matches('\n');
            if t.is_empty() {
                self.items.remove(0);
                continue;
            }
            if t.len() != text.len() {
                *text = t.to_string();
            }
            break;
        }
        self.items
    }
}

fn emit_text(em: &mut Emitter, text: &str, st: &Style) {
    if st.pre {
        let mut seg = 0;
        let b = text.as_bytes();
        for (i, &c) in b.iter().enumerate() {
            if c == b'\n' || c == b'\r' {
                if i > seg {
                    em.word(&text[seg..i], st);
                }
                if c == b'\n' || b.get(i + 1) != Some(&b'\n') {
                    em.newline(st);
                }
                seg = i + 1;
            }
        }
        if seg < text.len() {
            em.word(&text[seg..], st);
        }
        return;
    }
    let mut start: Option<usize> = None;
    for (i, c) in text.bytes().enumerate() {
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
            if let Some(s) = start.take() {
                em.word(&text[s..i], st);
            }
            em.space(st);
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        em.word(&text[s..], st);
    }
}

fn parse_align(v: &str) -> Option<Align> {
    match v.trim().to_ascii_lowercase().as_str() {
        "center" | "middle" => Some(Align::Center),
        "right" => Some(Align::Right),
        "left" | "justify" => Some(Align::Left),
        _ => None,
    }
}

const ALIGN_TAGS: &[&str] = &[
    "p", "div", "h1", "h2", "h3", "h4", "h5", "h6", "td", "th", "tr", "table", "tbody", "thead", "tfoot", "center",
    "caption", "section", "header", "footer", "article", "main", "aside", "nav", "blockquote", "li", "ul", "ol", "dl",
    "dt", "dd", "pre", "address", "figure", "figcaption", "form", "fieldset", "body",
];

fn compute_style(p: &Style, e: &Elem) -> Style {
    let tag = e.tag.as_str();
    let mut s = p.clone();
    match tag {
        "b" | "strong" | "th" => s.bold = true,
        "i" | "em" | "cite" | "var" | "dfn" => s.italic = true,
        "u" | "ins" => s.underline = true,
        "s" | "strike" | "del" => s.strike = true,
        "code" | "tt" | "kbd" | "samp" => s.mono = true,
        "pre" | "xmp" | "listing" => {
            s.mono = true;
            s.pre = true;
        }
        "sup" => s.sup = true,
        "sub" => s.sub = true,
        "small" => s.size = step_size(s.size, -1),
        "big" => s.size = step_size(s.size, 1),
        "h1" => (s.bold, s.size) = (true, Size::Huge),
        "h2" => (s.bold, s.size) = (true, Size::Larger),
        "h3" => (s.bold, s.size) = (true, Size::Large),
        "h4" | "h5" | "h6" => (s.bold, s.size) = (true, Size::Normal),
        "center" => s.align = Align::Center,
        "blockquote" => s.quote = s.quote.saturating_add(1),
        "ul" | "ol" | "menu" | "dir" | "dd" => s.indent = s.indent.saturating_add(1),
        "mark" => s.background = Some((255, 255, 0)),
        "a" => {
            if let Some(h) = e.attr("href").and_then(clean_href) {
                s.link = Some(h);
            }
        }
        "font" => {
            if let Some(c) = e.attr("color").and_then(parse_legacy_color) {
                s.color = Some(c);
            }
            if let Some(z) = e.attr("size").and_then(font_tag_size) {
                s.size = z;
            }
            if let Some(f) = e.attr("face") {
                let f = f.to_ascii_lowercase();
                if ["monospace", "courier", "consolas", "menlo", "monaco"].iter().any(|m| f.contains(m)) {
                    s.mono = true;
                }
            }
        }
        _ => {}
    }
    if matches!(tag, "td" | "th" | "tr" | "table" | "tbody" | "thead" | "tfoot")
        && let Some(c) = e.attr("bgcolor").and_then(parse_legacy_color)
    {
        s.background = Some(c);
    }
    let blockish = ALIGN_TAGS.contains(&tag);
    if blockish && let Some(a) = e.attr("align").and_then(parse_align) {
        s.align = a;
    }
    let c = &e.css;
    if let Some(col) = c.color {
        s.color = Some(col);
    }
    if let Some(bg) = c.background
        && tag != "body"
    {
        s.background = Some(bg);
    }
    if let Some(b) = c.bold {
        s.bold = b;
    }
    if let Some(i) = c.italic {
        s.italic = i;
    }
    s.underline |= c.underline;
    s.strike |= c.strike;
    if let Some(a) = c.align
        && (blockish || c.display == Some(Display::Block))
    {
        s.align = a;
    }
    s.mono |= c.mono;
    if let Some(fs) = c.font_size {
        s.size = apply_size(s.size, fs);
    }
    if let Some(pre) = c.pre {
        s.pre = pre;
    }
    s
}

/// Newlines (before, after) a block: 2 = paragraph (blank line), 1 = own line, 0 = inline. A zero top/bottom
/// margin in the element's style (or Outlook's MsoNormal class) makes that side a plain line break.
fn block_break(e: &Elem, in_list: bool) -> (u8, u8) {
    let tag = e.tag.as_str();
    let para = |e: &Elem| (if e.css.margin_top_zero { 1 } else { 2 }, if e.css.margin_bottom_zero { 1 } else { 2 });
    let mut bk = match tag {
        "p" => {
            let mso = e.attr("class").is_some_and(|c| c.to_ascii_lowercase().contains("msonormal"));
            if mso { (1, 1) } else { para(e) }
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "dl" | "pre" | "xmp" | "listing" | "figure" => para(e),
        "ul" | "ol" | "menu" | "dir" => {
            if in_list { (1, 1) } else { para(e) }
        }
        "div" | "section" | "article" | "header" | "footer" | "main" | "aside" | "nav" | "center" | "address"
        | "form" | "fieldset" | "legend" | "details" | "summary" | "figcaption" | "hgroup" | "caption" | "table"
        | "tr" | "dt" | "dd" | "body" | "blockquote" | "li" => (1, 1),
        _ => (0, 0),
    };
    let structural = matches!(tag, "table" | "tr" | "td" | "th" | "li" | "body" | "tbody" | "thead" | "tfoot");
    match e.css.display {
        Some(Display::Block) if bk == (0, 0) && !structural => bk = (1, 1),
        Some(Display::Inline) if !structural => bk = (0, 0),
        _ => {}
    }
    bk
}

struct List {
    ordered: bool,
    counter: i64,
    kind: u8,
}

fn list_label(n: i64, kind: u8) -> String {
    match kind {
        b'a' | b'A' if n > 0 => {
            let mut s = Vec::new();
            let mut v = n;
            while v > 0 {
                v -= 1;
                s.push(b'a' + (v % 26) as u8);
                v /= 26;
            }
            s.reverse();
            let s = String::from_utf8(s).unwrap_or_default();
            if kind == b'A' { s.to_ascii_uppercase() } else { s }
        }
        b'i' | b'I' if n > 0 && n < 4000 => {
            const R: [(i64, &str); 13] = [
                (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"),
                (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
            ];
            let mut v = n;
            let mut s = String::new();
            for (val, sym) in R {
                while v >= val {
                    s.push_str(sym);
                    v -= val;
                }
            }
            if kind == b'I' { s.to_ascii_uppercase() } else { s }
        }
        _ => n.to_string(),
    }
}

/// `width`/`height` attributes: "600" or "600px"; percentages and other units are None.
fn parse_dim_attr(v: &str) -> Option<u32> {
    parse_px(v)
}

fn render_image(em: &mut Emitter, e: &Elem, st: &Style) {
    let w = e.css.width.or_else(|| e.attr("width").and_then(parse_dim_attr));
    let h = e.css.height.or_else(|| e.attr("height").and_then(parse_dim_attr));
    // Tracking pixels and spacers.
    if w.is_some_and(|w| w <= 2) || h.is_some_and(|h| h <= 2) {
        return;
    }
    let Some(src) = e.attr("src").and_then(parse_img_src) else { return };
    let alt = clean_zero_width(e.attr("alt").unwrap_or("")).split_whitespace().collect::<Vec<_>>().join(" ");
    let block = e.css.display == Some(Display::Block);
    if block {
        em.request_break(1);
    }
    let mut ist = st.clone();
    ist.pre = false;
    em.image(Item::Image { src, alt, width: w, height: h, style: ist }, st);
    if block {
        em.request_break(1);
    }
}

struct Frame {
    style: Style,
    next: u32,
    exit_break: u8,
    cell: bool,
    list: bool,
}

fn render(tree: &Tree) -> Doc {
    let mut em = Emitter::default();
    let mut background = None;
    let mut body_done = false;
    let mut lists: Vec<List> = Vec::new();
    let mut stack: Vec<Frame> = vec![Frame {
        style: Style::default(),
        next: tree.nodes[0].first,
        exit_break: 0,
        cell: false,
        list: false,
    }];
    while let Some(top) = stack.last_mut() {
        let c = top.next;
        if c == NONE {
            let f = stack.pop().unwrap_or_else(|| unreachable!());
            if f.exit_break > 0 {
                em.request_break(f.exit_break);
            }
            if f.cell
                && let Some(p) = stack.last()
            {
                em.space(&p.style);
            }
            if f.list {
                lists.pop();
            }
            continue;
        }
        let node = &tree.nodes[c as usize];
        top.next = node.next;
        let pstyle = &stack[stack.len() - 1].style;
        let e = match &node.kind {
            Kind::Text(t) => {
                emit_text(&mut em, t, pstyle);
                continue;
            }
            Kind::Root => continue,
            Kind::Elem(e) => e,
        };
        if e.dropped {
            continue;
        }
        let tag = e.tag.as_str();
        let st = compute_style(pstyle, e);
        match tag {
            "br" => {
                em.newline(&st);
                continue;
            }
            "hr" => {
                em.rule(&st);
                continue;
            }
            "img" => {
                render_image(&mut em, e, &st);
                continue;
            }
            "wbr" | "col" | "colgroup" => continue,
            "body" if !body_done => {
                body_done = true;
                background = e.css.background.or_else(|| e.attr("bgcolor").and_then(parse_legacy_color));
            }
            _ => {}
        }
        let (mut bk, mut after) = block_break(e, !lists.is_empty());
        let mut cell = false;
        if matches!(tag, "td" | "th") {
            if e.has_block {
                (bk, after) = (1, 1);
            } else {
                cell = true;
                em.space(pstyle);
            }
        }
        if bk > 0 {
            if tag == "li" {
                em.after_marker = false;
            }
            em.request_break(bk);
        }
        let mut list = false;
        if matches!(tag, "ul" | "ol" | "menu" | "dir") {
            let ordered = tag == "ol";
            let counter = e.attr("start").and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(1);
            let kind = e.attr("type").and_then(|t| t.bytes().next()).unwrap_or(b'1');
            lists.push(List { ordered, counter, kind });
            list = true;
        }
        if tag == "li" {
            let label = match lists.last_mut() {
                Some(l) if l.ordered => {
                    if let Some(v) = e.attr("value").and_then(|v| v.trim().parse::<i64>().ok()) {
                        l.counter = v;
                    }
                    let s = format!("{}. ", list_label(l.counter, l.kind));
                    l.counter = l.counter.saturating_add(1);
                    s
                }
                _ => "• ".to_string(),
            };
            let mut ms = newline_style(&st);
            ms.pre = false;
            em.word(&label, &ms);
            em.after_marker = true;
        }
        stack.push(Frame { style: st, next: node.first, exit_break: after, cell, list });
    }
    Doc { items: em.finish(), background }
}

// ------------------------------------------------------------------------------------------------
// Plain text
// ------------------------------------------------------------------------------------------------

struct PlainWriter {
    out: String,
    at_line_start: bool,
    /// A picture without alt text was left out: a space right after it would double the one before it.
    eat_space: bool,
}

impl PlainWriter {
    fn prefix(st: Option<&Style>) -> String {
        let Some(st) = st else { return String::new() };
        let mut p = "> ".repeat(st.quote as usize);
        p.push_str(&"  ".repeat(st.indent.saturating_sub(1) as usize));
        p
    }

    fn write(&mut self, text: &str, st: Option<&Style>) {
        for ch in text.chars() {
            if std::mem::take(&mut self.eat_space) && ch == ' ' {
                continue;
            }
            if self.at_line_start {
                let p = Self::prefix(st);
                if ch == '\n' {
                    self.out.push_str(p.trim_end());
                } else {
                    self.out.push_str(&p);
                }
                self.at_line_start = false;
            }
            if ch == '\n' {
                self.out.push('\n');
                self.at_line_start = true;
            } else if ch == '\u{a0}' {
                self.out.push(' ');
            } else {
                self.out.push(ch);
            }
        }
    }
}

fn same_target(text: &str, url: &str) -> bool {
    fn norm(s: &str) -> String {
        let s = s.trim().to_lowercase();
        let s = s.strip_prefix("mailto:").or_else(|| s.strip_prefix("tel:")).unwrap_or(&s);
        let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
        s.trim_end_matches('/').to_string()
    }
    norm(text) == norm(url)
}

fn doc_to_plain(doc: &Doc) -> String {
    let mut w = PlainWriter { out: String::new(), at_line_start: true, eat_space: false };
    // The link being written: url, its text, the style of its start.
    let mut group: Option<(String, String, Style)> = None;
    let flush = |w: &mut PlainWriter, g: &mut Option<(String, String, Style)>| {
        if let Some((url, text, st)) = g.take() {
            w.write(&text, Some(&st));
            if !text.trim().is_empty() && !same_target(&text, &url) {
                w.write(&format!(" <{url}>"), Some(&st));
            }
        }
    };
    for item in &doc.items {
        let (piece, style): (Cow<str>, Option<&Style>) = match item {
            Item::Text { text, style } => (Cow::Borrowed(text.as_str()), Some(style)),
            Item::Image { alt, style, .. } => {
                (if alt.is_empty() { Cow::Borrowed("") } else { Cow::Owned(format!("[{alt}]")) }, Some(style))
            }
            Item::Rule => (Cow::Borrowed("----------"), None),
        };
        let link = style.and_then(|s| s.link.as_ref());
        if group.as_ref().map(|g| &g.0) != link {
            flush(&mut w, &mut group);
        }
        match (link, style) {
            (Some(url), Some(st)) => {
                let g = group.get_or_insert_with(|| (url.clone(), String::new(), st.clone()));
                g.1.push_str(&piece);
            }
            _ if piece.is_empty() => w.eat_space = w.at_line_start || w.out.ends_with(' '),
            _ => w.write(&piece, style),
        }
    }
    flush(&mut w, &mut group);
    // Trailing spaces off every line, at most one blank line in a row.
    let mut out = String::with_capacity(w.out.len());
    let mut blank = 0;
    for line in w.out.split('\n') {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_matches('\n').to_string()
}

// ------------------------------------------------------------------------------------------------
// linkify helpers
// ------------------------------------------------------------------------------------------------

fn is_local_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn url_scan_end(text: &str, start: usize) -> usize {
    for (i, ch) in text[start..].char_indices() {
        if ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '\\' | '^' | '“' | '”' | '‘' | '’' | '«' | '»' | '\u{a0}')
        {
            return start + i;
        }
    }
    text.len()
}

fn trim_url_end(text: &str, start: usize, mut end: usize) -> usize {
    let s = &text[start..end];
    let count = |c: char| s.bytes().filter(|&b| b == c as u8).count() as isize;
    // Unmatched closers: (')' - '('), (']' - '[').
    let (mut paren, mut bracket) = (count(')') - count('('), count(']') - count('['));
    while let Some(last) = text[start..end].chars().next_back() {
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' => true,
            ')' if paren > 0 => {
                paren -= 1;
                true
            }
            ']' if bracket > 0 => {
                bracket -= 1;
                true
            }
            _ => false,
        };
        if !trim {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

fn url_valid(raw: &str, http: bool) -> bool {
    let rest = if http {
        match raw.find("://") {
            Some(p) => &raw[p + 3..],
            None => return false,
        }
    } else {
        raw
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    if !http && !host[4.min(host.len())..].contains('.') {
        return false;
    }
    if host.is_empty() || !host.contains('.') || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    host.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '.')
}

fn domain_valid(d: &str) -> bool {
    let labels: Vec<&str> = d.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.as_bytes()[0].is_ascii_alphanumeric() && l.len() <= 63)
        && labels.last().is_some_and(|t| t.len() >= 2 && t.bytes().any(|c| c.is_ascii_alphabetic()))
}

// ------------------------------------------------------------------------------------------------
// Tests (all content made up)
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Text of a doc; pictures as {alt}, rules as "<hr>".
    fn flat(d: &Doc) -> String {
        let mut s = String::new();
        for it in &d.items {
            match it {
                Item::Text { text, .. } => s.push_str(text),
                Item::Image { alt, .. } => s.push_str(&format!("{{{alt}}}")),
                Item::Rule => s.push_str("<hr>"),
            }
        }
        s
    }

    fn plain(html: &str) -> String {
        flat(&convert(html))
    }

    fn style_of<'a>(d: &'a Doc, needle: &str) -> &'a Style {
        d.items
            .iter()
            .find_map(|it| match it {
                Item::Text { text, style } if text.contains(needle) => Some(style),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no text {needle:?} in {d:#?}"))
    }

    fn images(d: &Doc) -> Vec<&Item> {
        d.items.iter().filter(|i| matches!(i, Item::Image { .. })).collect()
    }

    fn check_invariants(d: &Doc) {
        let s = flat(d);
        assert!(!s.contains("\n\n\n"), "3 newlines in {s:?}");
        assert!(!s.starts_with('\n') && !s.ends_with('\n'), "leading/trailing newline: {s:?}");
        for w in d.items.windows(2) {
            if let (Item::Text { style: a, .. }, Item::Text { style: b, .. }) = (&w[0], &w[1]) {
                assert_ne!(a, b, "unmerged items");
            }
        }
        for it in &d.items {
            if let Item::Text { text, .. } = it {
                assert!(!text.is_empty());
            }
        }
    }

    const NEWSLETTER: &str = r##"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office">
<head>
<meta http-equiv="Content-Type" content="text/html; charset=utf-8">
<meta http-equiv="refresh" content="0; url=https://tracker.example.com/r">
<title>Spring Garden News</title>
<!--[if mso]><xml><o:OfficeDocumentSettings><o:PixelsPerInch>96</o:PixelsPerInch></o:OfficeDocumentSettings></xml><![endif]-->
<style type="text/css">
  body { margin:0; } .hide { display:none } a[x-apple-data-detectors] { color: inherit }
  @import url("https://fonts.example.com/css?family=Nice");
</style>
<base href="https://evil.example.com/">
</head>
<body bgcolor="#F4F4F4" style="margin:0;padding:0">
<div style="display:none;font-size:1px;color:#f4f4f4;line-height:1px;max-height:0px;max-width:0px;opacity:0;overflow:hidden;">
  Fresh tulips are here! Don't miss out &zwnj;&nbsp;&zwnj;&nbsp;&zwnj;&nbsp;&#847;&zwnj;&nbsp;
</div>
<span class="preheader" style="color:transparent; display:none !important; height:0; max-height:0; max-width:0; opacity:0; overflow:hidden; mso-hide:all; visibility:hidden; width:0;">Second hidden preview</span>
<table width="100%" cellpadding="0" cellspacing="0" border="0" bgcolor="#F4F4F4">
 <tr>
  <td align="center" valign="top">
   <!--[if (gte mso 9)|(IE)]><table width="600" align="center"><tr><td><![endif]-->
   <table width="600" cellpadding="0" cellspacing="0" border="0" bgcolor="#ffffff" class="container">
    <tr><td align="center" style="padding:20px">
      <a href="https://shop.example.com/?utm_source=nl"><img src="https://cdn.example.com/logo.png" width="180" height="60" alt="Garden Shop" style="display:block;border:0"></a>
    </td></tr>
    <tr><td style="padding:0 30px; font-family:Arial, sans-serif; color:#333333; font-size:16px">
      <h1 style="color:#2a7a2a;font-size:28px;margin:0">Spring is here</h1>
      <p style="margin:0 0 12px 0">Dear gardener,<br>our   new
         tulip bulbs have <b>arrived</b>.</p>
      <ul>
        <li>Red tulips</li>
        <li>Yellow &amp; white tulips</li>
      </ul>
    </td></tr>
    <tr><td align="center">
      <table cellpadding="0" cellspacing="0" border="0"><tr>
        <td bgcolor="#2a7a2a" style="border-radius:4px">
          <a href="https://shop.example.com/tulips" target="_blank" style="color:#ffffff;text-decoration:none;display:inline-block;padding:12px 24px;font-weight:bold">Shop&nbsp;now&nbsp;&rarr;</a>
        </td>
      </tr></table>
    </td></tr>
    <tr><td style="background:url('https://cdn.example.com/bg.jpg') #eeeeee no-repeat; font-size:12px; color:#999999" align="center">
      You receive this because you signed up. <a href="https://shop.example.com/unsubscribe?id=123">Unsubscribe</a> |
      <a href="javascript:alert(1)">Evil</a> | <a href="#top">Top</a>
    </td></tr>
   </table>
   <!--[if (gte mso 9)|(IE)]></td></tr></table><![endif]-->
  </td>
 </tr>
</table>
<img src="https://tracker.example.com/open.gif?u=42" width="1" height="1" alt="" border="0">
<img src="https://tracker.example.com/open2.gif" style="width:1px;height:1px">
<script>document.write("bad")</script>
</body>
</html>"##;

    #[test]
    fn newsletter() {
        let d = convert(NEWSLETTER);
        check_invariants(&d);
        let s = flat(&d);
        assert_eq!(d.background, Some((0xf4, 0xf4, 0xf4)));
        assert!(!s.contains("tulips are here"), "preheader leaked: {s:?}");
        assert!(!s.contains("Second hidden"), "{s:?}");
        assert!(!s.contains("Spring Garden News"), "title leaked");
        assert!(!s.contains("bad") && !s.contains("PixelsPerInch") && !s.contains("margin:0"), "{s:?}");
        assert_eq!(
            s,
            "{Garden Shop}\nSpring is here\nDear gardener,\nour new tulip bulbs have arrived.\n\n• Red tulips\n• Yellow & white tulips\n\nShop\u{a0}now\u{a0}→\nYou receive this because you signed up. Unsubscribe | Evil | Top"
        );
        // Logo: remote, linked, sized, centred, white background.
        let imgs = images(&d);
        assert_eq!(imgs.len(), 1, "tracking pixels must be dropped");
        let Item::Image { src, width, height, style, .. } = imgs[0] else { unreachable!() };
        assert_eq!(src, &ImageSrc::Remote("https://cdn.example.com/logo.png".into()));
        assert_eq!((*width, *height), (Some(180), Some(60)));
        assert_eq!(style.link.as_deref(), Some("https://shop.example.com/?utm_source=nl"));
        assert_eq!(style.align, Align::Center);
        assert_eq!(style.background, Some((255, 255, 255)));
        let h1 = style_of(&d, "Spring is here");
        assert!(h1.bold);
        assert_eq!(h1.size, Size::Huge);
        assert_eq!(h1.color, Some((0x2a, 0x7a, 0x2a)));
        let b = style_of(&d, "arrived");
        assert!(b.bold);
        assert_eq!(b.color, Some((0x33, 0x33, 0x33)));
        let btn = style_of(&d, "Shop");
        assert_eq!(btn.link.as_deref(), Some("https://shop.example.com/tulips"));
        assert_eq!(btn.color, Some((255, 255, 255)));
        assert_eq!(btn.background, Some((0x2a, 0x7a, 0x2a)));
        assert!(btn.bold);
        let li = style_of(&d, "Red tulips");
        assert_eq!(li.indent, 1);
        let foot = style_of(&d, "You receive");
        assert_eq!(foot.size, Size::Small);
        assert_eq!(foot.background, Some((0xee, 0xee, 0xee)));
        assert_eq!(style_of(&d, "Unsubscribe").link.as_deref(), Some("https://shop.example.com/unsubscribe?id=123"));
        assert_eq!(style_of(&d, "Evil").link, None);
        assert_eq!(style_of(&d, "Top").link, None);
        assert!(has_remote(NEWSLETTER));
    }

    #[test]
    fn gmail_reply_chain() {
        let html = r#"<div dir="ltr">Sounds good, see you Friday!<div><br></div><div>Anna</div></div><br><div class="gmail_quote"><div dir="ltr" class="gmail_attr">On Tue, 3 Mar 2026 at 10:12, Bob Example &lt;<a href="mailto:bob@example.org">bob@example.org</a>&gt; wrote:<br></div><blockquote class="gmail_quote" style="margin:0px 0px 0px 0.8ex;border-left:1px solid rgb(204,204,204);padding-left:1ex"><div dir="ltr">Shall we meet at the café?<br><div><br></div><div class="gmail_quote"><div dir="ltr" class="gmail_attr">On Mon, Anna wrote:<br></div><blockquote class="gmail_quote" style="margin:0px 0px 0px 0.8ex"><div dir="ltr">Lunch this week?</div></blockquote></div></div></blockquote></div>"#;
        let d = convert(html);
        check_invariants(&d);
        assert_eq!(
            flat(&d),
            "Sounds good, see you Friday!\n\nAnna\n\nOn Tue, 3 Mar 2026 at 10:12, Bob Example <bob@example.org> wrote:\nShall we meet at the café?\n\nOn Mon, Anna wrote:\nLunch this week?"
        );
        assert_eq!(style_of(&d, "Anna").quote, 0);
        assert_eq!(style_of(&d, "café").quote, 1);
        assert_eq!(style_of(&d, "Lunch").quote, 2);
        assert_eq!(style_of(&d, "bob@example.org").link.as_deref(), Some("mailto:bob@example.org"));
        let p = to_plain_text(html);
        assert_eq!(
            p,
            "Sounds good, see you Friday!\n\nAnna\n\nOn Tue, 3 Mar 2026 at 10:12, Bob Example <bob@example.org> wrote:\n> Shall we meet at the café?\n>\n> On Mon, Anna wrote:\n> > Lunch this week?"
        );
    }

    #[test]
    fn apple_mail_and_outlook() {
        let apple = r#"<html><head><meta http-equiv="content-type" content="text/html; charset=utf-8"></head><body style="word-wrap: break-word; -webkit-nbsp-mode: space;">Thanks!<div><br></div><div>Carl<br><div><br><blockquote type="cite"><div>On 2 Mar 2026, at 09:00, Dana &lt;dana@example.net&gt; wrote:</div><br class="Apple-interchange-newline"><div><div>Draft attached.</div></div></blockquote></div><br></div></body></html>"#;
        let d = convert(apple);
        check_invariants(&d);
        assert_eq!(flat(&d), "Thanks!\n\nCarl\n\nOn 2 Mar 2026, at 09:00, Dana <dana@example.net> wrote:\n\nDraft attached.");
        assert_eq!(style_of(&d, "Draft").quote, 1);

        let outlook = r##"<html xmlns:o="urn:schemas-microsoft-com:office:office"><head><style><!-- p.MsoNormal {margin:0cm;} --></style><!--[if gte mso 9]><xml><o:shapedefaults v:ext="edit" spidmax="1026" /></xml><![endif]--></head><body lang=EN-GB link="#0563C1" vlink="#954F72"><div class=WordSection1><p class=MsoNormal>Hi Eve,<o:p></o:p></p><p class=MsoNormal><o:p>&nbsp;</o:p></p><p class=MsoNormal>The report is ready.<o:p></o:p></p><p class=MsoNormal><o:p>&nbsp;</o:p></p><p class=MsoNormal>Kind regards,<o:p></o:p></p><p class=MsoNormal><b><span style='color:#1F497D'>Frank Sample</span></b><o:p></o:p></p><p class=MsoNormal><span style='font-size:9.0pt'>Sample Ltd.</span></p><div><div style='border:none;border-top:solid #E1E1E1 1.0pt;padding:3.0pt 0cm 0cm 0cm'><p class=MsoNormal><b>From:</b> Eve &lt;eve@example.com&gt; <br><b>Sent:</b> Monday<br><b>Subject:</b> Report<o:p></o:p></p></div></div><p class=MsoNormal><o:p>&nbsp;</o:p></p><p class=MsoNormal>Is it done?<o:p></o:p></p></div></body></html>"##;
        let d = convert(outlook);
        check_invariants(&d);
        assert_eq!(
            flat(&d),
            "Hi Eve,\n\nThe report is ready.\n\nKind regards,\nFrank Sample\nSample Ltd.\nFrom: Eve <eve@example.com>\nSent: Monday\nSubject: Report\n\nIs it done?"
        );
        let f = style_of(&d, "Frank");
        assert!(f.bold);
        assert_eq!(f.color, Some((0x1f, 0x49, 0x7d)));
        assert_eq!(style_of(&d, "Sample Ltd").size, Size::Small);
    }

    #[test]
    fn entities() {
        assert_eq!(plain("a&nbsp;b &amp; c &lt;d&gt; &quot;e&quot; &apos;f&#39;"), "a\u{a0}b & c <d> \"e\" 'f'");
        assert_eq!(plain("&copy; &reg; &trade; &hellip; &mdash; &ndash; &euro; &pound; &yen; &cent; &deg;"), "© ® ™ … — – € £ ¥ ¢ °");
        assert_eq!(plain("&lsquo;x&rsquo; &ldquo;y&rdquo; &sbquo;z&bdquo; &laquo;w&raquo; &bull; &middot;"), "‘x’ “y” ‚z„ «w» • ·");
        assert_eq!(plain("&plusmn;&times;&divide;&frac12;&frac14;&frac34;&sup1;&sup2;&sup3;&para;&sect;"), "±×÷½¼¾¹²³¶§");
        assert_eq!(
            plain("&eacute;&egrave;&ecirc;&euml;&agrave;&ccedil;&ntilde;&ouml;&uuml;&szlig;&oslash;&aring;&aelig;&Eacute;&AElig;"),
            "éèêëàçñöüßøåæÉÆ"
        );
        assert_eq!(plain("co&shy;operate a&zwnj;b&zwj;c x&#8203;y"), "cooperate abc xy");
        assert_eq!(plain("&#65;&#x42;&#X43;&#68 &#x45"), "ABCD E");
        assert_eq!(plain("&#0;&#xD800;&#x110000;&#99999999999;"), "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}");
        assert_eq!(plain("&#150; &#8364; &#128;"), "– € €");
        assert_eq!(plain("&amp &copy 2026 &unknown; & &; &#; &#x;"), "& © 2026 &unknown; & &; &#; &#x;");
        assert_eq!(plain("&notit; &not;"), "¬it; ¬");
        // Attribute values: legacy references followed by '=' or alnum stay as written.
        let d = convert(r#"<a href="https://example.com/?a=1&copy=2&amp;b=3&lang=en">x</a>"#);
        assert_eq!(style_of(&d, "x").link.as_deref(), Some("https://example.com/?a=1&copy=2&b=3&lang=en"));
        // Emoji ZWJ sequences keep their joiner.
        assert_eq!(plain("family 👨&zwj;👩&zwj;👧!"), "family 👨\u{200d}👩\u{200d}👧!");
        assert_eq!(plain("Persian می&zwnj;خواهم"), "Persian می\u{200c}خواهم");
    }

    #[test]
    fn whitespace() {
        assert_eq!(plain("  Hello \n\t  world  "), "Hello world");
        assert_eq!(plain("<p>  one  </p>   <p> two </p>"), "one\n\ntwo");
        assert_eq!(plain("a<br>b<br><br>c<br><br><br><br>d"), "a\nb\n\nc\n\nd");
        assert_eq!(plain("<div>a<br></div><div>b</div>"), "a\nb");
        assert_eq!(plain("<div>a</div><br><div>b</div>"), "a\n\nb");
        assert_eq!(plain("<br><br><p>x</p><br><br>"), "x");
        assert_eq!(plain("<b>bold</b> <i>it</i>"), "bold it");
        assert_eq!(plain("<b>bold </b>plain"), "bold plain");
        assert_eq!(plain("x<span> </span>y"), "x y");
        assert_eq!(plain("line&nbsp;&nbsp;&nbsp;<br>next&nbsp;"), "line\nnext");
        assert_eq!(plain("<p>a</p><p>&nbsp;</p><p>&nbsp;</p><p>&nbsp;</p><p>b</p>"), "a\n\nb");
        assert_eq!(plain("<pre>\n  fn main() {\n      x();   \n  }\n</pre>after"), "  fn main() {\n      x();\n  }\n\nafter");
        assert_eq!(plain("<pre>a\n\n\n\nb</pre>"), "a\n\nb");
        assert_eq!(plain("<div style='white-space:pre-wrap'>a  b\nc</div>"), "a  b\nc");
        assert_eq!(plain("<p>a\u{200b}\u{feff}b\u{034f}</p>"), "ab");
        let d = convert("<pre>code</pre>");
        assert!(style_of(&d, "code").mono && style_of(&d, "code").pre);
    }

    #[test]
    fn blocks_lists_tables() {
        assert_eq!(plain("<h2>Title</h2>Text<h3>Sub</h3><h4>Small head</h4>end"), "Title\n\nText\n\nSub\n\nSmall head\n\nend");
        let d = convert("<h2>A</h2><h3>B</h3><h5>C</h5>");
        assert_eq!(style_of(&d, "A").size, Size::Larger);
        assert_eq!(style_of(&d, "B").size, Size::Large);
        assert!(style_of(&d, "C").bold && style_of(&d, "C").size == Size::Normal);
        assert_eq!(
            plain("<ol><li>one<li>two<ul><li>nested</li></ul></li><li>three</ol>after"),
            "1. one\n2. two\n• nested\n3. three\n\nafter"
        );
        let d = convert("<ol><li>one<ul><li>nested</li></ul></li></ol>");
        assert_eq!(style_of(&d, "nested").indent, 2);
        assert_eq!(style_of(&d, "one").indent, 1);
        assert_eq!(plain("<ol start=4 type=a><li>x<li>y</ol><ol type=I><li>p<li value=9>q</ol>"), "d. x\ne. y\n\nI. p\nIX. q");
        assert_eq!(plain("<ul><li><p>para in item</p></li><li><div>div</div></li></ul>"), "• para in item\n\n• div");
        assert_eq!(plain("<dl><dt>Term<dd>Definition</dl>"), "Term\nDefinition");
        assert_eq!(plain("a<hr>b"), "a\n<hr>\nb");
        assert_eq!(plain("<hr><p>x</p><hr>"), "<hr>\n\nx\n\n<hr>");
        assert_eq!(plain("<hr><div>x</div><hr><hr>"), "<hr>\nx\n<hr>\n<hr>");
        assert_eq!(plain("<center>mid</center>"), "mid");
        assert_eq!(style_of(&convert("<center>mid</center>"), "mid").align, Align::Center);
        assert_eq!(style_of(&convert("<p align=right>r</p>"), "r").align, Align::Right);
        assert_eq!(style_of(&convert("<div style='text-align:center'>c</div>"), "c").align, Align::Center);
        // Inline cells: one line per row, a space between cells.
        assert_eq!(
            plain("<table><caption>Prices</caption><tr><th>Item</th><th>Cost</th></tr><tr><td>Tea</td><td>2.50</td></tr><tr><td>Cake</td><td>3.00</td></tr></table>"),
            "Prices\nItem Cost\nTea 2.50\nCake 3.00"
        );
        assert!(style_of(&convert("<table><tr><th>H</th></tr></table>"), "H").bold);
        // Cells with block content are blocks; nested layout tables read top to bottom.
        assert_eq!(
            plain("<table><tr><td><p>Left para</p></td><td><div>Right div</div></td></tr></table>"),
            "Left para\n\nRight div"
        );
        assert_eq!(
            plain("<table><tr><td><table><tr><td>A</td></tr><tr><td>B</td></tr></table></td></tr><tr><td>C</td></tr></table>"),
            "A\nB\nC"
        );
        // Unclosed cells and rows.
        assert_eq!(plain("<table><tr><td>a<td>b<tr><td>c<td>d</table>e"), "a b\nc d\ne");
        assert_eq!(plain("<p>one<p>two<div>three</div>"), "one\n\ntwo\n\nthree");
    }

    #[test]
    fn inline_styles_and_colours() {
        let d = convert(
            r#"<p><b>b</b><strong>s</strong><i>i</i><em>e</em><u>u</u><s>st</s><del>d</del><code>c</code><tt>tt</tt><sup>up</sup><sub>dn</sub><small>sm</small><big>bg</big><font color="red" size="5">fo</font><font size="1">f1</font><font size=+2>fp</font><span style="font-weight:700;font-style:italic;text-decoration:underline line-through;font-family:'Courier New',monospace">sp</span><span style="font-weight:400">nw</span><mark>mk</mark></p>"#,
        );
        assert!(style_of(&d, "b").bold);
        assert!(style_of(&d, "s").bold);
        assert!(style_of(&d, "i").italic && style_of(&d, "e").italic);
        assert!(style_of(&d, "u").underline);
        assert!(style_of(&d, "st").strike && style_of(&d, "d").strike);
        assert!(style_of(&d, "c").mono && style_of(&d, "tt").mono);
        assert!(style_of(&d, "up").sup && style_of(&d, "dn").sub);
        assert_eq!(style_of(&d, "sm").size, Size::Small);
        assert_eq!(style_of(&d, "bg").size, Size::Large);
        assert_eq!(style_of(&d, "fo").color, Some((255, 0, 0)));
        assert_eq!(style_of(&d, "fo").size, Size::Larger);
        assert_eq!(style_of(&d, "f1").size, Size::Small);
        assert_eq!(style_of(&d, "fp").size, Size::Larger);
        let sp = style_of(&d, "sp");
        assert!(sp.bold && sp.italic && sp.underline && sp.strike && sp.mono);
        assert!(!style_of(&d, "nw").bold);
        assert_eq!(style_of(&d, "mk").background, Some((255, 255, 0)));

        assert_eq!(parse_color("#abc"), Some((0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_color("#A1B2C3"), Some((0xa1, 0xb2, 0xc3)));
        assert_eq!(parse_color("#a1b2c380"), Some((0xa1, 0xb2, 0xc3)));
        assert_eq!(parse_color("#a1b2c310"), None);
        assert_eq!(parse_color("rgb(10, 20, 30)"), Some((10, 20, 30)));
        assert_eq!(parse_color("RGB(100%,0%,50%)"), Some((255, 0, 128)));
        assert_eq!(parse_color("rgba(1,2,3,0.5)"), Some((1, 2, 3)));
        assert_eq!(parse_color("rgba(1,2,3,0.1)"), None);
        assert_eq!(parse_color("rgb(1 2 3 / 20%)"), None);
        assert_eq!(parse_color("rgb(300,-5,3)"), Some((255, 0, 3)));
        assert_eq!(parse_color("transparent"), None);
        assert_eq!(parse_color("Grey"), Some((128, 128, 128)));
        assert_eq!(parse_color("darkgray"), Some((169, 169, 169)));
        assert_eq!(parse_color("orange"), Some((255, 165, 0)));
        assert_eq!(parse_color("navy"), Some((0, 0, 128)));
        assert_eq!(parse_color("inherit"), None);
        assert_eq!(parse_color("#ggg"), None);
        assert_eq!(parse_legacy_color("ffcc00"), Some((255, 204, 0)));
        assert_eq!(color_in_shorthand("url(https://x.example/a.png) no-repeat #123456"), Some((0x12, 0x34, 0x56)));
        assert_eq!(color_in_shorthand("url(\"data:image/png;base64,AAAA\")"), None);
        assert_eq!(color_in_shorthand("rgb(1,2,3) url(x.png)"), Some((1, 2, 3)));
        assert_eq!(color_in_shorthand("none"), None);
        assert!(COLORS.windows(2).all(|w| w[0].0 < w[1].0), "COLORS must stay sorted");

        // White on white is reported as is.
        let d = convert(r#"<body style="background:#fff"><span style="color:white !important">ghost</span></body>"#);
        assert_eq!(d.background, Some((255, 255, 255)));
        assert_eq!(style_of(&d, "ghost").color, Some((255, 255, 255)));
        // Font sizes.
        let d = convert(r#"<span style="font-size:10px">a</span><span style="font-size:14pt">b</span><span style="font-size:2em">c</span><span style="font-size:x-small">d</span><span style="font-size:150%">e</span>"#);
        assert_eq!(style_of(&d, "a").size, Size::Small);
        assert_eq!(style_of(&d, "b").size, Size::Large);
        assert_eq!(style_of(&d, "c").size, Size::Huge);
        assert_eq!(style_of(&d, "d").size, Size::Small);
        assert_eq!(style_of(&d, "e").size, Size::Larger);
    }

    #[test]
    fn hidden_and_dropped() {
        let html = r#"<p>shown</p><div style="display:none">dn</div><div style="DISPLAY: NONE !important">dn2</div><span style="visibility:hidden">vh</span><p hidden>ha</p><div style="max-height:0;overflow:hidden">mh</div><div style="max-height:0">keep-mh</div><span style="font-size:0">fs0</span><span style="font-size:0px;line-height:0">fs0px</span><span style="opacity:0">op</span><span style="opacity:0.5">keep-op</span><span style="mso-hide:all">keep-mso</span>
        <form action="https://example.com/x"><label>Name</label><input type="text" value="secret-input"><select><option>opt</option></select><textarea>ta</textarea><button>Send</button><input type="image" src="https://example.com/b.png"></form>
        <iframe src="https://example.com/f">ifr</iframe><object data="x">obj</object><embed src="x"><svg><text>svgtext</text></svg><math><mi>x</mi></math><template>tpl</template><noscript>nos</noscript><video>vid</video><applet>app</applet>"#;
        let s = plain(html);
        for bad in ["dn", "vh", "ha", "mh\n", "fs0", "op\n", "secret", "opt", "ta", "ifr", "obj", "svgtext", "tpl", "nos", "vid", "app"] {
            assert!(!s.split(|c: char| !c.is_alphanumeric() && c != '-').any(|w| w == bad.trim()), "{bad} leaked: {s:?}");
        }
        for good in ["shown", "keep-mh", "keep-op", "keep-mso", "Name", "Send"] {
            assert!(s.contains(good), "{good} missing: {s:?}");
        }
        assert!(images(&convert(html)).is_empty());
        // An unclosed <head> ends at the first body content.
        assert_eq!(plain("<html><head><title>T</title><style>p{}</style><p>Body text"), "Body text");
        assert_eq!(plain("<head><meta charset=utf-8>Loose text</head>"), "Loose text");
        // Raw-text elements: '<' inside script/style does not open tags.
        assert_eq!(plain("<script>if (a<b) { x = '</div>' }</script>after<style>a<b{}</style>!"), "after!");
        assert_eq!(plain("<SCRIPT type=x>bad</ScRiPt >ok"), "ok");
        assert_eq!(plain("<script>never closed <p>gone"), "");
    }

    #[test]
    fn links() {
        let d = convert(
            r##"<a href="https://a.example/x">A</a> <a href="HTTP://b.example">B</a> <a href="mailto:c@example.org">C</a> <a href="tel:+3212345">D</a> <a href="//cdn.example/p">E</a> <a href=" java&#x09;script:alert(1)">F</a> <a href="data:text/html,x">G</a> <a href="vbscript:x">H</a> <a href="file:///etc/passwd">I</a> <a href="#sec">J</a> <a href="/relative">K</a> <a name="anchor">L</a> <a href="ftp://x.example">M</a>"##,
        );
        let l = |n: &str| style_of(&d, n).link.clone();
        assert_eq!(l("A").as_deref(), Some("https://a.example/x"));
        assert_eq!(l("B").as_deref(), Some("HTTP://b.example"));
        assert_eq!(l("C").as_deref(), Some("mailto:c@example.org"));
        assert_eq!(l("D").as_deref(), Some("tel:+3212345"));
        assert_eq!(l("E").as_deref(), Some("https://cdn.example/p"));
        for n in ["F", "G", "H", "I", "J", "K", "L", "M"] {
            assert_eq!(l(n), None, "{n}");
        }
        // Spaces between links are not part of them.
        assert!(d.items.iter().all(|i| match i {
            Item::Text { text, style } => style.link.is_none() || !text.starts_with(' ') && !text.ends_with(' '),
            _ => true,
        }));
        // Image-only links: the picture carries the link.
        let d = convert(r#"<a href="https://x.example/"><img src="cid:logo@x" alt="Logo"></a>"#);
        let Item::Image { style, src, .. } = &d.items[0] else { panic!() };
        assert_eq!(style.link.as_deref(), Some("https://x.example/"));
        assert_eq!(src, &ImageSrc::Cid("logo@x".into()));
        // A block inside a link.
        let d = convert(r#"<a href="https://x.example/"><div>Line one</div><div>Line two</div></a>"#);
        assert_eq!(flat(&d), "Line one\nLine two");
        assert!(d.items.iter().all(|i| match i {
            Item::Text { text, style } => (style.link.is_some()) == !text.contains('\n'),
            _ => true,
        }));
    }

    #[test]
    fn image_sources() {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let html = format!(
            r#"<img src="cid:%3Cpart1.ABC%40example.com%3E" alt=" A  cid ">
            <img src="CID:img_01" width="300px" height="50%">
            <img src="data:image/png;base64,{png}" alt="dot" style="width: 40px; height:40px">
            <img src="data:image/png;base64,{}" alt="wrapped">
            <img src="data:image/png;base64,!!!notbase64">
            <img src="data:text/html;base64,PHA+">
            <img src="data:image/svg+xml,%3Csvg%3E%3C/svg%3E" alt="svg">
            <img src="https://x.example/a.jpg" width="600" height="300">
            <img src="//x.example/b.jpg" alt="proto-rel">
            <img src="/relative.png"><img src="file:///x.png"><img src="javascript:x"><img alt="nosrc">
            <img src="https://t.example/p.gif" width="2" height="30"><img src="https://t.example/q.gif" style="height:1px">
            <image src="https://x.example/c.jpg" alt="image-tag">"#,
            png.chars().collect::<Vec<_>>().chunks(20).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("\r\n ")
        );
        let d = convert(&html);
        let imgs = images(&d);
        let srcs: Vec<&ImageSrc> = imgs.iter().map(|i| match i {
            Item::Image { src, .. } => src,
            _ => unreachable!(),
        }).collect();
        assert_eq!(srcs.len(), 8, "{srcs:#?}");
        assert_eq!(srcs[0], &ImageSrc::Cid("part1.ABC@example.com".into()));
        assert_eq!(srcs[1], &ImageSrc::Cid("img_01".into()));
        let ImageSrc::Data { mime, bytes } = srcs[2] else { panic!() };
        assert_eq!(mime, "image/png");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(srcs[3], srcs[2], "base64 with line breaks decodes the same");
        assert_eq!(srcs[4], &ImageSrc::Data { mime: "image/svg+xml".into(), bytes: b"<svg></svg>".to_vec() });
        assert_eq!(srcs[5], &ImageSrc::Remote("https://x.example/a.jpg".into()));
        assert_eq!(srcs[6], &ImageSrc::Remote("https://x.example/b.jpg".into()));
        let Item::Image { alt, width, height, .. } = imgs[0] else { panic!() };
        assert_eq!((alt.as_str(), *width, *height), ("A cid", None, None));
        let Item::Image { width, height, .. } = imgs[1] else { panic!() };
        assert_eq!((*width, *height), (Some(300), None));
        let Item::Image { width, height, .. } = imgs[2] else { panic!() };
        assert_eq!((*width, *height), (Some(40), Some(40)));
        assert_eq!(srcs[7], &ImageSrc::Remote("https://x.example/c.jpg".into()));
    }

    #[test]
    fn remote_detection() {
        for yes in [
            r#"<img src="https://x.example/a.png">"#,
            r#"<img SRC = 'http://x.example/a.png'>"#,
            r#"<img src=//x.example/a.png>"#,
            r#"<img srcset="https://x.example/a.png 2x">"#,
            r#"<td background="https://x.example/bg.jpg">"#,
            r#"<video poster="//x.example/p.jpg">"#,
            r#"<div style="background-image: url( 'https://x.example/b.png' )">"#,
            r#"<div style="background:url(//x.example/b.png)">"#,
            r#"<style>@import "https://x.example/s.css";</style>"#,
            r#"<style>@import url(https://x.example/s.css);</style>"#,
            r#"<link rel=stylesheet href="x"><div data-src=x></div><img data-background="https://x.example">"#,
            r#"<img src=" https://x.example/a.png">"#,
        ] {
            assert!(has_remote(yes), "{yes}");
        }
        for no in [
            r#"<img src="cid:abc">"#,
            r#"<img src="data:image/png;base64,AAAA">"#,
            r#"<a href="https://x.example/">link</a>"#,
            r#"<p>Visit https://x.example/ today</p>"#,
            r#"<img datasrc="https://x.example/a.png">"#,
            r#"<div style="background:url(cid:bg)">"#,
            r#"<img src="ftp://x.example/a.png">"#,
            r#"<img src="https:x.example">"#,
            "",
        ] {
            assert!(!has_remote(no), "{no}");
        }
    }

    #[test]
    fn plain_text() {
        let html = r#"<h1>News</h1><p>Hello&nbsp;there, see <a href="https://example.com/offer">our offer</a> or
            <a href="https://example.com/">https://example.com/</a> or <a href="mailto:info@example.com">info@example.com</a>.</p>
            <ul><li>First</li><li>Second<ul><li>Deep</li></ul></li></ul>
            <p><img src="cid:a" alt="Chart"> <img src="cid:b"> <a href="https://example.com/p"><img src="cid:c" alt="Promo"></a></p>
            <hr><blockquote>quoted<br><br>more</blockquote>end"#;
        assert_eq!(
            to_plain_text(html),
            "News\n\nHello there, see our offer <https://example.com/offer> or https://example.com/ or info@example.com.\n\n• First\n• Second\n  • Deep\n\n[Chart] [Promo] <https://example.com/p>\n\n----------\n> quoted\n>\n> more\nend"
        );
        assert_eq!(to_plain_text(""), "");
        assert_eq!(to_plain_text("<p>  </p>"), "");
    }

    #[test]
    fn linkify_cases() {
        let l = |s: &str| linkify(s).into_iter().map(|(a, b, u)| (s[a..b].to_string(), u)).collect::<Vec<_>>();
        assert_eq!(l("see https://example.com/a?b=1."), vec![("https://example.com/a?b=1".into(), "https://example.com/a?b=1".into())]);
        assert_eq!(l("(see http://example.com/wiki/Foo_(bar)), ok"), vec![("http://example.com/wiki/Foo_(bar)".into(), "http://example.com/wiki/Foo_(bar)".into())]);
        assert_eq!(l("(http://example.com/x)"), vec![("http://example.com/x".into(), "http://example.com/x".into())]);
        assert_eq!(l("go to www.example.org!"), vec![("www.example.org".into(), "https://www.example.org".into())]);
        assert_eq!(l("WWW.Example.org/Path;"), vec![("WWW.Example.org/Path".into(), "https://WWW.Example.org/Path".into())]);
        assert_eq!(l("“https://example.com/q”"), vec![("https://example.com/q".into(), "https://example.com/q".into())]);
        assert_eq!(l("\"https://example.com/q\"?"), vec![("https://example.com/q".into(), "https://example.com/q".into())]);
        assert_eq!(l("<https://example.com/a>"), vec![("https://example.com/a".into(), "https://example.com/a".into())]);
        assert_eq!(l("mail me: jane.doe+tag@mail.example.co.uk."), vec![("jane.doe+tag@mail.example.co.uk".into(), "mailto:jane.doe+tag@mail.example.co.uk".into())]);
        assert_eq!(l("a@b, x@localhost, http://nodot, www.x, @example.com"), vec![]);
        assert_eq!(l("user@www.example.com"), vec![("user@www.example.com".into(), "mailto:user@www.example.com".into())]);
        assert_eq!(l("https://user@example.com/x"), vec![("user@example.com".into(), "mailto:user@example.com".into())]);
        assert_eq!(l("xhttps://example.com nothttp://example.com"), vec![]);
        let s = "Café: https://example.com/é?q=ü and bob@example.net";
        let r = linkify(s);
        assert_eq!(r.len(), 2);
        assert_eq!(&s[r[0].0..r[0].1], "https://example.com/é?q=ü");
        assert_eq!(r[1].2, "mailto:bob@example.net");
        assert!(r[0].1 <= r[1].0);
        assert_eq!(l("http://example.com:8080/x, https://[::1]/"), vec![("http://example.com:8080/x".into(), "http://example.com:8080/x".into())]);
    }

    #[test]
    fn malformed_markup() {
        assert_eq!(plain("a < b and c<d e > f"), "a < b and c f");
        assert_eq!(plain("5 <3 and x<-y <> </> <//> < /p>"), "5 <3 and x<-y <> < /p>");
        assert_eq!(plain("text <b"), "text");
        assert_eq!(plain("text <a href=\"x"), "text");
        assert_eq!(plain("x</"), "x</");
        assert_eq!(plain("<!-- c --><!----><!---->a<!-- unclosed"), "a");
        assert_eq!(plain("<![CDATA[ hidden ]]>b<!DOCTYPE html><?xml version='1.0'?>c"), "bc");
        assert_eq!(plain("<!--[if mso]><p>outlook only</p><![endif]--><!--[if !mso]><!--><p>others</p><!--<![endif]-->"), "others");
        assert_eq!(plain("<p class=a id='b' data-x=\"c\" disabled>x</p>"), "x");
        assert_eq!(plain("<P CLASS=X>Up<BR>Case</P>"), "Up\nCase");
        assert_eq!(plain("<b><i>bi</b>after</i>"), "biafter");
        assert_eq!(plain("<div/>self<span/>closing<br/>x"), "selfclosing\nx");
        assert_eq!(plain("a<div/>b"), "a\nb");
        assert_eq!(plain("</p></div></td></table>stray"), "stray");
        assert_eq!(plain("<table><tr><td>cell</div></td></tr></table>"), "cell");
        assert_eq!(plain("<o:p>office</o:p> <v:shape>vml</v:shape>"), "office vml");
        assert_eq!(plain("a</br>b"), "a\nb");
        assert_eq!(plain("<p =x a==b>eq</p>"), "eq");
        assert_eq!(plain("<xmp><b>shown</b></xmp>"), "<b>shown</b>");
        assert_eq!(plain("<body><p>one</p></body></html><p>after body</p><body bgcolor=red>two"), "one\n\nafter body\n\ntwo");
        assert_eq!(convert("<body><body bgcolor=red>x").background, None);
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        for tag in ["div", "b", "blockquote", "table><tr><td", "ul><li", "a href='https://x.example'", "font"] {
            let open = format!("<{tag}>");
            let html = format!("{}deep{}", open.repeat(100_000), "</div></b></td></tr></table>".repeat(10_000));
            let d = convert(&html);
            assert!(flat(&d).contains("deep"), "{tag}");
            check_invariants(&d);
        }
        let quotes = "<blockquote>".repeat(1000) + "q";
        assert_eq!(style_of(&convert(&quotes), "q").quote, 255);
    }

    /// Tiny xorshift PRNG so the "fuzz" test needs no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn exercise(s: &str) {
        let d = convert(s);
        check_invariants(&d);
        let _ = to_plain_text(s);
        let _ = has_remote(s);
        for (a, b, _) in linkify(s) {
            assert!(a < b && s.is_char_boundary(a) && s.is_char_boundary(b));
        }
    }

    #[test]
    fn fuzz_never_panics() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        // Random bytes.
        for _ in 0..3000 {
            let len = rng.below(300);
            let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            exercise(&String::from_utf8_lossy(&bytes));
        }
        // Random markup-ish soup.
        let atoms = [
            "<", ">", "</", "/>", "<!--", "-->", "<![CDATA[", "]]>", "&", "&#", "&#x", ";", "=", "\"", "'", " ", "\n", "p",
            "div", "td", "tr", "table", "li", "ul", "ol", "a", "href", "img", "src", "style", "display:none", "pre",
            "script", "br", "hr", "blockquote", "amp", "nbsp", "cid:", "data:image/png;base64,", "https://", "www.", "@",
            "é", "👨\u{200d}👩", "\u{200b}", "\u{a0}", "font", "color", "#fff", "rgb(", ")", "head", "body", "title", "xmp",
            "white-space:pre", "max-height:0", "overflow:hidden", "123", "x.example", "(", "]", "[", "\r",
        ];
        for _ in 0..4000 {
            let mut s = String::new();
            for _ in 0..rng.below(80) {
                s.push_str(atoms[rng.below(atoms.len())]);
            }
            exercise(&s);
        }
        // Mutations of a real message.
        let seed: Vec<char> = NEWSLETTER.chars().collect();
        for _ in 0..300 {
            let mut v = seed.clone();
            for _ in 0..1 + rng.below(30) {
                let pos = rng.below(v.len().max(1));
                match rng.below(3) {
                    0 if !v.is_empty() => {
                        let n = rng.below(40).min(v.len() - pos);
                        v.drain(pos..pos + n);
                    }
                    1 => {
                        let a = atoms[rng.below(atoms.len())];
                        for (k, c) in a.chars().enumerate() {
                            v.insert((pos + k).min(v.len()), c);
                        }
                    }
                    _ => {
                        if pos < v.len() {
                            v[pos] = ['<', '>', '"', '\'', '&', '/', '='][rng.below(7)];
                        }
                    }
                }
            }
            exercise(&v.into_iter().collect::<String>());
        }
    }

    /// Run with `cargo test --release -- --ignored --nocapture perf` (debug builds are ~10x slower).
    #[test]
    #[ignore]
    fn perf_5mb() {
        let mut html = String::new();
        while html.len() < 5 * 1024 * 1024 {
            html.push_str(NEWSLETTER);
            html.push_str("<p>Lorem &amp; ipsum <b>dolor</b> sit&nbsp;amet, <a href='https://example.com/x'>link</a> <span style='color:#123456;font-size:14px'>styled</span></p><div><br></div>");
        }
        let start = std::time::Instant::now();
        let d = convert(&html);
        let conv = start.elapsed();
        let p = to_plain_text(&html);
        let r = has_remote(&html);
        let l = linkify(&p).len();
        let total = start.elapsed();
        println!("{} bytes: convert {:?}, all {:?}, {} items, {} links, remote {}", html.len(), conv, total, d.items.len(), l, r);
        assert!(conv.as_millis() < 1000);
        // Adversarial inputs of the same size.
        let n = 5 * 1024 * 1024;
        let cases: Vec<(&str, String)> = vec![
            ("open divs", "<div>".repeat(n / 5)),
            ("open p", "<p>x".repeat(n / 4)),
            ("unmatched end tags", "<b></i>".repeat(n / 7)),
            ("ampersands", "&".repeat(n)),
            ("entities", "&nbsp;&amp&#x41".repeat(n / 15)),
            ("lt", "<".repeat(n)),
            ("comment openers", "<!-".repeat(n / 3)),
            ("unclosed comment", format!("<!--{}", "-".repeat(n))),
            ("script", format!("<script>{}", "</scrip".repeat(n / 8))),
            ("attrs", format!("<a {}>", "x=1 ".repeat(n / 4))),
            ("text", "word ".repeat(n / 5)),
            ("nbsp", "\u{a0}".repeat(n / 2)),
            ("zwj", "\u{200d}".repeat(n / 3)),
            ("brs", "<br>".repeat(n / 4)),
            ("cells", "<td>x".repeat(n / 5)),
            ("li", "<ul><li>x".repeat(n / 9)),
            ("quotes", "<blockquote>".repeat(n / 12)),
            ("url parens", format!("http://x.example/{}", ")".repeat(n))),
            ("ats", "a@".repeat(n / 2)),
            ("emails", "a.b@c.example ".repeat(n / 14)),
            ("www", "www.".repeat(n / 4)),
            ("src", "src=".repeat(n / 4)),
        ];
        for (name, input) in &cases {
            let start = std::time::Instant::now();
            let d = convert(input);
            let c = start.elapsed();
            let _ = to_plain_text(input);
            let _ = has_remote(input);
            let _ = linkify(input);
            let all = start.elapsed();
            println!("{name:20} convert {c:?}, all {all:?}, {} items", d.items.len());
            assert!(c.as_millis() < 1000, "{name}");
        }
    }
}
