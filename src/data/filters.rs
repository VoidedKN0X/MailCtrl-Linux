// SPDX-License-Identifier: GPL-3.0-only
//! Filters that the mail server applies to new mail, as rules you pick from choices. They're kept on the server as
//! one Sieve script (RFC 5228) that also holds the rules themselves, in a comment, so every phone sees the same.

use serde::{Deserialize, Serialize};

/// The script MailCtrl keeps its rules in.
pub const SCRIPT: &str = "MailCtrl";
const MARK: &str = "# MailCtrl-rules: ";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Field {
    #[default]
    From,
    /// To or Cc.
    To,
    Subject,
    /// The mailing list's name for itself (List-Id).
    List,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    #[default]
    Contains,
    Is,
    Not,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct When {
    pub field: Field,
    pub op: Op,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub on: bool,
    /// One condition is enough.
    pub any: bool,
    pub when: Vec<When>,
    /// The folder to move it to (its name as people read it, with the folders above it); empty: it stays in the Inbox.
    pub folder: String,
    pub seen: bool,
    pub flagged: bool,
    /// Another address that gets it too.
    pub forward: String,
    /// The rules after this one don't look at the message any more.
    pub stop: bool,
}

impl Default for Rule {
    fn default() -> Self {
        Rule { on: true, any: false, when: vec![When::default()], folder: String::new(), seen: false, flagged: false, forward: String::new(), stop: true }
    }
}

/// An answer sent to whoever writes while you're away (once a week to each).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Away {
    pub on: bool,
    pub subject: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub rules: Vec<Rule>,
    pub away: Away,
    /// Another script of yours that was in use: it still is, after these rules.
    pub also: String,
    /// Your addresses (the server only answers mail that's really to you).
    pub mine: Vec<String>,
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\0', ""))
}

fn list(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| quote(s)).collect::<Vec<_>>().join(", "))
}

impl When {
    fn test(&self) -> String {
        let q = quote(self.text.trim());
        // An address is compared as such, or with the name in front of it when it only has to contain the text.
        let (test, on) = match (self.field, self.op) {
            (Field::From, Op::Is) => ("address", "\"from\""),
            (Field::To, Op::Is) => ("address", "[\"to\", \"cc\"]"),
            (Field::From, _) => ("header", "\"from\""),
            (Field::To, _) => ("header", "[\"to\", \"cc\"]"),
            (Field::Subject, _) => ("header", "\"subject\""),
            (Field::List, _) => ("header", "\"list-id\""),
        };
        match self.op {
            Op::Contains => format!("{test} :contains {on} {q}"),
            Op::Is => format!("{test} :is {on} {q}"),
            Op::Not => format!("not {test} :contains {on} {q}"),
        }
    }
}

impl Rule {
    /// Something to look for, and something to do.
    pub fn complete(&self) -> bool {
        self.when.iter().any(|w| !w.text.trim().is_empty()) && (!self.folder.is_empty() || self.seen || self.flagged || !self.forward.trim().is_empty())
    }

    fn write(&self, out: &mut String) {
        let tests: Vec<String> = self.when.iter().filter(|w| !w.text.trim().is_empty()).map(When::test).collect();
        out.push_str(&format!("if {} (\r\n    {}\r\n) {{\r\n", if self.any { "anyof" } else { "allof" }, tests.join(",\r\n    ")));
        if self.seen {
            out.push_str("    addflag \"\\\\Seen\";\r\n");
        }
        if self.flagged {
            out.push_str("    addflag \"\\\\Flagged\";\r\n");
        }
        if !self.forward.trim().is_empty() {
            out.push_str(&format!("    redirect {};\r\n", quote(self.forward.trim())));
        }
        if !self.folder.is_empty() {
            out.push_str(&format!("    fileinto {};\r\n", quote(&self.folder)));
        } else if !self.forward.trim().is_empty() {
            // Forwarding alone would take it out of the Inbox.
            out.push_str("    keep;\r\n");
        }
        if self.stop {
            out.push_str("    stop;\r\n");
        }
        out.push_str("}\r\n");
    }
}

impl Filters {
    fn active(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().filter(|r| r.on && r.complete())
    }

