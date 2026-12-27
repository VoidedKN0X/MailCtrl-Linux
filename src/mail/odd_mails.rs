// SPDX-License-Identifier: GPL-3.0-only
//! Mail as it isn't supposed to be (all of it made up), for the unit tests here and for the tests against a
//! real server: broken MIME, every character set, huge headers, deep nesting.

pub struct Odd {
    pub name: &'static str,
    pub raw: Vec<u8>,
    pub subject: Option<String>,
    /// Must be in the text or the HTML.
    pub text: Option<String>,
    /// The names of the attachments (None: not looked at).
    pub files: Option<Vec<&'static str>>,
}

/// (name, the text, its bytes in hex)
const CHARSETS: &[(&str, &str, &str)] = &[
    ("iso-8859-1", "Größe für Zoë", "4772f6df652066fc72205a6feb"),
    ("iso-8859-2", "Zażółć gęślą jaźń", "5a61bff3b3e62067eab66cb1206a61bcf1"),
    ("iso-8859-5", "Привет мир", "bfe0d8d2d5e220dcd8e0"),
    ("iso-8859-7", "Καλημέρα", "cae1ebe7ecddf1e1"),
    ("iso-8859-9", "Şimdi ığü", "de696d646920fdf0fc"),
    ("iso-8859-15", "100 € café", "31303020a420636166e9"),
    ("windows-1250", "Příliš žluťoučký", "50f8ed6c699a209e6c759d6f75e86bfd"),
    ("windows-1251", "Привет мир", "cff0e8e2e5f220ece8f0"),
    ("windows-1252", "“quoted” – 5 €", "9371756f74656494209620352080"),
    ("cp1252", "“quoted” – 5 €", "9371756f74656494209620352080"),
    ("windows-1253", "Καλημέρα", "cae1ebe7ecddf1e1"),
    ("windows-1255", "שלום עולם", "f9ece5ed20f2e5eced"),
    ("iso-8859-8-i", "שלום עולם", "f9ece5ed20f2e5eced"),
    ("windows-1256", "مرحبا", "e3d1cdc8c7"),
    ("windows-1257", "Ąžuolas", "c0fe756f6c6173"),
    ("koi8-r", "Привет мир", "f0d2c9d7c5d420cdc9d2"),
    ("koi8-u", "Привіт", "f0d2c9d7a6d4"),
    ("windows-874", "สวัสดี", "cac7d1cab4d5"),
    ("tis-620", "สวัสดี", "cac7d1cab4d5"),
    ("macintosh", "Größe", "47729aa765"),
    ("ibm850", "Größe", "477294e165"),
    ("shift_jis", "日本語テスト", "93fa967b8cea836583588367"),
    ("euc-jp", "日本語テスト", "c6fccbdcb8eca5c6a5b9a5c8"),
    ("iso-2022-jp", "日本語テスト", "1b2442467c4b5c386c2546253925481b2842"),
    ("gb2312", "你好世界", "c4e3bac3cac0bde7"),
    ("gbk", "你好世界", "c4e3bac3cac0bde7"),
    ("gb18030", "你好世界", "c4e3bac3cac0bde7"),
    ("big5", "你好世界", "a741a66ea540acc9"),
    ("euc-kr", "안녕하세요", "bec8b3e7c7cfbcbcbfe4"),
    ("ks_c_5601-1987", "안녕하세요", "bec8b3e7c7cfbcbcbfe4"),
    ("utf-7", "Größe", "47722b4150594133772d65"),
    ("utf-16", "日本語", "fffee5652c679e8a"),
    ("utf-16le", "日本語", "e5652c679e8a"),
    ("utf-16be", "日本語", "65e5672c8a9e"),
    ("utf8", "Größe 日本", "4772c3b6c39f6520e697a5e69cac"),
    ("UTF-8", "Größe 🎄", "4772c3b6c39f6520f09f8e84"),
    ("us-ascii", "Größe", "4772c3b6c39f65"),
    ("x-unknown", "Größe", "4772c3b6c39f65"),
    ("", "Größe 日本", "4772c3b6c39f6520e697a5e69cac"),
    ("unknown-8bit", "Größe", "4772c3b6c39f65"),
];

