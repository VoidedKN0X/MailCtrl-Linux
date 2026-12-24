// SPDX-License-Identifier: GPL-3.0-only
//! MIME: taking received messages apart (MailClient.kt collect/bodyFrom, PgpMime.find, SmimeMime.find)
//! and putting outgoing ones together (MailClient.kt build/fillContent, PgpMime, SmimeMime).

use std::collections::HashMap;

use base64::Engine;
use mail_parser::{MessageParser, MessagePart};

use super::imap::Part;
use super::{Address, Attachment, MessageBody, MessageHeader, OutgoingMessage, PgpPayload, unfolded_header};

pub const INLINE_MAX: usize = 3 * 1024 * 1024;
pub const INLINE_TOTAL_MAX: usize = 12 * 1024 * 1024;
pub const TEXT_MAX: usize = 6 * 1024 * 1024;
/// Encrypted or signed parts bigger than this aren't read.
pub const MAX_PART_BYTES: usize = 64 * 1024 * 1024;
/// An Autocrypt header longer than this isn't a key MailCtrl wants (a normal one is a few kilobytes).
pub const AUTOCRYPT_MAX: usize = 64 * 1024;
/// What the outside of a message says in place of an encrypted subject (as Thunderbird and K-9 do).
pub const HIDDEN_SUBJECT: &str = "...";