    /// The extensions the script asks the server for.
    pub fn needs(&self) -> Vec<&'static str> {
        let mut v = vec![];
        if self.active().any(|r| !r.folder.is_empty()) {
            v.push("fileinto");
        }
        if self.active().any(|r| r.seen || r.flagged) {
            v.push("imap4flags");
        }
        if self.away_on() {
            v.push("vacation");
        }
        if !self.also.is_empty() {
            v.push("include");
        }
        v
    }

    fn away_on(&self) -> bool {
        self.away.on && !self.away.text.trim().is_empty()
    }

    /// The script, with the rules in it.
    pub fn script(&self) -> String {
        let mut out = String::from("# Made by MailCtrl. Change these rules there: a change in this text is overwritten.\r\n");
        out.push_str(&format!("{MARK}{}\r\n", serde_json::to_string(self).unwrap_or_default()));
        let needs = self.needs();
        if !needs.is_empty() {
            out.push_str(&format!("require {};\r\n", list(&needs.iter().map(|s| s.to_string()).collect::<Vec<_>>())));
        }
        if self.away_on() {
            let subject = if self.away.subject.trim().is_empty() { String::new() } else { format!(" :subject {}", quote(self.away.subject.trim())) };
            let mine = if self.mine.is_empty() { String::new() } else { format!(" :addresses {}", list(&self.mine)) };
            out.push_str(&format!("vacation :days 7{mine}{subject} {};\r\n", quote(&self.away.text.trim().replace("\r\n", "\n").replace('\n', "\r\n"))));
        }
        for r in self.active() {
            r.write(&mut out);
        }
        if !self.also.is_empty() {
            out.push_str(&format!("include :personal {};\r\n", quote(&self.also)));
        }
        out
    }

    /// The rules in a script. None: not one of MailCtrl's, or changed elsewhere since (then it's shown as text, so
    /// nothing of it is lost).
    pub fn read(script: &str) -> Option<Filters> {
        let v: Filters = serde_json::from_str(script.lines().find_map(|l| l.strip_prefix(MARK))?.trim()).ok()?;
        let same = |a: &str, b: &str| a.lines().map(str::trim_end).filter(|l| !l.is_empty() && !l.starts_with(MARK)).eq(b.lines().map(str::trim_end).filter(|l| !l.is_empty() && !l.starts_with(MARK)));
        same(&v.script(), script).then_some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_and_back() {
        let v = Filters {
            rules: vec![
                Rule { when: vec![When { field: Field::From, op: Op::Contains, text: "say \"hi\" \\ Größe".into() }], folder: "Lists/日本語".into(), seen: true, ..Default::default() },
                Rule { on: false, folder: "Off".into(), when: vec![When { text: "x".into(), ..Default::default() }], ..Default::default() },
                Rule { any: true, stop: false, flagged: true, forward: "bob@example.org".into(), when: vec![When { field: Field::Subject, op: Op::Not, text: "a".into() }, When { field: Field::To, op: Op::Is, text: "alice@example.org".into() }, When::default()], ..Default::default() },
                Rule::default(),
            ],
            away: Away { on: true, subject: "Away".into(), text: "Back on Monday.\n.\n\"Alice\"".into() },
            also: "old".into(),
            mine: vec!["alice@example.org".into()],
        };
        let s = v.script();
        assert_eq!(Filters::read(&s).as_ref(), Some(&v));
        // As a server may give it back.
        assert_eq!(Filters::read(&s.replace("\r\n", "\n")).as_ref(), Some(&v));
        assert!(s.contains("require [\"fileinto\", \"imap4flags\", \"vacation\", \"include\"];"));
        assert!(s.contains("header :contains \"from\" \"say \\\"hi\\\" \\\\ Größe\""), "{s}");
        assert!(!s.contains("fileinto \"Off\"") && s.matches("if ").count() == 2);
        // Changed by hand: not ours to overwrite.
        assert!(Filters::read(&s.replace("fileinto \"Lists", "fileinto \"Other")).is_none());
        assert!(Filters::read("keep;").is_none());
        // Nothing to do: a script that does nothing.
        assert_eq!(Filters::default().script().lines().count(), 2);
    }

    /// Nothing typed in a rule can end up as a command.
    #[test]
    fn text_stays_text() {
        let evil = "x\"; discard; #\r\ndiscard;\n/* \\";
        let v = Filters { rules: vec![Rule { when: vec![When { text: evil.into(), ..Default::default() }], folder: evil.into(), forward: "a@b\"; discard; \"".into(), ..Default::default() }], away: Away { on: true, subject: evil.into(), text: evil.into() }, also: evil.into(), mine: vec![evil.into()] };
        let s = v.script();
        // Taken apart as a server does: outside strings and comments there's no such word.
        let (mut code, mut it, mut inside) = (String::new(), s.chars().peekable(), false);
        while let Some(c) = it.next() {
            match c {
                '\\' if inside => {
                    it.next();
                }
                '"' => inside = !inside,
                '#' if !inside => while it.next().is_some_and(|c| c != '\n') {},
                c if !inside => code.push(c),
                _ => {}
            }
        }
        assert!(!inside && !code.contains("discard"), "{code}");
        assert_eq!(Filters::read(&s), Some(v));
    }
}