fn odd(name: &'static str, raw: impl Into<Vec<u8>>, subject: &str, text: &str, files: &[&'static str]) -> Odd {
    let opt = |s: &str| (!s.is_empty()).then(|| s.to_string());
    Odd { name, raw: raw.into(), subject: opt(subject), text: opt(text), files: Some(files.to_vec()) }
}

fn head(subject: &str) -> String {
    format!("From: Bob <bob@example.org>\r\nTo: alice@example.org\r\nDate: Tue, 01 Dec 2026 10:00:00 +0100\r\nMessage-ID: <odd-{}@example.org>\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\n", hex::encode(&subject.as_bytes()[..subject.len().min(20)]))
}

pub fn all() -> Vec<Odd> {
    use base64::Engine;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let mut v = vec![];
    for (cs, text, bytes) in CHARSETS {
        let b = hex::decode(bytes).unwrap();
        // UTF-16 has zero bytes: only as base64.
        let ct = if cs.is_empty() { "text/plain".to_string() } else { format!("text/plain; charset={cs}") };
        let mut raw = format!("{}Content-Type: {ct}\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n", head(&format!("base64 {cs}")), b64(&b)).into_bytes();
        v.push(odd("a character set, base64", raw.clone(), &format!("base64 {cs}").trim().to_string(), text, &[]));
        if !b.contains(&0) {
            raw = format!("{}Content-Type: {ct}\r\nContent-Transfer-Encoding: 8bit\r\n\r\n", head(&format!("8bit {cs}"))).into_bytes();
            raw.extend_from_slice(&b);
            raw.extend_from_slice(b"\r\n");
            v.push(odd("a character set, 8bit", raw, &format!("8bit {cs}").trim().to_string(), text, &[]));
            if !cs.is_empty() && !["us-ascii", "x-unknown", "unknown-8bit"].contains(cs) {
                v.push(odd("a character set in the subject", format!("{}\r\nx\r\n", head(&format!("=?{cs}?B?{}?=", b64(&b)))), text, "x", &[]));
            }
        }
    }
    v.push(odd("nothing but a body", "just text without any header\r\n", "", "", &[]));
    v.push(odd("no body", head("no body"), "no body", "", &[]));
    v.push(odd("no From, no Date", "Subject: bare\r\n\r\nhello\r\n", "bare", "hello", &[]));
    v.push(odd("bare 8-bit subject", [head("X").replace("Subject: X", "Subject: Größe").into_bytes(), b"\r\nhello\r\n".to_vec()].concat(), "Größe", "hello", &[]));
    v.push(odd("quotes and brackets", format!("{}\r\nhello\r\n", head("a \"quoted\" (subject) \\ {12} [x] <y> *")), "a \"quoted\" (subject) \\ {12} [x] <y> *", "hello", &[]));
    v.push(odd("encoded words back to back", format!("{}\r\nhello\r\n", head("=?utf-8?q?Gr=C3=B6?=\r\n =?utf-8?q?=C3=9Fe?= and =?utf-8?q?more?=")), "Größe and more", "hello", &[]));
    v.push(odd("a letter cut over two encoded words", format!("{}\r\nhello\r\n", head("=?utf-8?B?R3LD?= =?utf-8?B?tsOfZQ==?=")), "Größe", "hello", &[]));
    v.push(odd("a broken encoded word", format!("{}\r\nhello\r\n", head("=?utf-8?B?not base64!!?= tail")), "", "hello", &[]));
    v.push(odd("unclosed encoded word", format!("{}\r\nhello\r\n", head("=?utf-8?q?open")), "=?utf-8?q?open", "hello", &[]));
    v.push(odd("a multipart without an end", format!("{}Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nstill here", head("no end")), "no end", "still here", &[]));
    v.push(odd("a multipart without a boundary", format!("{}Content-Type: multipart/mixed\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nstill here\r\n--b--\r\n", head("no boundary")), "no boundary", "still here", &[]));
    v.push(odd("a boundary that never comes", format!("{}Content-Type: multipart/mixed; boundary=zzz\r\n\r\nonly this text\r\n", head("wrong boundary")), "wrong boundary", "only this text", &[]));
    v.push(odd("an empty multipart", format!("{}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b--\r\n", head("empty multipart")), "empty multipart", "", &[]));
    v.push(odd("a strange content type", format!("{}Content-Type: ;;;=\r\n\r\nstill text\r\n", head("strange type")), "strange type", "still text", &[]));
    v.push(odd("an unknown encoding", format!("{}Content-Type: text/plain\r\nContent-Transfer-Encoding: x-rot13\r\n\r\nstill text\r\n", head("strange encoding")), "strange encoding", "still text", &[]));
    v.push(odd("broken base64", format!("{}Content-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8gd29ybGQ*\r\n==\r\n", head("broken base64")), "broken base64", "hello", &[]));
    v.push(odd("broken quoted-printable", format!("{}Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n100=% =ZZ caf=C3=A9 =\r\n", head("broken qp")), "broken qp", "café", &[]));
    v.push(odd("lines ending in LF only", head("bare LF").replace("\r\n", "\n") + "\nfirst\nsecond\n", "bare LF", "second", &[]));
    v.push(odd("one very long line", format!("{}Content-Type: text/plain\r\n\r\n{}END\r\n", head("long line"), "word ".repeat(40_000)), "long line", "END", &[]));
    v.push(odd("a huge header", format!("{}X-Big: {}\r\n\r\nafter the header\r\n", head("huge header"), "abcdefghi\r\n ".repeat(20_000)), "huge header", "after the header", &[]));
    v.push(odd("a very long subject", format!("{}\r\nhello\r\n", head(&"long subject ".repeat(1500))), "", "hello", &[]));
    let many: String = (0..2000).map(|i| format!("Person {i} <p{i}@example.org>,\r\n ")).collect();
    v.push(odd("two thousand recipients", format!("{}Cc: {many}last@example.org\r\n\r\nhello all\r\n", head("many recipients")), "many recipients", "hello all", &[]));
    v.push(odd("a group address", format!("{}Cc: Team: a@example.org, b@example.org;, undisclosed-recipients:;\r\n\r\nhello\r\n", head("group")), "group", "hello", &[]));
    // Nested messages, thirty deep.
    let mut inner = format!("{}Content-Type: text/plain\r\n\r\nat the bottom\r\n", head("bottom"));
    for i in 0..30 {
        inner = format!("{}Content-Type: multipart/mixed; boundary=\"n{i}\"\r\n\r\n--n{i}\r\nContent-Type: text/plain\r\n\r\nlevel {i}\r\n--n{i}\r\nContent-Type: message/rfc822\r\n\r\n{inner}\r\n--n{i}--\r\n", head(&format!("level {i}")));
    }
    v.push(Odd { name: "thirty nested messages", raw: inner.into_bytes(), subject: Some("level 29".into()), text: Some("level 29".into()), files: None });
    let mut deep = "Content-Type: text/plain\r\n\r\ndeep down\r\n".to_string();
    for i in 0..60 {
        deep = format!("Content-Type: multipart/mixed; boundary=\"m{i}\"\r\n\r\n--m{i}\r\n{deep}\r\n--m{i}--\r\n");
    }
    v.push(Odd { name: "sixty nested multiparts", raw: (head("deep multiparts") + &deep).into_bytes(), subject: Some("deep multiparts".into()), text: None, files: None });
    // Attachment names.
    let file = |cd: &str, ct: &str| format!("{}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nsee the file\r\n--b\r\nContent-Type: {ct}\r\nContent-Disposition: {cd}\r\n\r\ndata\r\n--b--\r\n", head(cd.split(';').nth(1).unwrap_or("file").trim()));
    let mut f = |cd: &str, ct: &str, want: &'static str| {
        v.push(Odd { name: "an attachment's name", raw: file(cd, ct).into_bytes(), subject: None, text: Some("see the file".into()), files: Some(vec![want]) });
    };
    f("attachment; filename*=utf-8''Gr%C3%B6%C3%9Fe%20%E6%97%A5.pdf", "application/pdf", "Größe 日.pdf");
    f("attachment; filename*0*=utf-8''Gr%C3%B6; filename*1*=%C3%9Fe; filename*2=.pdf", "application/pdf", "Größe.pdf");
    f("attachment; filename=\"=?utf-8?B?R3LDtsOfZS5wZGY=?=\"", "application/pdf", "Größe.pdf");
    f("attachment; filename=\"a \\\"b\\\" \\\\ c.pdf\"", "application/pdf", "a \"b\" \\ c.pdf");
    f("attachment; filename=plain name.pdf", "application/pdf", "plain name.pdf");
    f("attachment", "application/pdf; name=\"from-type.pdf\"", "from-type.pdf");
    v.push(odd("text after a calendar", format!("{}Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nplain words\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>html words</p>\r\n--b\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n--b--\r\n", head("invitation")), "invitation", "html words", &[]));
    let two = |sub: &str, parts: &[(&str, &str)]| {
        let mut m = format!("Content-Type: multipart/{sub}; boundary=\"{sub}-{}\"\r\n\r\n", parts.len());
        for (h, b) in parts {
            m.push_str(&format!("--{sub}-{}\r\n{h}{}{b}\r\n", parts.len(), if h.is_empty() { "" } else { "\r\n\r\n" }));
        }
        m + &format!("--{sub}-{}--\r\n", parts.len())
    };
    let pic = ("Content-Type: image/png; name=p.png\r\nContent-Disposition: inline; filename=p.png", "xx");
    v.push(odd("text around a picture", head("around") + &two("mixed", &[("Content-Type: text/plain", "above"), pic, ("Content-Type: text/plain", "below")]), "around", "above\nbelow", &["p.png"]));
    v.push(odd("HTML around a picture", head("around html") + &two("mixed", &[("Content-Type: text/html", "<p>above</p>"), pic, ("Content-Type: text/html", "<p>below</p>")]), "around html", "<p>above</p><p>below</p>", &["p.png"]));
    let apple = two("mixed", &[("Content-Type: text/html", "<p>one</p>"), pic, ("Content-Type: text/html", "<p>two</p>")]);
    v.push(odd("Apple Mail's way", head("apple") + &two("alternative", &[("Content-Type: text/plain", "one two"), ("", &apple)]), "apple", "<p>one</p><p>two</p>", &["p.png"]));
    let alt = two("alternative", &[("Content-Type: text/plain", "words"), ("Content-Type: text/html", "<p>words</p>")]);
    v.push(odd("a mailing list's footer", head("list") + &two("mixed", &[("", &alt), ("Content-Type: text/plain", "foot & <er>")]), "list", "<p>words</p><pre>foot &amp; &lt;er&gt;</pre>", &[]));
    v.push(odd("HTML with 8-bit letters and a charset of its own", [format!("{}Content-Type: text/html\r\nContent-Transfer-Encoding: 8bit\r\n\r\n<html><head><meta charset=\"iso-8859-1\"></head><body>Gr", head("meta charset")).as_bytes(), &[0xf6, 0xdf], b"e</body></html>\r\n"].concat(), "meta charset", "Größe", &[]));
    v.push(odd("a zero byte in the text", [format!("{}Content-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\n", head("zero byte")), b64(b"before\0after"), "\r\n".into()].concat(), "zero byte", "after", &[]));
    v
}