pub fn parser() -> MessageParser {
    MessageParser::new()
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

// ------------------------------------------------------------------ reading

fn addresses(list: Option<mail_parser::AddressList<'_>>) -> Vec<Address> {
    let Some(l) = list else { return vec![] };
    l.mailboxes()
        .filter_map(|m| {
            let email = m.address().unwrap_or("").trim().to_string();
            if email.is_empty() && m.name().is_none() {
                return None;
            }
            Some(Address::new(m.name().unwrap_or(""), &email))
        })
        .collect()
}

/// The fields a list needs, from a message's header block (or the whole message).
pub struct HeaderFields {
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub subject: String,
    pub date: i64,
    pub message_id: Option<String>,
    pub refs: Vec<String>,
}

pub fn header_fields(raw: &[u8]) -> HeaderFields {
    let p = parser();
    let Some(m) = p.parse_headers(raw) else {
        return HeaderFields { from: None, to: vec![], subject: String::new(), date: 0, message_id: None, refs: vec![] };
    };
    let r = m.root();
    let references: Vec<String> = r.references().map(|l| l.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
    let in_reply_to: Vec<String> = r.in_reply_to().map(|l| l.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
    let mut refs: Vec<String> = references;
    let n = in_reply_to.len();
    refs.extend(in_reply_to.into_iter().skip(n.saturating_sub(3)));
    let mut seen = std::collections::HashSet::new();
    refs.retain(|x| seen.insert(x.clone()));
    let n = refs.len();
    let refs: Vec<String> = refs.into_iter().skip(n.saturating_sub(20)).collect();
    HeaderFields {
        from: addresses(r.from()).into_iter().next(),
        to: addresses(r.to()),
        subject: r.subject().unwrap_or("").trim().to_string(),
        date: r.date().filter(|d| d.is_valid()).map(|d| d.to_timestamp() * 1000).unwrap_or(0),
        message_id: r.message_id().map(|s| s.trim().trim_start_matches('<').trim_end_matches('>').to_string()).filter(|s| !s.is_empty()),
        refs,
    }
}

/// Message-IDs as they stand in a header: each between < and > (also from drafts of versions that left those out,
/// after which other programs couldn't put the answer in its conversation).
fn message_ids(s: &str) -> String {
    unfolded_header(s)
        .replace('<', " <")
        .split_whitespace()
        .map(|w| if w.contains('@') && !w.contains(['<', '>']) { format!("<{w}>") } else { w.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a file without a name is called.
pub fn unnamed(mime_type: &str) -> &'static str {
    match mime_type {
        "message/rfc822" => "message.eml",
        "text/calendar" => "invite.ics",
        _ => "attachment",
    }
}

/// A name with encoded words in it ("=?utf-8?B?...?="), as many programs write them.
pub fn decode_words(s: &str) -> String {
    if !s.contains("=?") {
        return s.to_string();
    }
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    let out = header_fields(format!("Subject: {clean}\r\n\r\n").as_bytes()).subject;
    if out.is_empty() { s.to_string() } else { out }
}

/// An IMAP INTERNALDATE ("17-Jul-1996 02:44:25 -0700") in epoch millis, or 0.
pub fn internal_date(s: &str) -> i64 {
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let s = s.trim();
    let mut words = s.split_whitespace();
    let (Some(date), Some(time), zone) = (words.next(), words.next(), words.next()) else { return 0 };
    let mut it = date.split('-');
    let (Some(d), Some(mo), Some(y)) = (it.next(), it.next(), it.next()) else { return 0 };
    let Some(m) = months.iter().position(|x| x.eq_ignore_ascii_case(mo)) else { return 0 };
    let rfc = format!("Date: {} {} {} {} {}\r\n\r\n", d.trim(), &mo[..1].to_uppercase().chars().chain(mo[1..].to_lowercase().chars()).collect::<String>(), y, time, zone.unwrap_or("+0000"));
    let _ = m;
    header_fields(rfc.as_bytes()).date
}

/// Whether a part of a BODYSTRUCTURE is something you open (MailClient.isAttachment).
fn structure_is_attachment(p: &Part) -> bool {
    let t = p.ctype.as_str();
    if t == "application/pgp-signature" || t == "application/pgp-encrypted" {
        return false;
    }
    if is_signature_type(t) {
        return false;
    }
    if p.disposition.as_deref() == Some("attachment") {
        return true;
    }
    if t == "message/rfc822" {
        return true;
    }
    let name = p.disp_param("filename").or(p.param("name")).unwrap_or("");
    if name.trim().is_empty() {
        return false;
    }
    let cid = p.id.as_deref().map(|s| s.trim().trim_matches(|c| c == '<' || c == '>')).filter(|s| !s.is_empty());
    if p.disposition.as_deref() == Some("inline") && cid.is_some() {
        return false;
    }
    if cid.is_some() && t.starts_with("image/") && p.disposition.is_none() {
        return false;
    }
    true
}

pub fn structure_has_attachments(p: &Part) -> bool {
    if p.is_multipart() {
        return p.children.iter().any(structure_has_attachments);
    }
    structure_is_attachment(p)
}

/// S/MIME signature parts (smime.p7s) aren't files for you to open.
pub fn is_signature_type(t: &str) -> bool {
    let base = t.split(';').next().unwrap_or("").trim().to_lowercase();
    base == "application/pkcs7-signature" || base == "application/x-pkcs7-signature"
}

/// Whether a message's top-level Content-Type means it's needed whole (encrypted or opaque signed).
pub fn is_whole_message_type(t: &str) -> bool {
    let base = t.split(';').next().unwrap_or("").trim().to_lowercase();
    base == "multipart/signed" || base == "multipart/encrypted" || base == "application/pkcs7-mime" || base == "application/x-pkcs7-mime"
}

fn ctype_of(p: &MessagePart<'_>) -> String {
    match p.content_type() {
        Some(ct) => match ct.subtype() {
            Some(s) => format!("{}/{}", ct.ctype(), s).to_lowercase(),
            None => ct.ctype().to_lowercase(),
        },
        None => {
            if p.is_multipart() {
                "multipart/mixed".into()
            } else if p.is_message() {
                "message/rfc822".into()
            } else {
                "text/plain".into()
            }
        }
    }
}

fn disposition_of(p: &MessagePart<'_>) -> Option<String> {
    p.content_disposition().map(|d| d.ctype().to_lowercase())
}

fn cid_of(p: &MessagePart<'_>) -> Option<String> {
    p.content_id().map(|s| s.trim().trim_start_matches('<').trim_end_matches('>').to_string()).filter(|s| !s.is_empty())
}

fn name_of(p: &MessagePart<'_>) -> Option<String> {
    p.attachment_name().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn is_attachment(p: &MessagePart<'_>) -> bool {
    let t = ctype_of(p);
    if t == "application/pgp-signature" || t == "application/pgp-encrypted" || is_signature_type(&t) {
        return false;
    }
    let disp = disposition_of(p);
    if disp.as_deref() == Some("attachment") {
        return true;
    }
    if t == "message/rfc822" || p.is_message() {
        return true;
    }
    if name_of(p).is_none() {
        return false;
    }
    let cid = cid_of(p);
    if disp.as_deref() == Some("inline") && cid.is_some() {
        return false;
    }
    if cid.is_some() && t.starts_with("image/") && disp.is_none() {
        return false;
    }
    true
}

/// A message's parts as far as choosing what to show goes: the same from a message in hand and from a
/// server's BODYSTRUCTURE.
struct Node {
    path: String,
    ctype: String,
    attachment: bool,
    children: Vec<Node>,
}

/// One piece of a message's text: the paths of its plain and its HTML version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Piece {
    pub text: Option<String>,
    pub html: Option<String>,
    /// Plain text that is in the HTML too, in another piece.
    pub version: bool,
}

/// How many pieces of text are read; what is left out is marked with [`MORE`].
const MAX_PIECES: usize = 1000;
/// Stands where the rest of a message isn't shown.
const MORE: &str = "[…]";

fn child_path(path: &str, i: usize) -> String {
    if path.is_empty() { format!("{}", i + 1) } else { format!("{path}.{}", i + 1) }
}

/// The text of a message, in order. Versions of the same text (multipart/alternative) are one piece; the texts
/// before and after a picture or a file, and a mailing list's footer, are pieces of their own.
fn pieces(n: &Node, one: bool, out: &mut Vec<Piece>) {
    if n.ctype.starts_with("multipart/") {
        // The parts of a multipart/related after the first belong to it (its pictures).
        let one = one || n.ctype == "multipart/alternative" || n.ctype == "multipart/related";
        if one {
            // Everything in here is one piece; where a version is itself in pieces, they stay together.
            let mut inner: Vec<Piece> = vec![];
            for c in &n.children {
                let mut p = vec![];
                pieces(c, false, &mut p);
                for (i, x) in p.into_iter().enumerate() {
                    if i >= inner.len() {
                        inner.push(x);
                        continue;
                    }
                    let have = &mut inner[i];
                    have.text = have.text.take().or(x.text);
                    have.html = have.html.take().or(x.html);
                }
            }
            // The HTML version is complete: plain text that has no counterpart in it isn't something more.
            if inner.iter().any(|x| x.html.is_some()) {
                inner.iter_mut().filter(|x| x.html.is_none()).for_each(|x| x.version = true);
            }
            out.extend(inner);
            return;
        }
        for c in &n.children {
            pieces(c, false, out);
        }
        return;
    }
    if n.attachment || out.len() >= MAX_PIECES {
        return;
    }
    match n.ctype.as_str() {
        "text/html" => out.push(Piece { html: Some(n.path.clone()), ..Default::default() }),
        "text/plain" => out.push(Piece { text: Some(n.path.clone()), ..Default::default() }),
        _ => {}
    }
}

fn node_of(p: &MessagePart<'_>, path: &str, depth: usize) -> Node {
    let children = if p.is_multipart() && depth < 30 { p.children().enumerate().map(|(i, c)| node_of(&c, &child_path(path, i), depth + 1)).collect() } else { vec![] };
    let ctype = ctype_of(p);
    // A multipart by its name only (a message/rfc822 inside is never looked into).
    let ctype = if p.is_multipart() && !ctype.starts_with("multipart/") { "multipart/mixed".into() } else { ctype };
    Node { path: path.to_string(), attachment: !p.is_multipart() && is_attachment(p), ctype, children }
}

fn node_of_structure(p: &Part, path: &str) -> Node {
    let children = p.children.iter().enumerate().map(|(i, c)| node_of_structure(c, &child_path(path, i))).collect();
    Node { path: path.to_string(), attachment: !p.is_multipart() && structure_is_attachment(p), ctype: p.ctype.clone(), children }
}

/// Which parts of a big message to download for its text.
pub fn structure_pieces(p: &Part) -> Vec<Piece> {
    let mut out = vec![];
    pieces(&node_of_structure(p, ""), false, &mut out);
    out
}

/// Plain text as an HTML page of its own.
pub fn text_page(t: &str) -> String {
    format!("<pre>{}</pre>", t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"))
}

/// More pages than this in one message: the rest comes as text on one last page (each page costs memory).
const PAGES_MAX: usize = 20;

/// The pieces of a message: (plain text, HTML pages). With HTML in one of them, the ones that only have plain
/// text become pages too.
pub fn join_pieces(plan: &[Piece], mut texts: HashMap<String, String>) -> (Option<String>, Vec<String>) {
    let mut list: Vec<(Option<String>, Option<String>, bool)> = plan
        .iter()
        .map(|x| (x.text.as_ref().and_then(|t| texts.remove(t)), x.html.as_ref().and_then(|t| texts.remove(t)), x.version))
        .filter(|x| x.0.is_some() || x.1.is_some())
        .collect();
    if list.len() == 1 {
        let (t, h, _) = list.remove(0);
        return (t, h.into_iter().collect());
    }
    let mut left = TEXT_MAX;
    let mut cut = plan.len() >= MAX_PIECES;
    let any_html = list.iter().any(|x| x.1.is_some());
    let any_text = list.iter().any(|x| x.0.is_some());
    let (mut text, mut html) = (String::new(), vec![]);
    for (t, h, version) in list {
        let n = t.as_ref().map_or(0, |x| x.len()) + h.as_ref().map_or(0, |x| x.len());
        if n > left {
            cut = true;
            break;
        }
        left -= n;
        if any_html {
            match (&h, &t) {
                (Some(h), _) => html.push(h.clone()),
                (None, Some(t)) if !version => html.push(text_page(t)),
                _ => {}
            }
        }
        if let Some(t) = t {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&t);
        }
    }
    if html.len() > PAGES_MAX {
        let rest: Vec<String> = html.drain(PAGES_MAX - 1..).map(|h| super::html_doc::to_plain_text(&h)).collect();
        html.push(text_page(&rest.join("\n")));
    }
    if cut {
        if any_html {
            html.push(text_page(MORE));
        }
        if any_text {
            text.push_str(&format!("\n{MORE}\n"));
        }
    }
    (any_text.then_some(text), html)
}

#[derive(Default)]
struct Collected {
    html: Vec<String>,
    text: Option<String>,
    /// The first plain text on its own, as it was sent: where an inline signature or encryption is looked for.
    first_text: Option<String>,
    text_raw: Vec<u8>,
    text_charset: String,
    attachments: Vec<Attachment>,
    inline_images: HashMap<String, (String, Vec<u8>)>,
    inline_bytes: usize,
}

impl Collected {
    /// What stands around an encrypted message: everything that isn't one of its [own] parts. It is taken out.
    fn take_around(&mut self, own: &[String]) -> Option<Box<Shown>> {
        let files: Vec<Attachment> = std::mem::take(&mut self.attachments).into_iter().filter(|a| !own.contains(&a.path)).collect();
        let mut images = std::mem::take(&mut self.inline_images);
        images.retain(|cid, _| files.iter().any(|a| a.content_id.as_ref() == Some(cid)));
        let o = Shown { text: self.text.take().filter(|t| !t.trim().is_empty()), html: std::mem::take(&mut self.html), attachments: files, inline_images: images };
        (!o.is_empty()).then(|| Box::new(o))
    }
}

/// The character set an HTML page names itself, where the mail around it names none.
fn meta_charset(html: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&html[..html.len().min(2048)]).to_ascii_lowercase();
    let i = head.find("charset=")? + 8;
    let name: String = head[i..].trim_start_matches(['"', '\'', ' ']).chars().take_while(|c| c.is_ascii_alphanumeric() || "-_:.".contains(*c)).collect();
    (!name.is_empty()).then_some(name)
}

/// [text] of [bytes] when the character set [said] can't be right: 8-bit letters that are said to be ASCII, or a
/// set named only inside the HTML. None: nothing to correct.
fn better_text(bytes: &[u8], said: Option<&str>, html: bool) -> Option<String> {
    if bytes.is_ascii() {
        return None;
    }
    let ascii = said.is_some_and(|c| ["us-ascii", "ascii", "ansi_x3.4-1968"].contains(&c.trim().to_lowercase().as_str()));
    if said.is_some() && !ascii {
        return None;
    }
    if let Ok(t) = std::str::from_utf8(bytes) {
        return Some(t.to_string());
    }
    let cs = html.then(|| meta_charset(bytes)).flatten().filter(|c| c != "utf-8" && c != "utf8").unwrap_or_else(|| "windows-1252".into());
    mail_parser::decoders::charsets::Charset::from_label(cs.as_bytes()).map(|c| c.decode(bytes).to_string())
}

fn text_of(p: &MessagePart<'_>) -> String {
    if p.decoded_len() > TEXT_MAX {
        return crate::i18n::t("(This text is too long to show here.)").to_string();
    }
    if let Some(t) = better_text(&p.decoded(), p.content_type().and_then(|c| c.attribute("charset")), ctype_of(p) == "text/html") {
        return t;
    }
    match p.text() {
        Some(t) => t.to_string(),
        None => String::from_utf8_lossy(&p.decoded()).to_string(),
    }
}

/// Everything to show of [p], a message's root or (at [path]) one part of it.
fn collect_all(p: MessagePart<'_>, path: &str) -> Collected {
    let mut out = Collected::default();
    let mut plan = vec![];
    pieces(&node_of(&p, path, 0), false, &mut plan);
    let mut texts = HashMap::new();
    collect(p, path, &plan, &mut texts, &mut out, 0);
    if !texts.is_empty() {
        (out.text, out.html) = join_pieces(&plan, texts);
    }
    out
}

fn collect(p: MessagePart<'_>, path: &str, plan: &[Piece], texts: &mut HashMap<String, String>, out: &mut Collected, depth: usize) {
    if depth > 30 {
        return;
    }
    if p.is_multipart() {
        for (i, child) in p.children().enumerate() {
            collect(child, &child_path(path, i), plan, texts, out, depth + 1);
        }
        return;
    }
    let t = ctype_of(&p);
    if t.starts_with("multipart/") {
        // A multipart in name only (no boundary, or one that never comes): what it holds is still text.
        if !texts.contains_key(path) && out.text.is_none() {
            out.text = Some(String::from_utf8_lossy(p.raw_body()).to_string());
            out.text_charset = "utf-8".into();
        }
        return;
    }
    let att = is_attachment(&p);
    if t == "application/pgp-signature" || t == "application/pgp-encrypted" || is_signature_type(&t) {
        return;
    }
    if !att && (t == "text/html" || t == "text/plain") {
        if !plan.iter().any(|x| x.text.as_deref() == Some(path) || x.html.as_deref() == Some(path)) {
            return;
        }
        let text = text_of(&p);
        if t == "text/plain" && out.first_text.is_none() {
            out.first_text = Some(text.clone());
            out.text_raw = p.decoded().to_vec();
            out.text_charset = p.content_type().and_then(|c| c.attribute("charset").map(|s| s.to_lowercase())).unwrap_or_else(|| "utf-8".into());
        }
        texts.insert(path.to_string(), text);
    } else if !att && t.starts_with("text/") {
        // Other text versions (calendar, enriched): ignored.
    } else {
        let name = name_of(&p).unwrap_or_else(|| unnamed(&t).into());
        let cid = cid_of(&p);
        let disp = disposition_of(&p);
        let is_inline = cid.is_some() && t.starts_with("image/") && disp.as_deref() != Some("attachment");
        let size = p.raw_body().len() as i64;
        out.attachments.push(Attachment { path: path.to_string(), name, mime_type: t.clone(), size, content_id: cid.clone(), is_inline });
        // Pictures inside the message come with it (small ones), so the message shows complete.
        if is_inline {
            if let Some(cid) = cid {
                let dl = p.decoded_len();
                if dl <= INLINE_MAX && out.inline_bytes + dl <= INLINE_TOTAL_MAX {
                    let bytes = p.decoded().to_vec();
                    out.inline_bytes += bytes.len();
                    out.inline_images.insert(cid, (t, bytes));
                }
            }
        }
    }
}

/// A multipart/signed as found: its signed content and the signature. [inside]: when it isn't the whole message,
/// what the signed part itself shows; everything around it isn't covered by the signature.
struct SignedPart {
    content: Vec<u8>,
    signature: Vec<u8>,
    inside: Option<Box<Shown>>,
}

/// What to show of one part of a message.
#[derive(Clone, Debug, Default)]
pub struct Shown {
    pub text: Option<String>,
    /// Each a document of its own (see [`super::MessageBody::html`]).
    pub html: Vec<String>,
    pub attachments: Vec<Attachment>,
    pub inline_images: HashMap<String, (String, Vec<u8>)>,
}

impl Shown {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.html.is_empty() && self.attachments.is_empty()
    }

    /// Its HTML pages, or its text as one.
    fn pages(&self) -> Vec<String> {
        if self.html.is_empty() { self.text.as_deref().map(text_page).into_iter().collect() } else { self.html.clone() }
    }

    /// [self] with [o] below it.
    pub fn and(mut self, o: Shown) -> Shown {
        if !self.html.is_empty() || !o.html.is_empty() {
            self.html = self.pages();
            self.html.extend(o.pages());
        }
        self.text = match (self.text, o.text) {
            (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
            (a, b) => a.or(b),
        };
        self.attachments.extend(o.attachments);
        self.inline_images.extend(o.inline_images);
        self
    }
}

/// The content and signature of [p], a multipart/signed at [path]. Its content is looked for inside this very part:
/// the same boundary line may be somewhere else in the message, put there to pass off other text as signed.
fn signed_part(p: &MessagePart<'_>, path: &str, boundary: &str) -> Option<SignedPart> {
    let content = signed_content(p.raw_body(), boundary)?;
    let mut kids = p.children();
    let first = kids.next()?;
    // What is shown must be exactly what was signed. Where the two ways of reading the parts don't agree (someone
    // made it so), the message counts as not signed.
    let same = |b: &[u8]| canonical(b).trim_ascii_end().to_vec();
    if same(first.raw()) != same(&content) {
        return None;
    }
    let sig = kids.next()?;
    let sig_type = ctype_of(&sig);
    let signature = sig.decoded().to_vec();
    // The whole message is signed only when it is nothing but the signed content and its signature.
    let more = kids.next().is_some() || (sig_type != "application/pgp-signature" && !is_signature_type(&sig_type));
    let inside = (!path.is_empty() || more).then(|| {
        let c = collect_all(first, &child_path(path, 0));
        Box::new(Shown { text: c.text, html: c.html, attachments: c.attachments, inline_images: c.inline_images })
    });
    Some(SignedPart { content, signature, inside })
}

/// PGP/MIME in a part: at the top, or inside a multipart (a mailing list may wrap it with a footer).
enum PgpFound {
    /// The encrypted message, and the parts of the message that it is made of.
    Encrypted(Vec<u8>, Vec<String>),
    Signed(SignedPart),
}

fn find_pgp(p: &MessagePart<'_>, path: &str, depth: usize) -> Option<PgpFound> {
    if depth > 8 || !p.is_multipart() {
        return None;
    }
    let ct = p.content_type()?;
    let sub = ct.subtype().unwrap_or("").to_lowercase();
    let protocol = ct.attribute("protocol").map(|s| s.trim().to_lowercase());
    let kids: Vec<MessagePart<'_>> = p.children().collect();
    if sub == "encrypted" && protocol.as_deref() == Some("application/pgp-encrypted") && kids.len() >= 2 {
        let d = kids[1].decoded();
        if d.len() > MAX_PART_BYTES {
            return None;
        }
        return Some(PgpFound::Encrypted(d.to_vec(), vec![child_path(path, 0), child_path(path, 1)]));
    }
    if sub == "signed" && protocol.as_deref() == Some("application/pgp-signature") && kids.len() >= 2 {
        return signed_part(p, path, ct.attribute("boundary")?).map(PgpFound::Signed);
    }
    for (i, k) in kids.iter().enumerate() {
        if let Some(f) = find_pgp(k, &child_path(path, i), depth + 1) {
            return Some(f);
        }
    }
    None
}

/// With which part of the message it is.
enum SmimeFound {
    Encrypted(Vec<u8>, String),
    Signed(SignedPart),
    Opaque(Vec<u8>, String),
}

fn find_smime(p: &MessagePart<'_>, path: &str, depth: usize) -> Option<SmimeFound> {
    if depth > 8 {
        return None;
    }
    let t = ctype_of(p);
    let name = p
        .content_type()
        .and_then(|c| c.attribute("name").map(|s| s.to_string()))
        .or_else(|| name_of(p))
        .unwrap_or_default()
        .to_lowercase();
    if t == "application/pkcs7-mime" || t == "application/x-pkcs7-mime" || (t == "application/octet-stream" && name.ends_with(".p7m")) {
        let data = p.decoded().to_vec();
        if data.len() > MAX_PART_BYTES {
            return None;
        }
        let kind = p.content_type().and_then(|c| c.attribute("smime-type").map(|s| s.to_lowercase()));
        return match crate::crypto::smime_engine::kind_of(&data) {
            crate::crypto::smime_engine::CmsKind::SignedData => Some(SmimeFound::Opaque(data, path.to_string())),
            crate::crypto::smime_engine::CmsKind::EnvelopedData | crate::crypto::smime_engine::CmsKind::AuthEnvelopedData => Some(SmimeFound::Encrypted(data, path.to_string())),
            _ if kind.as_deref() == Some("enveloped-data") || kind.as_deref() == Some("authenveloped-data") => Some(SmimeFound::Encrypted(data, path.to_string())),
            _ => None,
        };
    }
    if !p.is_multipart() {
        return None;
    }
    let ct = p.content_type()?;
    let kids: Vec<MessagePart<'_>> = p.children().collect();
    let protocol = ct.attribute("protocol").map(|s| s.trim().to_lowercase());
    if ct.subtype().is_some_and(|s| s.eq_ignore_ascii_case("signed")) && protocol.as_deref().is_some_and(is_signature_type) && kids.len() >= 2 {
        return signed_part(p, path, ct.attribute("boundary")?).map(SmimeFound::Signed);
    }
    // Only the first part of a mixed multipart can be this message: a .p7m further down is an attachment.
    for (i, k) in kids.iter().enumerate() {
        if i > 0 && !k.is_multipart() {
            continue;
        }
        if let Some(f) = find_smime(k, &child_path(path, i), depth + 1) {
            return Some(f);
        }
    }
    None
}

/// Every line ending as CRLF, as signatures over MIME parts expect.
pub fn canonical(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 32);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.extend_from_slice(b"\r\n");
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
            }
            b'\n' => out.extend_from_slice(b"\r\n"),
            b => out.push(b),
        }
        i += 1;
    }
    out
}

