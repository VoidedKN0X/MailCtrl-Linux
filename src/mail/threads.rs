// SPDX-License-Identifier: GPL-3.0-only
//! Conversations (Threads.kt): which messages of a list belong together (a message and its answers).
//!
//! Two messages are in the same conversation when one names the other's Message-ID in its "References" or
//! "In-Reply-To" header, or both name the same one, or (when the headers don't say) one of them is an answer
//! or a forward ("Re:", "Fwd:", ...) and the rest of its subject is the other's subject. Messages of
//! different accounts are never put together.

use std::collections::HashMap;

use super::MessageHeader;

const PREFIXES: [&str; 12] = ["re", "fwd", "fw", "aw", "antw", "wg", "tr", "sv", "vs", "rv", "res", "enc"];

/// Strips one answer/forward prefix ("Re:", "Fwd[2]:"), or None when there's none.
fn strip_prefix(s: &str) -> Option<&str> {
    for p in PREFIXES {
        // Compared in place: offsets in a lowercased copy needn't match the original (non-ASCII).
        if !s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)) {
            continue;
        }
        let mut rest = &s[p.len()..];
        // "[2]"
        if rest.starts_with('[') {
            if let Some(end) = rest.find(']') {
                if rest[1..end].chars().all(|c| c.is_ascii_digit()) && end > 1 {
                    rest = &rest[end + 1..];
                }
            }
        }
        let trimmed = rest.trim_start();
        if let Some(after) = trimmed.strip_prefix(':') {
            return Some(after.trim_start());
        }
    }
    None
}

/// [subject] without answer and forward prefixes, in lower case with single spaces.
pub fn base_subject(subject: &str) -> String {
    let mut s = subject.trim();
    while let Some(next) = strip_prefix(s) {
        s = next.trim();
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Whether [subject] starts with an answer or forward prefix.
pub fn is_answer(subject: &str) -> bool {
    strip_prefix(subject.trim()).is_some()
}

/// [items] grouped into conversations, in the order of their first message; inside one, the order of [items].
pub fn group(items: &[MessageHeader]) -> Vec<Vec<MessageHeader>> {
    let n = items.len();
    if n < 2 {
        return items.iter().map(|h| vec![h.clone()]).collect();
    }
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], i: usize) -> usize {
        let mut x = i;
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    fn union(p: &mut [usize], a: usize, b: usize) {
        let ra = find(p, a);
        let rb = find(p, b);
        // The smaller index stays the root, so a conversation is found by its first message.
        if ra < rb {
            p[rb] = ra;
        } else if rb < ra {
            p[ra] = rb;
        }
    }
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for (i, h) in items.iter().enumerate() {
        let own = h.message_id.as_deref().map(|s| s.trim().trim_start_matches('<').trim_end_matches('>').to_string()).filter(|s| !s.is_empty());
        for id in own.into_iter().chain(h.refs.iter().cloned()) {
            let key = format!("{}\n{}", h.account_id, id);
            match by_id.get(&key) {
                None => {
                    by_id.insert(key, i);
                }
                Some(&seen) => union(&mut parent, seen, i),
            }
        }
    }
    let mut by_subject: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, h) in items.iter().enumerate() {
        let base = base_subject(&h.subject);
        if base.chars().count() < 3 {
            continue;
        }
        by_subject.entry(format!("{}\n{}", h.account_id, base)).or_default().push(i);
    }
    for same in by_subject.values() {
        if same.len() < 2 {
            continue;
        }
        let Some(&first_answer) = same.iter().find(|&&i| is_answer(&items[i].subject)) else { continue };
        for &i in same {
            union(&mut parent, first_answer, i);
        }
    }
    let mut order: Vec<usize> = vec![];
    let mut groups: HashMap<usize, Vec<MessageHeader>> = HashMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        if !groups.contains_key(&r) {
            order.push(r);
        }
        groups.entry(r).or_default().push(items[i].clone());
    }
    order.into_iter().filter_map(|r| groups.remove(&r)).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn strip_prefix_non_ascii() {
        // A subject starting with a character whose lowercase is longer, or that lowercases to ASCII.
        assert_eq!(super::strip_prefix("\u{130}re: x"), None);
        assert_eq!(super::strip_prefix("\u{212A}re"), None);
        assert!(super::strip_prefix("RE: x").is_some());
    }

    use super::*;

    fn h(uid: u32, subject: &str, id: Option<&str>, refs: &[&str]) -> MessageHeader {
        MessageHeader {
            account_id: "a".into(),
            folder: "INBOX".into(),
            uid,
            from: None,
            to: vec![],
            subject: subject.into(),
            date: 0,
            seen: true,
            flagged: false,
            answered: false,
            has_attachments: false,
            size: -1,
            message_id: id.map(String::from),
            refs: refs.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn base() {
        assert_eq!(base_subject("Re: AW: Fwd[2]:  Hello   World"), "hello world");
        assert!(is_answer("RE: x"));
        assert!(!is_answer("Regarding: x"));
    }

    #[test]
    fn groups_by_refs_and_subject() {
        let items = vec![
            h(5, "Re: Plans", Some("c@x"), &["a@x"]),
            h(4, "Other", Some("z@x"), &[]),
            h(3, "Re: Plans", None, &[]),
            h(1, "Plans", Some("a@x"), &[]),
        ];
        let g = group(&items);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].iter().map(|x| x.uid).collect::<Vec<_>>(), vec![5, 3, 1]);
        assert_eq!(g[1][0].uid, 4);
    }
}