mod tests {
    use super::super::mime;
    use super::super::MessageHeader;

    fn blank() -> MessageHeader {
        MessageHeader { account_id: "a".into(), folder: "INBOX".into(), uid: 1, from: None, to: vec![], subject: String::new(), date: 0, seen: false, flagged: false, answered: false, has_attachments: false, size: -1, message_id: None, refs: vec![] }
    }

    #[test]
    fn odd_mail_is_readable() {
        let mut bad = vec![];
        for o in super::all() {
            let b = mime::body_from_raw(blank(), &o.raw);
            bad.extend(super::check(&o, &b));
            let f = mime::header_fields(&o.raw);
            if o.subject.as_ref().is_some_and(|s| *s != f.subject) {
                bad.push(format!("{}: in the list the subject is {:?}, not {:?}", o.name, f.subject, o.subject));
            }
        }
        assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
    }
}

#[cfg(test)]
mod signed {
    use super::super::{MessageHeader, PgpPayload, mime};

    fn open(raw: &str) -> super::super::MessageBody {
        let h = MessageHeader { account_id: "a".into(), folder: "INBOX".into(), uid: 1, from: None, to: vec![], subject: String::new(), date: 0, seen: false, flagged: false, answered: false, has_attachments: false, size: -1, message_id: None, refs: vec![] };
        mime::body_from_raw(h, raw.as_bytes())
    }