/// The first part of a `multipart/signed` with [boundary], exactly as it is in [raw]: from after the first
/// boundary line to just before the line break that comes before the next one (RFC 3156, section 5).
pub fn signed_content(raw: &[u8], boundary: &str) -> Option<Vec<u8>> {
    let delimiter = format!("--{boundary}");
    let mut starts = vec![0usize];
    for (i, b) in raw.iter().enumerate() {
        if *b == b'\n' {
            starts.push(i + 1);
        }
    }
    let line_at = |s: usize| -> &[u8] {
        let end = raw[s..].iter().position(|b| *b == b'\n').map(|e| s + e).unwrap_or(raw.len());
        let mut l = &raw[s..end];
        while let Some((last, rest)) = l.split_last() {
            if *last == b'\r' || *last == b' ' || *last == b'\t' {
                l = rest;
            } else {
                break;
            }
        }
        l
    };
    let first = starts.iter().position(|&s| s < raw.len() && line_at(s) == delimiter.as_bytes())?;
    let content_start = *starts.get(first + 1)?;
    let closing = format!("{delimiter}--");
    let next = starts[first + 1..].iter().copied().find(|&s| s < raw.len() && (line_at(s) == delimiter.as_bytes() || line_at(s) == closing.as_bytes()))?;
    let mut end = next.checked_sub(1)?;
    if end > content_start && raw[end - 1] == b'\r' {
        end -= 1;
    }
    if end < content_start {
        return Some(vec![]);
    }
    Some(canonical(&raw[content_start..end]))
}

