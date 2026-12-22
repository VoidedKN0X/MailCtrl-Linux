// SPDX-License-Identifier: GPL-3.0-only
//! Searching what is on this phone: the message lists (sender, recipients, subject) and the text of
//! the messages kept whole. It answers at once and without a connection; the server is asked next.

use std::collections::HashSet;

use super::MessageHeader;
use crate::data::cache;
use crate::mail::store;

/// Bigger messages are nearly all attachment: found by their subject and people only.
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// What was typed as words; every one has to be somewhere in the message, in any order.
pub fn words(query: &str) -> Vec<String> {
    let mut v: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    v.sort_by_key(|w| std::cmp::Reverse(w.len()));
    v.dedup();
    v
}

fn head(h: &MessageHeader) -> String {
    let mut s = h.subject.to_lowercase();
    for a in h.from.iter().chain(h.to.iter()) {
        s.push('\n');
        s.push_str(&a.name.to_lowercase());
        s.push(' ');
        s.push_str(&a.email.to_lowercase());
    }
    s
}

/// The words of `ws` that aren't in the list's own line for `h`.
fn missing<'a>(h: &MessageHeader, ws: &'a [String]) -> Vec<&'a String> {
    let s = head(h);
    ws.iter().filter(|w| !s.contains(w.as_str())).collect()
}

/// The messages of `folders` whose sender, recipients and subject have every word, newest first.
pub fn in_lists(account: &str, folders: &[String], ws: &[String]) -> Vec<MessageHeader> {
    if ws.is_empty() {
        return vec![];
    }
    merge(folders.iter().flat_map(|f| cache::messages(account, f)).filter(|h| missing(h, ws).is_empty()).collect(), vec![])
}

fn text_has(raw: &[u8], ws: &[&String]) -> bool {
    let p = super::mime::parser();
    let Some(m) = p.parse(raw) else { return false };
    let mut all = String::new();
    for i in 0..m.text_body().len().min(20) {
        if let Some(t) = m.body_text(i) {
            all.push_str(&t.to_lowercase());
            all.push('\n');
        }
    }
    // Line breaks in the text aren't the typed words' business: they hold no spaces.
    ws.iter().all(|w| all.contains(w.as_str()))
}

/// The messages kept whole on this phone whose text has the words their list line doesn't. Opens
/// every copy, so not on the main thread; `go_on` false stops it.
pub fn in_texts(account: &str, folders: &[String], ws: &[String], go_on: impl Fn() -> bool) -> Vec<MessageHeader> {
    let mut out = vec![];
    if ws.is_empty() || !store::enabled() {
        return out;
    }
    for f in folders {
        for h in cache::messages(account, f) {
            if !go_on() {
                return vec![];
            }
            let left = missing(&h, ws);
            if left.is_empty() {
                continue;
            }
            if store::peek(account, f, h.uid, MAX_TEXT_BYTES).is_some_and(|raw| text_has(&raw, &left)) {
                out.push(h);
            }
        }
    }
    out
}

/// Both lists together without doubles (`new`'s flags count: they're the server's), newest first.
pub fn merge(old: Vec<MessageHeader>, new: Vec<MessageHeader>) -> Vec<MessageHeader> {
    let mut seen = HashSet::new();
    let mut v: Vec<MessageHeader> = new.into_iter().chain(old).filter(|h| seen.insert(h.key())).collect();
    v.sort_by(|a, b| b.date.cmp(&a.date));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::Address;

    fn h(uid: u32, from: &str, subject: &str, date: i64) -> MessageHeader {
        MessageHeader {
            account_id: "a".into(),
            folder: "INBOX".into(),
            uid,
            from: Some(Address { name: from.into(), email: format!("{}@example.org", from.to_lowercase()) }),
            to: vec![],
            subject: subject.into(),
            date,
            seen: false,
            flagged: false,
            answered: false,
            has_attachments: false,
            size: -1,
            message_id: None,
            refs: vec![],
        }
    }

    #[test]
    fn every_word_somewhere() {
        let m = h(1, "Alice", "The Garden plan", 1);
        assert!(missing(&m, &words("garden ALICE")).is_empty());
        assert!(missing(&m, &words("example.org plan")).is_empty());
        assert_eq!(missing(&m, &words("garden shed")), ["shed"]);
        assert!(words("  ").is_empty());
    }

    #[test]
    fn text_of_kept_messages() {
        let raw = b"From: a@example.org\r\nSubject: x\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nThe caf=C3=A9 opens on Mon=\r\nday.\r\n";
        let ws = words("CAF\u{c9} monday");
        assert!(text_has(raw, &ws.iter().collect::<Vec<_>>()));
        let html = b"From: a@example.org\r\nSubject: x\r\nMIME-Version: 1.0\r\nContent-Type: text/html\r\n\r\n<p class=\"hidden\">Your <b>invoice</b></p>\r\n";
        let w = |s: &str| words(s).iter().map(|x| text_has(html, &[x])).collect::<Vec<_>>();
        assert_eq!(w("invoice"), [true]);
        assert_eq!(w("hidden"), [false]);
        assert!(!text_has(b"", &[&"x".to_string()]));
    }

    #[test]
    fn doubles_go_and_the_server_wins() {
        let mut seen = h(1, "Alice", "one", 10);
        seen.seen = true;
        let v = merge(vec![h(1, "Alice", "one", 10), h(3, "Bob", "three", 30)], vec![seen, h(2, "Bob", "two", 20)]);
        assert_eq!(v.iter().map(|m| (m.uid, m.seen)).collect::<Vec<_>>(), [(3, false), (2, false), (1, true)]);
    }
}