    const SIGNED: &str = "Content-Type: multipart/signed; boundary=s; protocol=\"application/pgp-signature\"\r\n\r\n--s\r\nContent-Type: text/plain\r\n\r\nreal words\r\n--s\r\nContent-Type: application/pgp-signature\r\n\r\nsig\r\n--s--\r\n";

    /// Someone's signed message with other text put before it: the signature must not cover that text.
    /// A picture stays off the list of files only when the text shows it.
    #[test]
    fn a_picture_no_text_shows_is_listed() {
        let picture = |id: &str| format!("--r\r\nContent-Type: image/png; name=\"{id}.png\"\r\nContent-ID: <{id}>\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n", if id.starts_with("huge") { "iVBORw0KGgoAAAANSUhEUgAA6mAAAOpgCAAAAAA=" } else { "iVBORw0KGgoAAAANSUhEUgAAAAkAAAAJCAAAAAA=" });
        let files = |kind: &str, text: &str| {
            let b = open(&format!("MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=r\r\n\r\n--r\r\nContent-Type: {kind}\r\n\r\n{text}\r\n{}{}--r--\r\n", picture("one@x"), picture("two@x")));
            b.files().into_iter().map(|a| a.name).collect::<Vec<_>>()
        };
        assert_eq!(files("text/html", "<p>Look: <img src=\"cid:one%40x\"></p>"), ["two@x.png"]);
        assert!(files("text/html", "<img src='cid:one@x'><img src=CID:two@x>").is_empty());
        assert_eq!(files("text/plain", "Two pictures"), ["one@x.png", "two@x.png"]);
        // Nor one that is too large to show.
        let b = open(&format!("MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=r\r\n\r\n--r\r\nContent-Type: text/html\r\n\r\n<img src='cid:huge@x'><img src='cid:one@x'>\r\n{}{}--r--\r\n", picture("huge@x"), picture("one@x")));
        assert_eq!(b.files().into_iter().map(|a| a.name).collect::<Vec<_>>(), ["huge@x.png"]);
        // Nor what finds no more room beside the others: each of eleven of 60 megapixels is in the text or in the list.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0DIHDR".to_vec();
        png.extend([10_000u32.to_be_bytes(), 6_000u32.to_be_bytes()].concat());
        png.extend([8, 0, 0, 0, 0]);
        let ids: Vec<String> = (0..11).map(|n| format!("p{n}")).collect();
        let list: Vec<super::super::Attachment> = ids.iter().map(|i| super::super::Attachment { path: String::new(), name: i.clone(), mime_type: "image/png".into(), size: 1, content_id: Some(i.clone()), is_inline: true }).collect();
        let images = ids.iter().map(|i| (i.clone(), ("image/png".to_string(), png.clone()))).collect();
        let html = ids.iter().map(|i| format!("<img src=\"cid:{i}\"><img src=\"cid:{i}\">")).collect::<String>();
        assert_eq!(super::super::files(&list, &images, &[html]).into_iter().map(|a| a.name).collect::<Vec<_>>(), ["p10"]);
    }