fn inline_encrypted(text: &str) -> bool {
    text.lines().any(|l| l.trim_start_matches([' ', '\t']).starts_with("-----BEGIN PGP MESSAGE-----"))
}

fn inline_signed(text: &str) -> bool {
    text.lines().any(|l| l.trim_start_matches([' ', '\t']).starts_with("-----BEGIN PGP SIGNED MESSAGE-----"))
}

/// "List-Unsubscribe" link: the https one, else the mailto one.
pub fn unsubscribe_link(header: &str) -> Option<String> {
    let links = ids_any(header);
    links.iter().find(|l| l.to_lowercase().starts_with("https://")).or_else(|| links.iter().find(|l| l.to_lowercase().starts_with("mailto:"))).cloned()
}

fn ids_any(h: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = h;
    while let Some(i) = rest.find('<') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('>') else { break };
        out.push(after[..j].trim().to_string());
        rest = &after[j + 1..];
    }
    out
}

fn raw_header(m: &mail_parser::MessageRef<'_>, name: &str) -> Option<String> {
    m.headers().get(name).map(|h| String::from_utf8_lossy(h.raw_value()).trim().to_string())
}

/// A message's text, attachments and pictures, read from its copy as received. [h] is the list's header,
/// completed from the message itself.
pub fn body_from_raw(mut h: MessageHeader, raw: &[u8]) -> MessageBody {
    let p = parser();
    let Some(m) = p.parse(raw) else {
        return MessageBody { header: Some(h), text: Some(String::from_utf8_lossy(raw).to_string()), ..Default::default() };
    };
    let r = m.root();
    if let Some(f) = addresses(r.from()).into_iter().next() {
        h.from = Some(f);
    }
    let to = addresses(r.to());
    if !to.is_empty() {
        h.to = to;
    }
    if let Some(s) = r.subject() {
        h.subject = s.trim().to_string();
    }
    if h.date <= 0 {
        h.date = r.date().filter(|d| d.is_valid()).map(|d| d.to_timestamp() * 1000).unwrap_or(0);
    }
    if h.size < 0 {
        h.size = raw.len() as i64;
    }
    let root = r.root_part();
    let mut parts = collect_all(root, "");
    if !h.has_attachments {
        h.has_attachments = parts.attachments.iter().any(|a| !a.is_inline);
    }
    let (pgp, own) = payload(&root, &parts);
    let mut outside = None;
    if matches!(pgp, Some(PgpPayload::Encrypted(_)) | Some(PgpPayload::SmimeEncrypted(_)) | Some(PgpPayload::SmimeOpaque(_))) {
        // Encrypted: the parts are just the version line and the encrypted blob, nothing to show yet. What stands
        // around it is kept apart: it wasn't encrypted, and has to be said.
        outside = parts.take_around(&own);
    }
    let from = h.from.as_ref().map(|a| a.email.to_lowercase());
    let html = std::mem::take(&mut parts.html);
    MessageBody {
        cc: addresses(r.cc()),
        bcc: addresses(r.bcc()),
        reply_to: addresses(r.reply_to()).into_iter().filter(|a| Some(a.email.to_lowercase()) != from).collect(),
        message_id: r.message_id().map(message_ids).filter(|s| !s.is_empty()),
        references: raw_header(&r, "References").map(|s| unfolded_header(&s)),
        has_remote_content: super::html_doc::any_remote(&html),
        html,
        text: parts.text,
        text_charset: parts.text_charset,
        attachments: parts.attachments,
        inline_images: parts.inline_images,
        unsubscribe: raw_header(&r, "List-Unsubscribe").and_then(|s| unsubscribe_link(&s)),
        pgp,
        autocrypt: raw_header(&r, "Autocrypt").filter(|s| s.len() <= AUTOCRYPT_MAX),
        header: Some(h),
        decrypted: false,
        smime_encrypted: false,
        outside,
        apart: None,
        no_remote: false,
    }
}

