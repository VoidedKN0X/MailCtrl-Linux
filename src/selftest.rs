// SPDX-License-Identifier: GPL-3.0-only
//! Protocol self-test against a throwaway local test server (only built with --features selftest).
//! MAILCTRL_SELFTEST=1 mailctrl  — expects IMAP 127.0.0.1:1143/1993 and SMTP 1025/1465 with test accounts.

use std::time::Duration;

use crate::mail::imap::{Imap, uid_set};
use crate::mail::smtp::Smtp;
use crate::mail::{Address, MailError, OutgoingMessage, Security, ServerConfig, mime};

fn cfg(port: u16, sec: Security, user: &str) -> ServerConfig {
    ServerConfig { host: "127.0.0.1".into(), port, security: sec, username: user.into() }
}

macro_rules! check {
    ($name:expr, $e:expr) => {
        match $e {
            Ok(v) => {
                println!("ok   {}", $name);
                v
            }
            Err(e) => {
                println!("FAIL {}: {:?}", $name, e);
                return;
            }
        }
    };
}

pub async fn run() {
    let u1 = "test1@example.org";
    let u2 = "test2@example.org";
    let p1 = "test-pass-1";
    // Wrong password.
    match Imap::connect(&cfg(1143, Security::None, u1), &[], "nope", Duration::from_secs(10)).await {
        Err(MailError::Auth(m) | MailError::Refused(m)) => println!("ok   wrong password refused: {}", m.lines().next().unwrap_or("")),
        other => println!("FAIL wrong password: {:?}", other.map(|_| ())),
    }
    // TLS with a self-signed certificate: refused, then trusted by fingerprint.
    let fp = match Imap::connect(&cfg(1993, Security::Ssl, u1), &[], p1, Duration::from_secs(10)).await {
        Err(MailError::Untrusted(c)) => {
            println!("ok   untrusted certificate reported: {} {}", c.subject, crate::mail::net::pretty(&c.fingerprint));
            c.fingerprint
        }
        other => {
            println!("FAIL untrusted: {:?}", other.map(|_| ()));
            return;
        }
    };
    let mut tls = check!("TLS with trusted fingerprint", Imap::connect(&cfg(1993, Security::Ssl, u1), &[fp.clone()], p1, Duration::from_secs(10)).await);
    tls.logout().await;
    let mut imap = check!("plain sign-in", Imap::connect(&cfg(1143, Security::None, u1), &[], p1, Duration::from_secs(10)).await);
    println!("     caps: {:?} compressed={}", imap.caps.iter().take(12).collect::<Vec<_>>(), imap.compressed);
    let list = check!("LIST", imap.list().await);
    println!("     folders: {:?}", list.iter().map(|l| (&l.name, &l.attributes)).collect::<Vec<_>>());
    // A message with an attachment and an HTML part, appended to the inbox.
    let out = OutgoingMessage {
        to: vec![Address::new("Test Two", u2)],
        subject: "Grüße – selftest".into(),
        body: "Hello from the self-test.\nSecond line with ümlauts.".into(),
        attachments: vec![crate::mail::OutgoingAttachment { name: "notes ä.txt".into(), mime_type: "text/plain".into(), bytes: b"attachment body".to_vec() }],
        ..Default::default()
    };
    let raw = check!("build", mime::build(&Address::new("Test One", u1), &out).map_err(|e| e.0));
    check!("APPEND", imap.append("INBOX", "", &raw).await);
    let sel = check!("SELECT", imap.select("INBOX", true).await.map(|s| s.clone()));
    println!("     exists={} validity={}", sel.exists, sel.uid_validity);
    let got = check!("FETCH list items", imap.fetch(&format!("1:{}", sel.exists), crate::mail::client::LIST_ITEMS).await);
    let last = got.last().unwrap().clone();
    let uid = last.uid.unwrap();
    let hf = mime::header_fields(last.header.as_deref().unwrap_or(b""));
    println!("     uid={} subject={:?} from={:?} attach={}", uid, hf.subject, hf.from, last.structure.as_ref().is_some_and(mime::structure_has_attachments));
    let whole = check!("FETCH BODY[]", imap.uid_fetch(&uid.to_string(), "UID FLAGS BODY.PEEK[]").await);
    let w = whole.into_iter().find_map(|f| f.whole).unwrap_or_default();
    let h0 = crate::mail::MessageHeader { account_id: "t".into(), folder: "INBOX".into(), uid, from: None, to: vec![], subject: String::new(), date: 0, seen: false, flagged: false, answered: false, has_attachments: false, size: -1, message_id: None, refs: vec![] };
    let body = mime::body_from_raw(h0, &w);
    println!("     text={:?} attachments={:?}", body.text.as_deref().map(|t| t.lines().next().unwrap_or("")), body.attachments.iter().map(|a| (&a.name, &a.path, a.size)).collect::<Vec<_>>());
    let part = mime::part_bytes(&w, &body.attachments[0].path).unwrap_or_default();
    println!("     attachment bytes: {:?}", String::from_utf8_lossy(&part));
    check!("STORE flagged", imap.uid_store(&uid.to_string(), "\\Flagged", true).await);
    let s = check!("SEARCH", imap.uid_search_text(&[("SUBJECT", "Grüße"), ("FROM", "Grüße"), ("TO", "Grüße"), ("BODY", "Grüße")]).await);
    println!("     search found {:?}", s);
    // Big-message path: fetch a part by its section.
    let sec = check!("FETCH section 2", imap.uid_fetch(&uid.to_string(), "UID BODY.PEEK[2]").await);
    let d = sec.into_iter().next().and_then(|f| f.sections.into_iter().next()).map(|s| (s.0, s.1.len()));
    println!("     section: {:?}", d);
    check!("MOVE to Archive", imap.uid_move(&[uid], "Archive").await);
    // IDLE: start, stop.
    let tag = check!("IDLE start", imap.idle_start().await);
    check!("IDLE done", imap.idle_done(&tag).await);
    imap.logout().await;
    // SMTP: plain and TLS (trusted by fingerprint).
    let mut smtp = check!("SMTP sign-in", Smtp::connect(&cfg(1025, Security::None, u1), &[], p1).await);
    check!("SMTP send", smtp.send(u1, &[u2.to_string()], &mime::without_bcc(&raw)).await);
    smtp.quit().await;
    match Smtp::connect(&cfg(1465, Security::Ssl, u1), &[], p1).await {
        Err(MailError::Untrusted(_)) => println!("ok   SMTP TLS untrusted reported"),
        other => println!("FAIL SMTP untrusted: {:?}", other.map(|_| ())),
    }
    let s2 = check!("SMTP TLS trusted", Smtp::connect(&cfg(1465, Security::Ssl, u1), &[fp], p1).await);
    s2.quit().await;
    let mut i2 = check!("sign-in test2", Imap::connect(&cfg(1143, Security::None, u2), &[], "test-pass-2", Duration::from_secs(10)).await);
    let e = check!("test2 inbox", i2.select("INBOX", false).await.map(|s| s.exists));
    println!("     test2 inbox has {e}");
    i2.logout().await;
    println!("done");
}