    #[test]
    fn text_around_a_signed_part_is_told_apart() {
        let b = open(&format!("From: bob@example.org\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/html\r\n\r\n<p>pay me</p>\r\n--m\r\n{SIGNED}\r\n--m--\r\n"));
        let Some(PgpPayload::Signed { content, inside: Some(i), .. }) = &b.pgp else { panic!("{:?}", b.pgp) };
        assert_eq!(content, b"Content-Type: text/plain\r\n\r\nreal words");
        assert_eq!((i.text.as_deref(), i.html.len()), (Some("real words"), 0));
        assert!(b.html.concat().contains("pay me"), "all of it, while nobody is said to have signed it");
        // The usual kind: the whole message is signed.
        assert!(matches!(open(&format!("From: bob@example.org\r\n{SIGNED}")).pgp, Some(PgpPayload::Signed { inside: None, .. })));
    }

    /// A third part, or text in the part that holds the signature, isn't signed either.
    #[test]
    fn more_than_the_signed_content_in_a_signed_part() {
        for more in [
            SIGNED.replace("--s--", "--s\r\nContent-Type: text/plain\r\n\r\npay me\r\n--s--"),
            SIGNED.replace("application/pgp-signature\r\n\r\nsig", "text/plain\r\n\r\npay me\r\nsig"),
        ] {
            let b = open(&format!("From: bob@example.org\r\n{more}"));
            let Some(PgpPayload::Signed { inside, .. }) = &b.pgp else { panic!("{:?}", b.pgp) };
            assert!(!b.text.as_deref().unwrap_or("").contains("pay me") || inside.as_ref().is_some_and(|i| i.text.as_deref() == Some("real words")), "shown as signed: {:?}", b.text);
        }
    }