/// What the message is, and which parts it is made of when it is encrypted (or inside a signature).
fn payload(root: &MessagePart<'_>, parts: &Collected) -> (Option<PgpPayload>, Vec<String>) {
    let not_own = |p| (Some(p), vec![]);
    match find_pgp(root, "", 0) {
        Some(PgpFound::Encrypted(d, own)) => return (Some(PgpPayload::Encrypted(d)), own),
        Some(PgpFound::Signed(p)) => return not_own(PgpPayload::Signed { content: p.content, signature: p.signature, inside: p.inside }),
        None => {}
    }
    match find_smime(root, "", 0) {
        Some(SmimeFound::Encrypted(d, path)) => return (Some(PgpPayload::SmimeEncrypted(d)), vec![path]),
        Some(SmimeFound::Opaque(d, path)) => return (Some(PgpPayload::SmimeOpaque(d)), vec![path]),
        Some(SmimeFound::Signed(p)) => return not_own(PgpPayload::SmimeSigned { content: p.content, signature: p.signature, inside: p.inside }),
        None => {}
    }
    // Only at the start of a line: a block quoted in a reply ("> -----BEGIN …") isn't this message's own.
    match parts.first_text.as_ref() {
        Some(text) if inline_encrypted(text) => not_own(PgpPayload::InlineEncrypted(text.clone())),
        Some(text) if inline_signed(text) => not_own(PgpPayload::InlineSigned { text: text.clone(), raw: parts.text_raw.clone(), charset: parts.text_charset.clone() }),
        _ => (None, vec![]),
    }
}

/// Attachments inside a decrypted message: their part path, marked so they're read from the decrypted copy.
pub const PGP_PATH: &str = "pgp:";

/// A decrypted (or unwrapped) inner MIME part, read like any message. Returns the inner signature to check
/// too (signed, then encrypted as a separate step).
pub fn decrypted_body(original: &MessageBody, inner: &[u8]) -> (MessageBody, Option<PgpPayload>) {
    let first_line: String = String::from_utf8_lossy(&inner[..inner.len().min(200)]).lines().next().unwrap_or("").to_string();
    let looks_mime = first_line
        .split_once(':')
        .is_some_and(|(k, _)| !k.is_empty() && k.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if !looks_mime {
        // Some programs encrypt bare text instead of a MIME part.
        let mut b = original.clone();
        b.text = Some(String::from_utf8_lossy(inner).to_string());
        b.html.clear();
        b.attachments.clear();
        b.inline_images.clear();
        b.has_remote_content = false;
        b.pgp = None;
        b.decrypted = true;
        return (b, None);
    }
    let p = parser();
    let Some(m) = p.parse(inner) else {
        let mut b = original.clone();
        b.text = Some(String::from_utf8_lossy(inner).to_string());
        b.pgp = None;
        b.decrypted = true;
        return (b, None);
    };
    let r = m.root();
    let root = r.root_part();
    let mut parts = collect_all(root, "");
    let mut own = None;
    let signed = match find_pgp(&root, "", 0) {
        Some(PgpFound::Signed(p)) => Some(PgpPayload::Signed { content: p.content, signature: p.signature, inside: p.inside }),
        _ => match find_smime(&root, "", 0) {
            Some(SmimeFound::Signed(p)) => Some(PgpPayload::SmimeSigned { content: p.content, signature: p.signature, inside: p.inside }),
            Some(SmimeFound::Opaque(d, path)) => {
                own = Some(path);
                Some(PgpPayload::SmimeOpaque(d))
            }
            _ => None,
        },
    };
    let mut h = original.h().clone();
    // Protected headers: the real subject travels inside the encryption.
    if r.headers().contains("Subject") {
        if let Some(s) = r.subject().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            h.subject = s;
        }
    }
    let html = std::mem::take(&mut parts.html);
    let mut b = original.clone();
    b.header = Some(h);
    b.has_remote_content = super::html_doc::any_remote(&html);
    b.html = html;
    b.text = parts.text;
    b.text_charset = parts.text_charset;
    let mark = |mut a: Attachment| {
        a.path = format!("{PGP_PATH}{}", a.path);
        a
    };
    b.attachments = parts.attachments.into_iter().map(mark).collect();
    let mut signed = signed;
    if let Some(PgpPayload::Signed { inside: Some(i), .. } | PgpPayload::SmimeSigned { inside: Some(i), .. }) = signed.as_mut() {
        i.attachments = std::mem::take(&mut i.attachments).into_iter().map(mark).collect();
    }
    b.inline_images = parts.inline_images;
    b.pgp = None;
    b.decrypted = true;
    if let Some(path) = own {
        // A signature with the message inside it: what stands around that. (Files there can't be opened: only named.)
        let mut c = collect_all(root, "");
        if let Some(mut o) = c.take_around(&[path]) {
            let names: Vec<String> = o.text.take().into_iter().chain(o.attachments.drain(..).map(|a| a.name)).collect();
            o.text = (!names.is_empty()).then(|| names.join("\n"));
            b.outside = Some(Box::new(match b.outside.take() {
                Some(a) => a.and(*o),
                None => *o,
            }));
        }
    }
    (b, signed)
}

/// The decoded bytes of the part at [path] of a message ("" for a single-part message). A message/rfc822 part
/// comes as the whole message it holds.
pub fn part_bytes(raw: &[u8], path: &str) -> Option<Vec<u8>> {
    let p = parser();
    let m = p.parse(raw)?;
    let mut part = m.root().root_part();
    if !path.is_empty() {
        for seg in path.split('.') {
            let i: usize = seg.parse::<usize>().ok()?.checked_sub(1)?;
            let next = part.children().nth(i)?;
            part = next;
        }
    }
    if part.is_message() {
        return Some(part.raw_body().to_vec());
    }
    Some(part.decoded().to_vec())
}

/// A part fetched on its own from the server (BODY[n]): decoded with its transfer encoding, and as text
/// in its character set when [as_text].
pub fn decode_section(data: &[u8], encoding: &str, ctype: &str, charset: Option<&str>) -> (Vec<u8>, Option<String>) {
    let mut synthetic = format!("Content-Type: {ctype}");
    if let Some(c) = charset {
        synthetic.push_str(&format!("; charset=\"{c}\""));
    }
    synthetic.push_str(&format!("\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n"));
    let mut buf = synthetic.into_bytes();
    buf.extend_from_slice(data);
    let p = parser();
    let Some(m) = p.parse(&buf) else { return (data.to_vec(), None) };
    let part = m.root().root_part();
    let bytes = part.decoded().to_vec();
    let text = if ctype.starts_with("text/") { better_text(&bytes, charset, ctype == "text/html").or_else(|| part.text().map(|t| t.to_string())) } else { None };
    (bytes, text)
}

// ------------------------------------------------------------------ writing

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Now as an RFC 5322 date in local time ("Sat, 13 Dec 2026 21:40:00 +0100").
pub fn rfc5322_now() -> String {
    let now = gtk::glib::DateTime::now_local().unwrap_or_else(|_| gtk::glib::DateTime::now_utc().unwrap());
    let off = now.utc_offset().as_seconds();
    let sign = if off < 0 { '-' } else { '+' };
    let off = off.abs();
    format!(
        "{}, {} {} {} {:02}:{:02}:{:02} {}{:02}{:02}",
        DAYS[(now.day_of_week() as usize).saturating_sub(1).min(6)],
        now.day_of_month(),
        MONTHS[(now.month() as usize).saturating_sub(1).min(11)],
        now.year(),
        now.hour(),
        now.minute(),
        now.second(),
        sign,
        off / 3600,
        (off % 3600) / 60
    )
}

/// RFC 2047 encoded words for header text that isn't plain ASCII; [first] is the room left on the first line.
pub fn encode_word(s: &str) -> String {
    if s.bytes().all(|b| (0x20..0x7f).contains(&b)) && !s.contains("=?") {
        return s.to_string();
    }
    // Chunks of whole characters, each encoded word at most 75 characters.
    let mut words = vec![];
    let mut cur = String::new();
    for c in s.chars() {
        let mut next = cur.clone();
        next.push(c);
        if b64().encode(next.as_bytes()).len() > 60 && !cur.is_empty() {
            words.push(format!("=?UTF-8?B?{}?=", b64().encode(cur.as_bytes())));
            cur.clear();
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", b64().encode(cur.as_bytes())));
    }
    words.join("\r\n ")
}

fn needs_quoting(name: &str) -> bool {
    name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c))
}

/// One address for a header: "Name <a@b>" (encoded or quoted as needed) or just "a@b".
pub fn format_address(a: &Address) -> String {
    let name = a.name.trim();
    if name.is_empty() {
        return a.email.trim().to_string();
    }
    let shown = if !name.is_ascii() {
        encode_word(name)
    } else if needs_quoting(name) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_string()
    };
    format!("{} <{}>", shown, a.email.trim())
}

fn address_list(list: &[Address]) -> String {
    list.iter().map(format_address).collect::<Vec<_>>().join(",\r\n ")
}

/// Folds a long header value at spaces (References).
fn fold(value: &str, used: usize) -> String {
    let mut out = String::new();
    let mut line = used;
    for (i, w) in value.split(' ').enumerate() {
        if i > 0 {
            if line + 1 + w.len() > 76 {
                out.push_str("\r\n ");
                line = 1;
            } else {
                out.push(' ');
                line += 1;
            }
        }
        out.push_str(w);
        line += w.len();
    }
    out
}

/// Quoted-printable (RFC 2045) for text, lines at most 76 characters, CRLF line ends kept as hard breaks.
pub fn quoted_printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let norm = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = norm.split('\n').collect();
    for (li, line) in lines.iter().enumerate() {
        let bytes = line.as_bytes();
        let mut col = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            let enc = if (b == b' ' || b == b'\t') && last {
                format!("={b:02X}")
            } else if b == b'=' || b >= 0x7f || (b < 0x20 && b != b'\t') {
                format!("={b:02X}")
            } else if col == 0 && b == b'.' {
                // A line starting with a dot: harmless, but some relays mangle it.
                "=2E".to_string()
            } else if col == 0 && bytes[i..].starts_with(b"From ") {
                "=46".to_string()
            } else {
                (b as char).to_string()
            };
            if col + enc.len() > 75 {
                out.push_str("=\r\n");
                col = 0;
            }
            out.push_str(&enc);
            col += enc.len();
        }
        if li + 1 < lines.len() {
            out.push_str("\r\n");
        }
    }
    out
}