    /// The boundary line of the signed part is also in another part, with the words that were really signed.
    #[test]
    fn signed_content_comes_from_the_signed_part_itself() {
        let evil = SIGNED.replace("real words", "evil words");
        let b = open(&format!("From: bob@example.org\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/calendar\r\n\r\n{SIGNED}\r\n--m\r\n{evil}\r\n--m--\r\n"));
        let Some(PgpPayload::Signed { content, .. }) = b.pgp else { panic!() };
        assert!(content.ends_with(b"evil words"), "checked against what is shown: {}", String::from_utf8_lossy(&content));
    }
}

/// What isn't right about [b], the opened message.
pub fn check(o: &Odd, b: &super::MessageBody) -> Vec<String> {
    let mut bad = vec![];
    let cut = |s: &str| s.chars().take(90).collect::<String>();
    if let Some(s) = &o.subject
        && b.h().subject != *s
    {
        bad.push(format!("{}: the subject is {:?}, not {:?}", o.name, cut(&b.h().subject), s));
    }
    if let Some(t) = &o.text
        && !b.text.as_ref().is_some_and(|x| x.contains(t.as_str()))
        && !b.html.concat().contains(t.as_str())
    {
        bad.push(format!("{} ({}): no {t:?} in {:?} / {:?}", o.name, b.h().subject, b.text.as_deref().map(cut), b.html.iter().map(|h| cut(h)).collect::<Vec<_>>()));
    }
    if let Some(f) = &o.files {
        let have: Vec<&str> = b.attachments.iter().map(|a| a.name.as_str()).collect();
        if have != *f {
            bad.push(format!("{} ({}): attachments {have:?}, not {f:?}", o.name, b.h().subject));
        }
    }
    bad
}