fn base64_lines(data: &[u8]) -> String {
    let s = b64().encode(data);
    let mut out = String::with_capacity(s.len() + s.len() / 76 * 2 + 2);
    for chunk in s.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

/// A MIME parameter value: quoted ASCII, or RFC 2231 (name*=UTF-8''...) for anything else.
fn param(name: &str, value: &str) -> String {
    let clean: String = value.chars().filter(|c| !c.is_control()).collect();
    if clean.is_ascii() {
        format!("{name}=\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        let enc: String = clean
            .bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect();
        format!("{name}*=UTF-8''{enc}")
    }
}

fn boundary() -> String {
    use rand::Rng;
    let mut r = rand::thread_rng();
    let s: String = (0..24).map(|_| char::from(b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"[r.gen_range(0..62)])).collect();
    format!("=_{s}")
}

/// The text part: 7bit when it's short ASCII lines (and not [protect]ed), else quoted-printable.
fn text_part(body: &str, protect: bool) -> Vec<u8> {
    let body = body.replace("\r\n", "\n");
    let simple = !protect && body.is_ascii() && body.lines().all(|l| l.len() <= 900) && !body.lines().any(|l| l.starts_with("From ") || l.ends_with(' '));
    let mut out = String::from("Content-Type: text/plain; charset=UTF-8\r\n");
    if simple {
        out.push_str("Content-Transfer-Encoding: 7bit\r\n\r\n");
        out.push_str(&body.replace('\n', "\r\n"));
    } else {
        out.push_str("Content-Transfer-Encoding: quoted-printable\r\n\r\n");
        out.push_str(&quoted_printable(&body));
    }
    out.into_bytes()
}

/// The text and attachments as one MIME entity (headers and content). [extra_headers] go first (protected
/// headers); [ct_extra] is added to the Content-Type (protected-headers="v1").
fn content_entity(out: &OutgoingMessage, protect: bool, extra_headers: &str, ct_extra: &str) -> Vec<u8> {
    if out.attachments.is_empty() {
        let mut t = text_part(&out.body, protect);
        if !ct_extra.is_empty() {
            let s = String::from_utf8_lossy(&t).replacen("Content-Type: text/plain; charset=UTF-8", &format!("Content-Type: text/plain; charset=UTF-8{ct_extra}"), 1);
            t = s.into_bytes();
        }
        let mut v = extra_headers.as_bytes().to_vec();
        v.extend(t);
        return v;
    }
    let b = boundary();
    let mut v = Vec::new();
    v.extend_from_slice(extra_headers.as_bytes());
    v.extend_from_slice(format!("Content-Type: multipart/mixed; boundary=\"{b}\"{ct_extra}\r\n\r\n").as_bytes());
    v.extend_from_slice(format!("--{b}\r\n").as_bytes());
    v.extend(text_part(&out.body, protect));
    v.extend_from_slice(b"\r\n");
    for a in &out.attachments {
        v.extend_from_slice(format!("--{b}\r\n").as_bytes());
        let mime = if a.mime_type.trim().is_empty() { "application/octet-stream" } else { a.mime_type.trim() };
        v.extend_from_slice(format!("Content-Type: {mime}; {}\r\n", param("name", &a.name)).as_bytes());
        v.extend_from_slice(b"Content-Transfer-Encoding: base64\r\n");
        v.extend_from_slice(format!("Content-Disposition: attachment; {}\r\n\r\n", param("filename", &a.name)).as_bytes());
        v.extend_from_slice(base64_lines(&a.bytes).as_bytes());
    }
    v.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    v
}

/// Something that couldn't be put together, said for people.
pub struct BuildError(pub String);

/// The whole message as it goes out: headers, then the content (encrypted or signed when asked).
/// Bcc is written so the copy in Sent keeps it; it's taken out before the message is handed to the server.
pub fn build(from: &Address, out: &OutgoingMessage) -> Result<Vec<u8>, BuildError> {
    let domain = from.email.rsplit_once('@').map(|(_, d)| d.to_string()).filter(|d| !d.is_empty()).unwrap_or_else(|| "localhost".into());
    let id = format!("<{}@{}>", uuid_v4(), domain);
    let pgp = out.pgp.as_ref();
    let hide_subject = out.protect_subject && pgp.is_some_and(|p| !p.encrypt_to.is_empty()) && !out.subject.trim().is_empty();
    let mut h = String::new();
    h.push_str(&format!("Date: {}\r\n", rfc5322_now()));
    h.push_str(&format!("From: {}\r\n", format_address(from)));
    if !out.to.is_empty() {
        h.push_str(&format!("To: {}\r\n", address_list(&out.to)));
    }
    if !out.cc.is_empty() {
        h.push_str(&format!("Cc: {}\r\n", address_list(&out.cc)));
    }
    if !out.bcc.is_empty() {
        h.push_str(&format!("Bcc: {}\r\n", address_list(&out.bcc)));
    }
    h.push_str(&format!("Message-ID: {id}\r\n"));
    let subject = if hide_subject { HIDDEN_SUBJECT.to_string() } else { out.subject.clone() };
    h.push_str(&format!("Subject: {}\r\n", encode_word(&subject)));
    if let Some(r) = out.in_reply_to.as_deref().map(message_ids).filter(|s| !s.trim().is_empty()) {
        h.push_str(&format!("In-Reply-To: {}\r\n", r.trim()));
    }
    if let Some(r) = out.references.as_deref().map(message_ids).filter(|s| !s.trim().is_empty()) {
        h.push_str(&format!("References: {}\r\n", fold(r.trim(), 12)));
    }
    if let Some(a) = &out.autocrypt {
        h.push_str(&format!("Autocrypt: {a}\r\n"));
    }
    h.push_str("MIME-Version: 1.0\r\n");
    let mut msg = h.into_bytes();
    use crate::crypto::{pgp_engine, smime_engine};
    if let Some(sm) = &out.smime {
        // S/MIME: the text and attachments go into one inner part, which is signed (multipart/signed with
        // smime.p7s) and then, when encrypting, encrypted as a whole into smime.p7m.
        let mut bytes = canonical(&content_entity(out, true, "", ""));
        let signed = match &sm.signer {
            Some(id) => {
                let sig = smime_engine::sign(&bytes, id).map_err(|e| BuildError(crate::crypto::smime_friendly(e)))?;
                Some(smime_signed(&bytes, &sig))
            }
            None => None,
        };
        if !sm.encrypt_to.is_empty() {
            if let Some(s) = signed {
                bytes = s;
            }
            let env = smime_engine::encrypt(&bytes, &sm.encrypt_to).map_err(|e| BuildError(crate::crypto::smime_friendly(e)))?;
            msg.extend_from_slice(b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data; name=\"smime.p7m\"\r\n");
            msg.extend_from_slice(b"Content-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7m\"\r\nContent-Description: S/MIME Encrypted Message\r\n\r\n");
            msg.extend_from_slice(base64_lines(&env).as_bytes());
        } else {
            let s = signed.ok_or_else(|| BuildError(crate::crypto::smime_friendly(smime_engine::SmimeFailure::NotSmime)))?;
            msg.extend(s);
        }
    } else if let Some(p) = pgp {
        let extra = if hide_subject {
            // "Protected headers": the inner part is marked protected-headers="v1" and carries the real Subject
            // (with From, To and Cc), which Thunderbird, K-9 and MailCtrl show instead of the outer "...".
            let mut e = format!("Subject: {}\r\nFrom: {}\r\n", encode_word(&out.subject), format_address(from));
            if !out.to.is_empty() {
                e.push_str(&format!("To: {}\r\n", address_list(&out.to)));
            }
            if !out.cc.is_empty() {
                e.push_str(&format!("Cc: {}\r\n", address_list(&out.cc)));
            }
            e
        } else {
            String::new()
        };
        let ct_extra = if hide_subject { "; protected-headers=\"v1\"" } else { "" };
        let inner = canonical(&content_entity(out, true, &extra, ct_extra));
        if !p.encrypt_to.is_empty() {
            let armored = pgp_engine::encrypt(&inner, &p.encrypt_to, p.signer.as_ref()).map_err(|e| BuildError(crate::crypto::pgp_friendly(e)))?;
            let b = boundary();
            msg.extend_from_slice(format!("Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=\"{b}\"\r\n\r\n").as_bytes());
            msg.extend_from_slice(b"This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n");
            msg.extend_from_slice(format!("--{b}\r\nContent-Type: application/pgp-encrypted\r\nContent-Description: PGP/MIME version identification\r\nContent-Transfer-Encoding: 7bit\r\n\r\nVersion: 1\r\n\r\n").as_bytes());
            msg.extend_from_slice(format!("--{b}\r\nContent-Type: application/octet-stream; name=\"encrypted.asc\"\r\nContent-Description: OpenPGP encrypted message\r\nContent-Disposition: inline; filename=\"encrypted.asc\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n").as_bytes());
            msg.extend(canonical(&armored));
            if !msg.ends_with(b"\r\n") {
                msg.extend_from_slice(b"\r\n");
            }
            msg.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
        } else {
            let signer = p.signer.as_ref().ok_or_else(|| BuildError(crate::crypto::pgp_friendly(pgp_engine::PgpFailure::NoSigningKey)))?;
            let sig = pgp_engine::sign_detached(&inner, signer).map_err(|e| BuildError(crate::crypto::pgp_friendly(e)))?;
            let b = boundary();
            msg.extend_from_slice(format!("Content-Type: multipart/signed; micalg=\"pgp-sha256\"; protocol=\"application/pgp-signature\"; boundary=\"{b}\"\r\n\r\n").as_bytes());
            msg.extend_from_slice(b"This is an OpenPGP/MIME signed message (RFC 4880 and 3156)\r\n");
            msg.extend_from_slice(format!("--{b}\r\n").as_bytes());
            msg.extend_from_slice(&inner);
            msg.extend_from_slice(format!("\r\n--{b}\r\nContent-Type: application/pgp-signature; name=\"signature.asc\"\r\nContent-Description: OpenPGP digital signature\r\nContent-Disposition: attachment; filename=\"signature.asc\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n").as_bytes());
            msg.extend(canonical(&sig));
            if !msg.ends_with(b"\r\n") {
                msg.extend_from_slice(b"\r\n");
            }
            msg.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
        }
    } else {
        msg.extend(content_entity(out, false, "", ""));
        if !msg.ends_with(b"\r\n") {
            msg.extend_from_slice(b"\r\n");
        }
    }
    Ok(canonical(&msg))
}

/// `multipart/signed` (S/MIME) around [content], exactly as signed, with the DER signature: as one MIME part.
fn smime_signed(content: &[u8], sig: &[u8]) -> Vec<u8> {
    let b = boundary();
    let mut v = Vec::new();
    v.extend_from_slice(format!("Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; micalg=sha-256; boundary=\"{b}\"\r\n\r\n").as_bytes());
    v.extend_from_slice(b"This is an S/MIME signed message\r\n");
    v.extend_from_slice(format!("--{b}\r\n").as_bytes());
    v.extend_from_slice(content);
    v.extend_from_slice(format!("\r\n--{b}\r\nContent-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7s\"\r\nContent-Description: S/MIME Cryptographic Signature\r\n\r\n").as_bytes());
    v.extend_from_slice(base64_lines(sig).as_bytes());
    v.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
    v
}

pub fn uuid_v4() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// The message without its Bcc header (what the recipients get).
pub fn without_bcc(raw: &[u8]) -> Vec<u8> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 2).unwrap_or(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    let mut skipping = false;
    while i < end {
        let line_end = raw[i..end].windows(2).position(|w| w == b"\r\n").map(|j| i + j + 2).unwrap_or(end);
        let line = &raw[i..line_end];
        let continuation = line.first().is_some_and(|b| *b == b' ' || *b == b'\t');
        if !continuation {
            skipping = line.len() >= 4 && line[..4].eq_ignore_ascii_case(b"bcc:");
        }
        if !skipping {
            out.extend_from_slice(line);
        }
        i = line_end;
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// Replaces the Date header of a prepared message with now (sent later: its content isn't touched).
pub fn with_date_now(raw: &[u8]) -> Vec<u8> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 2).unwrap_or(raw.len());
    let mut out = Vec::with_capacity(raw.len() + 40);
    let mut i = 0;
    let mut skipping = false;
    let mut done = false;
    while i < end {
        let line_end = raw[i..end].windows(2).position(|w| w == b"\r\n").map(|j| i + j + 2).unwrap_or(end);
        let line = &raw[i..line_end];
        let continuation = line.first().is_some_and(|b| *b == b' ' || *b == b'\t');
        if !continuation {
            skipping = line.len() >= 5 && line[..5].eq_ignore_ascii_case(b"date:");
            if skipping && !done {
                out.extend_from_slice(format!("Date: {}\r\n", rfc5322_now()).as_bytes());
                done = true;
            }
        }
        if !skipping {
            out.extend_from_slice(line);
        }
        i = line_end;
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// Every recipient (To, Cc, Bcc) and the From address of a prepared message.
pub fn envelope_of(raw: &[u8]) -> (Option<String>, Vec<String>) {
    let p = parser();
    let Some(m) = p.parse_headers(raw) else { return (None, vec![]) };
    let r = m.root();
    let from = addresses(r.from()).into_iter().next().map(|a| a.email);
    let mut rcpt: Vec<String> = vec![];
    for l in [r.to(), r.cc(), r.bcc()] {
        for a in addresses(l) {
            if !a.email.is_empty() && !rcpt.iter().any(|x| x.eq_ignore_ascii_case(&a.email)) {
                rcpt.push(a.email);
            }
        }
    }
    (from, rcpt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_left_out_without_a_word() {
        let mail = |n: usize, html: bool, extra: usize| {
            let kind = if html { "html" } else { "plain" };
            let parts: String = (1..=n).map(|i| format!("--m\r\nContent-Type: text/{kind}\r\n\r\nword{i}. {}\r\n", "x".repeat(extra))).collect();
            let b = body_from_raw(MessageHeader::default(), format!("From: bob@example.org\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n{parts}--m--\r\n").as_bytes());
            (b.html.len(), b.html.concat() + &b.text.unwrap_or_default())
        };
        for html in [true, false] {
            let (pages, all) = mail(200, html, 0);
            assert_eq!(if html { PAGES_MAX } else { 0 }, pages);
            assert!((1..=200).all(|i| all.contains(&format!("word{i}."))));
            assert!(!all.contains(MORE));
            // More than is ever shown: it says so.
            assert!(mail(MAX_PIECES + 5, html, 0).1.contains(MORE));
            let (_, big) = mail(3, html, TEXT_MAX / 2);
            assert!(big.contains("word1.") && !big.contains("word3.") && big.contains(MORE));
        }
    }

    #[test]
    fn signed_content_extracts_first_part() {
        let raw = b"Content-Type: multipart/signed; boundary=\"b1\"\r\n\r\npre\r\n--b1\r\nContent-Type: text/plain\r\n\r\nHello\r\n--b1\r\nsig\r\n--b1--\r\n";
        assert_eq!(signed_content(raw, "b1").unwrap(), b"Content-Type: text/plain\r\n\r\nHello".to_vec());
    }

    #[test]
    fn qp_round_trip() {
        let s = "Héllo wörld = test  \nline two";
        let q = quoted_printable(s);
        assert!(q.contains("=C3=A9"));
        assert!(q.lines().all(|l| l.len() <= 76));
        let (dec, text) = decode_section(q.as_bytes(), "quoted-printable", "text/plain", Some("utf-8"));
        assert!(!dec.is_empty());
        assert_eq!(text.unwrap().replace("\r\n", "\n"), s);
    }

    #[test]
    fn an_answer_names_the_message_it_answers() {
        let raw = b"From: Bob <bob@example.org>\r\nMessage-ID: <two@example.org>\r\nReferences: <one@example.org>\r\n <x@example.org><y@example.org>\r\nSubject: s\r\n\r\nbody\r\n";
        let b = body_from_raw(MessageHeader::default(), raw);
        assert_eq!(b.message_id.as_deref(), Some("<two@example.org>"));
        // As kept by drafts of earlier versions too: without < and >.
        for id in ["<two@example.org>", "two@example.org"] {
            let out = OutgoingMessage { in_reply_to: Some(id.into()), references: Some(format!("{} {id}", b.references.clone().unwrap())), ..Default::default() };
            let sent = String::from_utf8(build(&Address::new("", "alice@example.org"), &out).unwrap_or_else(|_| panic!())).unwrap();
            assert!(sent.contains("\r\nIn-Reply-To: <two@example.org>\r\n"), "{sent}");
            assert!(sent.replace("\r\n ", " ").contains("References: <one@example.org> <x@example.org> <y@example.org> <two@example.org>\r\n"), "{sent}");
        }
    }

    #[test]
    fn bcc_removed() {
        let raw = b"From: a@b\r\nBcc: x@y,\r\n z@w\r\nSubject: s\r\n\r\nbody\r\nBcc: not a header\r\n";
        let out = without_bcc(raw);
        assert_eq!(out, b"From: a@b\r\nSubject: s\r\n\r\nbody\r\nBcc: not a header\r\n".to_vec());
    }

    #[test]
    fn encode_words() {
        assert_eq!(encode_word("Hello"), "Hello");
        let e = encode_word("Grüße aus Brüssel");
        assert!(e.starts_with("=?UTF-8?B?"));
        assert_eq!(format_address(&Address::new("Doe, John", "j@x.org")), "\"Doe, John\" <j@x.org>");
    }

    #[test]
    fn internal_dates() {
        assert_eq!(internal_date("17-Jul-1996 02:44:25 -0700"), 837596665000);
    }
}
#[cfg(test)]
mod tz_tests {
    #[test]
    fn header_date_zone() {
        let h = super::header_fields(b"Date: Wed, 17 Jul 1996 02:44:25 -0700\r\n\r\n");
        assert_eq!(h.date, 837596665000);
        let h = super::header_fields(b"Date: Wed, 17 Jul 1996 11:44:25 +0200\r\n\r\n");
        assert_eq!(h.date, 837596665000);
    }
}
