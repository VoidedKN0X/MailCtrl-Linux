// SPDX-License-Identifier: GPL-3.0-only
//! MailCtrl's own mail code against a real IMAP and SMTP server with throwaway accounts. Ignored by
//! default: `scripts/server-tests.sh` runs them with an own HOME and without a session bus. The server
//! comes from the environment:
//!   MAILCTRL_SRV_HOST (an address in the certificate), MAILCTRL_SRV_OTHER (a name of the same server that
//!   isn't in it), MAILCTRL_SRV_IMAPS, _IMAP, _SMTPS, _SMTP (ports), MAILCTRL_SRV_CERT (its certificate),
//!   MAILCTRL_SRV_A and _B ("address:password", their mail is deleted).
//! The certificate is trusted the two ways a user can: by its fingerprint, or by the system's list of
//! authorities (OpenSSL's own SSL_CERT_FILE, for that one test).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::copy_bidirectional;

use super::client;
use super::imap::Imap;
use super::smtp::Smtp;
use super::*;
use crate::data::accounts::{self, Account};
use crate::data::{cache, secret};

static ONE: Mutex<()> = Mutex::new(());

fn env(k: &str) -> String {
    std::env::var(format!("MAILCTRL_SRV_{k}")).unwrap_or_else(|_| panic!("MAILCTRL_SRV_{k} isn't set"))
}
fn port(k: &str) -> u16 {
    env(k).parse().expect("a port")
}
fn user(k: &str) -> (String, String) {
    let v = env(k);
    let (a, b) = v.split_once(':').expect("address:password");
    (a.into(), b.into())
}
fn cfg(p: &str, security: Security, who: &str) -> ServerConfig {
    ServerConfig { host: env("HOST"), port: port(p), security, username: user(who).0 }
}
fn fingerprint() -> String {
    net::fingerprint(&openssl::x509::X509::from_pem(&std::fs::read(env("CERT")).unwrap()).unwrap())
}

/// One test at a time (they share two mailboxes), never with a real home folder or a session bus.
fn run<F: Future<Output = ()>>(f: F) {
    // After a failed test the server may still count its connections.
    let _one = ONE.lock().unwrap_or_else(|e| {
        client::close_all();
        std::thread::sleep(Duration::from_secs(1));
        e.into_inner()
    });
    for d in [crate::data::config_dir(), crate::data::data_dir()] {
        assert!(d.to_string_lossy().contains("mailctrl-server-tests"), "run this through scripts/server-tests.sh, not with {}", d.display());
    }
    assert!(std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|v| v.contains("nonexistent")));
    secret::test_data_key();
    crate::rt::rt().block_on(async {
        f.await;
        for a in accounts::all() {
            client::close(&a.id);
            accounts::remove(&a.id);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
}

fn account(who: &str) -> Account {
    let (email, pw) = user(who);
    let a = Account {
        email: email.clone(),
        sender_name: "Zoë Müller, 山".into(),
        imap: cfg("IMAPS", Security::Ssl, who),
        smtp: cfg("SMTPS", Security::Ssl, who),
        trusted_certs: vec![fingerprint()],
        ..Default::default()
    };
    accounts::test_password(&a.id, &pw);
    accounts::put(a.clone());
    a
}

/// Another mail program on the same account: a connection of its own.
async fn other(who: &str) -> Imap {
    Imap::connect(&cfg("IMAPS", Security::Ssl, who), &[fingerprint()], &user(who).1, Duration::from_secs(20)).await.unwrap()
}

/// Every folder but the standard ones goes, and every message.
async fn wipe(who: &str) -> Imap {
    let mut i = other(who).await;
    let mut l = i.list().await.unwrap();
    l.sort_by_key(|e| std::cmp::Reverse(e.name.len()));
    for e in l {
        if ["INBOX", "Drafts", "Sent", "Trash", "Junk", "Archive"].contains(&e.name.as_str()) {
            if i.select(&e.name, true).await.unwrap().exists > 0 {
                i.command("STORE 1:* +FLAGS.SILENT (\\Deleted)").await.unwrap();
                i.command("EXPUNGE").await.unwrap();
            }
        } else {
            i.unselect().await;
            let _ = i.command(&format!("DELETE {}", imap::quote(&e.name))).await;
        }
    }
    i.unselect().await;
    i
}

fn note(n: u32, subject: &str) -> Vec<u8> {
    format!("From: Bob <bob@example.org>\r\nTo: alice@example.org\r\nSubject: {subject}\r\nDate: Tue, 01 Dec 2026 10:{:02}:{:02} +0100\r\nMessage-ID: <n{n}@example.org>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nText of number {n}.\r\n", n / 60 % 60, n % 60).into_bytes()
}

async fn fill(i: &mut Imap, folder: &str, from: u32, n: u32) {
    for k in from..from + n {
        i.append(folder, "", &note(k, &format!("Message {k}"))).await.unwrap();
    }
}

async fn eventually(what: &str, mut f: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !f().await {
        assert!(t.elapsed() < Duration::from_secs(12), "didn't happen in 12 s: {what}");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

fn subjects(a: &Account, folder: &str) -> Vec<String> {
    cache::messages(&a.id, folder).into_iter().map(|h| h.subject).collect()
}

// ------------------------------------------------------------------ 1. signing in

#[test]
#[ignore]
fn sign_in() {
    run(async {
        let fp = [fingerprint()];
        let pw = user("A").1;
        let t = Duration::from_secs(20);
        for (p, s) in [("IMAPS", Security::Ssl), ("IMAP", Security::StartTls)] {
            let c = cfg(p, s, "A");
            let mut i = Imap::connect(&c, &fp, &pw, t).await.unwrap();
            assert!(i.encrypted && i.has("IDLE"), "{:?}", i.caps);
            i.logout().await;
            assert!(matches!(Imap::connect(&c, &fp, "wrong", t).await, Err(MailError::Auth(_))), "wrong password, {p}");
            match Imap::connect(&c, &[], &pw, t).await {
                Err(MailError::Untrusted(u)) => assert_eq!(u.fingerprint, fp[0]),
                r => panic!("untrusted certificate, {p}: {:?}", r.err()),
            }
        }
        for (p, s) in [("SMTPS", Security::Ssl), ("SMTP", Security::StartTls)] {
            let c = cfg(p, s, "A");
            Smtp::connect(&c, &fp, &pw).await.unwrap().quit().await;
            assert!(matches!(Smtp::connect(&c, &fp, "wrong").await, Err(MailError::Auth(_))), "wrong password, {p}");
            assert!(matches!(Smtp::connect(&c, &[], &pw).await, Err(MailError::Untrusted(_))), "untrusted certificate, {p}");
        }
        // The wrong kind of encryption for the port says so, and never signs in unencrypted.
        assert!(matches!(Imap::connect(&cfg("IMAP", Security::Ssl, "A"), &fp, &pw, t).await, Err(MailError::Net { .. })));
        // Adding an account: both servers, and the special folders.
        let a = account("A");
        let found = client::test(&a, &pw).await.unwrap();
        assert_eq!([found.sent_folder, found.drafts_folder, found.trash_folder, found.junk_folder, found.archive_folder].map(|x| x.unwrap()), ["Sent", "Drafts", "Trash", "Junk", "Archive"]);
        assert!(matches!(client::test(&a, "wrong").await, Err(MailError::Auth(_))));
    });
}

/// Run alone: SSL_CERT_FILE holds for the whole process.
#[test]
#[ignore]
fn host_name() {
    run(async {
        // SAFETY: nothing else runs yet that reads the environment.
        unsafe { std::env::set_var("SSL_CERT_FILE", env("CERT")) };
        let pw = user("A").1;
        let t = Duration::from_secs(20);
        for (p, s) in [("IMAPS", Security::Ssl), ("IMAP", Security::StartTls)] {
            let mut c = cfg(p, s, "A");
            Imap::connect(&c, &[], &pw, t).await.expect("trusted by the system, right name").logout().await;
            c.host = env("OTHER");
            assert!(matches!(Imap::connect(&c, &[], &pw, t).await, Err(MailError::Untrusted(_))), "wrong name, {p}");
        }
        for (p, s) in [("SMTPS", Security::Ssl), ("SMTP", Security::StartTls)] {
            let mut c = cfg(p, s, "A");
            Smtp::connect(&c, &[], &pw).await.expect("trusted by the system, right name").quit().await;
            c.host = env("OTHER");
            assert!(matches!(Smtp::connect(&c, &[], &pw).await, Err(MailError::Untrusted(_))), "wrong name, {p}");
        }
        unsafe { std::env::remove_var("SSL_CERT_FILE") };
    });
}

// ------------------------------------------------------------------ 2. folders

#[test]
#[ignore]
fn folders() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        // "Reçus/2026/Größe", "日本語", and characters that need quoting.
        for n in ["Re&AOc-us", "Re&AOc-us/2026", "Re&AOc-us/2026/Gr&APYA3w-e", "&ZeVnLIqe-", "R&-D", "with space", "a \\\"quote\\\"", "back\\\\slash"] {
            o.command(&format!("CREATE \"{n}\"")).await.unwrap_or_else(|e| panic!("{n}: {e}"));
        }
        fill(&mut o, "Re&AOc-us/2026/Gr&APYA3w-e", 1, 3).await;
        let l = crate::actions::refresh_folders(&a.id).await.unwrap();
        let roles: Vec<_> = l.iter().take(6).map(|f| (f.name.as_str(), f.role)).collect();
        assert_eq!(roles, [("Inbox", FolderRole::Inbox), ("Drafts", FolderRole::Drafts), ("Sent", FolderRole::Sent), ("Archive", FolderRole::Archive), ("Junk", FolderRole::Junk), ("Trash", FolderRole::Trash)]);
        let by = |n: &str| l.iter().find(|f| f.name == n).unwrap_or_else(|| panic!("no {n:?} in {:?}", l.iter().map(|f| (&f.name, &f.full_name)).collect::<Vec<_>>())).clone();
        for n in ["Reçus", "2026", "日本語", "R&D", "with space", "a \"quote\"", "back\\slash"] {
            by(n);
        }
        let deep = by("Größe");
        assert_eq!((deep.depth, deep.total, deep.unread, deep.selectable), (2, 3, 3, true));
        // Every folder opens under the name MailCtrl keeps for it, and mail can be moved into it.
        for f in &l {
            crate::actions::refresh(&a.id, &f.full_name).await.unwrap_or_else(|e| panic!("{}: {e}", f.full_name));
        }
        let first = cache::messages(&a.id, &deep.full_name).remove(0);
        for n in ["a \"quote\"", "back\\slash", "日本語"] {
            let h = cache::messages(&a.id, &deep.full_name).into_iter().next().unwrap_or(first.clone());
            crate::actions::move_to(vec![h], by(n).full_name).await.unwrap_or_else(|e| panic!("into {n}: {e}"));
        }
        // Renamed and deleted by another program.
        o.command("RENAME \"&ZeVnLIqe-\" \"Caf&AOk-\"").await.unwrap();
        o.command("DELETE \"R&-D\"").await.unwrap();
        let l = crate::actions::refresh_folders(&a.id).await.unwrap();
        assert!(l.iter().any(|f| f.name == "Café" && f.total == 1) && !l.iter().any(|f| f.name == "R&D" || f.name == "日本語"));
        assert!(crate::actions::refresh(&a.id, "R&-D").await.is_err(), "a deleted folder says so");
        crate::actions::refresh(&a.id, "Caf&AOk-").await.unwrap();
        wipe("A").await;
    });
}

// ------------------------------------------------------------------ 3. messages

#[test]
#[ignore]
fn sync_follows_another_program() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        crate::actions::refresh_folders(&a.id).await.unwrap();
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert!(subjects(&a, INBOX).is_empty());
        // Into an empty inbox that MailCtrl still has open.
        fill(&mut o, INBOX, 1, 1).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert_eq!(subjects(&a, INBOX), ["Message 1"], "new mail in an empty inbox");
        fill(&mut o, INBOX, 2, 5).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert_eq!(subjects(&a, INBOX), ["Message 6", "Message 5", "Message 4", "Message 3", "Message 2", "Message 1"]);
        // Read, flagged, deleted and moved elsewhere.
        o.select(INBOX, true).await.unwrap();
        o.command("STORE 6 +FLAGS (\\Seen \\Flagged)").await.unwrap();
        o.command("STORE 2 +FLAGS (\\Deleted)").await.unwrap();
        o.command("EXPUNGE").await.unwrap();
        o.command("MOVE 1 Archive").await.unwrap();
        fill(&mut o, INBOX, 7, 1).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let now = cache::messages(&a.id, INBOX);
        assert_eq!(subjects(&a, INBOX), ["Message 7", "Message 6", "Message 5", "Message 4", "Message 3"]);
        assert!(now[1].seen && now[1].flagged && !now[0].seen && !now[2].seen);
        // What MailCtrl changes, the other program sees.
        crate::actions::set_seen(vec![now[2].clone(), now[4].clone()], true).await.unwrap();
        crate::actions::set_flagged(vec![now[1].clone()], false).await.unwrap();
        crate::actions::archive(vec![now[3].clone()]).await.unwrap();
        crate::actions::delete(vec![now[0].clone()]).await.unwrap();
        o.command("NOOP").await.unwrap();
        assert_eq!(o.uid_search("SEEN").await.unwrap(), [now[4].uid, now[2].uid, now[1].uid]);
        assert!(o.uid_search("FLAGGED").await.unwrap().is_empty());
        assert_eq!(o.status("Archive").await.unwrap().0, 2);
        assert_eq!(o.status("Trash").await.unwrap().0, 1);
        // Deleting in Trash is for good; junk; emptying.
        crate::actions::refresh(&a.id, "Trash").await.unwrap();
        crate::actions::delete(cache::messages(&a.id, "Trash")).await.unwrap();
        assert_eq!(o.status("Trash").await.unwrap().0, 0);
        crate::actions::junk(vec![now[1].clone()]).await.unwrap();
        assert_eq!(o.status("Junk").await.unwrap().0, 1);
        crate::actions::empty_folder(&a.id, "Junk").await.unwrap();
        assert_eq!(o.status("Junk").await.unwrap().0, 0);
        crate::actions::mark_all_read(&a.id, INBOX).await.unwrap();
        o.command("NOOP").await.unwrap();
        assert!(o.uid_search("UNSEEN").await.unwrap().is_empty());
        // Everything deleted elsewhere: the list is empty, and fills again.
        o.command("STORE 1:* +FLAGS (\\Deleted)").await.unwrap();
        o.command("EXPUNGE").await.unwrap();
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert!(subjects(&a, INBOX).is_empty());
        fill(&mut o, INBOX, 20, 2).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert_eq!(subjects(&a, INBOX), ["Message 21", "Message 20"], "after everything was deleted elsewhere");
    });
}

#[test]
#[ignore]
fn renumbered_folder() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 1, 4).await;
        crate::actions::refresh(&a.id, "Work").await.unwrap();
        crate::mail::store::set_enabled(true);
        let h = cache::messages(&a.id, "Work").pop().unwrap();
        assert!(client::open(&a.id, "Work", h.uid, false, Some(h.clone())).await.unwrap().text.unwrap().contains("number 1."));
        // Deleted and made again with other mail: the same message numbers, a new UIDVALIDITY.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        o.command("DELETE Work").await.unwrap();
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 100, 3).await;
        crate::actions::refresh(&a.id, "Work").await.unwrap();
        assert_eq!(subjects(&a, "Work"), ["Message 102", "Message 101", "Message 100"]);
        let h2 = cache::messages(&a.id, "Work").pop().unwrap();
        assert_eq!(h2.uid, h.uid);
        let text = client::open(&a.id, "Work", h2.uid, false, Some(h2.clone())).await.unwrap().text.unwrap();
        assert!(text.contains("number 100."), "the old message's copy was shown: {text}");
        crate::mail::store::set_enabled(false);
        wipe("A").await;
    });
}

#[test]
#[ignore]
fn search_and_open() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        fill(&mut o, INBOX, 1, 3).await;
        let html = "From: =?UTF-8?Q?J=C3=B6rg?= <bob@example.org>\r\nTo: alice@example.org\r\nSubject: =?UTF-8?B?R3LDvMOfZSBhdXMgS8O2bG4=?=\r\nDate: Tue, 01 Dec 2026 11:00:00 +0100\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n--m\r\nContent-Type: multipart/alternative; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nSch=F6ne Gr=FC=DFe\r\n--b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Schöne <b>Grüße</b></p>\r\n--b--\r\n--m\r\nContent-Type: application/pdf; name=\"=?UTF-8?Q?Pl=C3=A4ne.pdf?=\"\r\nContent-Disposition: attachment; filename*=UTF-8''Pl%C3%A4ne.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--m--\r\n";
        o.append(INBOX, "", html.as_bytes()).await.unwrap();
        for (q, n) in [("Message", 3), ("number 2", 1), ("Grüße", 1), ("köln", 1), ("Jörg", 1), ("say \"hi\"", 0), ("back\\slash", 0), ("nothing here", 0)] {
            let r = client::search(&a.id, INBOX, q, 50).await.unwrap_or_else(|e| panic!("{q}: {e}"));
            assert_eq!(r.len(), n, "{q}");
        }
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let h = cache::messages(&a.id, INBOX).remove(0);
        assert_eq!((h.subject.as_str(), h.has_attachments, h.from.as_ref().unwrap().name.as_str()), ("Grüße aus Köln", true, "Jörg"));
        let b = client::open(&a.id, INBOX, h.uid, true, Some(h.clone())).await.unwrap();
        assert!(b.text.as_deref().unwrap().contains("Schöne Grüße") && b.html.as_deref().unwrap().contains("<b>Grüße</b>"));
        assert_eq!((b.attachments.len(), b.attachments[0].name.as_str()), (1, "Pläne.pdf"));
        assert_eq!(client::attachment_bytes(&a.id, INBOX, h.uid, &b.attachments[0]).await.unwrap(), b"%PDF-1.4\n");
        o.select(INBOX, false).await.unwrap();
        eventually("marked read on the server", async || {
            o.command("NOOP").await.unwrap();
            o.uid_search("SEEN").await.unwrap() == [h.uid]
        })
        .await;
        // A message bigger than what is fetched whole: part by part.
        let big: String = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789ab\r\n".repeat(20_000);
        let raw = format!("From: bob@example.org\r\nTo: alice@example.org\r\nSubject: Big\r\nDate: Tue, 01 Dec 2026 12:00:00 +0100\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n--m\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSee the file\r\n--m\r\nContent-Type: text/plain; name=\"log.txt\"\r\nContent-Disposition: attachment; filename=\"log.txt\"\r\n\r\n{big}--m--\r\n");
        o.append(INBOX, "", raw.as_bytes()).await.unwrap();
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let h = cache::messages(&a.id, INBOX).remove(0);
        assert!(h.size > client::WHOLE_MAX);
        let b = client::open(&a.id, INBOX, h.uid, false, Some(h.clone())).await.unwrap();
        assert_eq!(b.text.as_deref().map(str::trim), Some("See the file"));
        let got = client::attachment_bytes(&a.id, INBOX, h.uid, &b.attachments[0]).await.unwrap();
        assert!(got.len() >= big.len() - 2 && got.starts_with(b"0123456789"), "{} of {}", got.len(), big.len());
        // Gone in the meantime.
        fill(&mut o, INBOX, 50, 1).await;
        o.select(INBOX, true).await.unwrap();
        o.command("STORE * +FLAGS (\\Deleted)").await.unwrap();
        o.command("EXPUNGE").await.unwrap();
        assert_eq!(client::open(&a.id, INBOX, h.uid + 1, false, None).await.err(), Some(MailError::gone()));
        wipe("A").await;
    });
}

#[test]
#[ignore]
fn five_thousand() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        o.command("CREATE Big").await.unwrap();
        fill(&mut o, "Big", 1, 5000).await;
        let t = Instant::now();
        crate::actions::refresh(&a.id, "Big").await.unwrap();
        println!("first list {:?}", t.elapsed());
        assert_eq!(subjects(&a, "Big").len(), 50);
        assert_eq!(subjects(&a, "Big")[0], "Message 5000");
        let t = Instant::now();
        let mut n = 1;
        while crate::actions::load_more(&a.id, "Big").await.unwrap() {
            n += 1;
        }
        println!("{n} times more, all 5000: {:?}", t.elapsed());
        let all = cache::messages(&a.id, "Big");
        assert_eq!(all.len(), 5000);
        assert!(all.windows(2).all(|w| w[0].uid > w[1].uid) && all[4999].subject == "Message 1");
        // Another program reads one and removes three (one far below the part that is compared).
        o.select("Big", true).await.unwrap();
        o.command("STORE 4990 +FLAGS (\\Seen)").await.unwrap();
        o.command("STORE 10,4999 +FLAGS (\\Deleted)").await.unwrap();
        o.command("EXPUNGE").await.unwrap();
        let t = Instant::now();
        crate::actions::refresh(&a.id, "Big").await.unwrap();
        println!("refresh {:?}", t.elapsed());
        assert_eq!(cache::messages(&a.id, "Big").len(), 4998);
        assert!(cache::messages(&a.id, "Big").iter().any(|h| h.subject == "Message 4990" && h.seen));
        let t = Instant::now();
        assert_eq!(client::search(&a.id, "Big", "Message 4321", 50).await.unwrap().len(), 1);
        println!("search {:?}", t.elapsed());
        // More new mail at once than is fetched as an addition: the list starts over.
        fill(&mut o, "Big", 6001, 320).await;
        crate::actions::refresh(&a.id, "Big").await.unwrap();
        assert_eq!(subjects(&a, "Big")[0], "Message 6320");
        // Moving many at once.
        let some: Vec<MessageHeader> = cache::messages(&a.id, "Big").into_iter().step_by(2).collect();
        let n = some.len() as u32;
        crate::actions::move_to(some, "Archive".into()).await.unwrap();
        assert_eq!(o.status("Archive").await.unwrap().0, n);
        wipe("A").await;
    });
}

// ------------------------------------------------------------------ waiting for mail

/// Passes connections on to the server until it's told to cut them.
struct Relay {
    port: u16,
    seen: Arc<AtomicU32>,
    conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Relay {
    async fn new(to: u16) -> Relay {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let r = Relay { port: l.local_addr().unwrap().port(), seen: Default::default(), conns: Default::default() };
        let (seen, conns, host) = (r.seen.clone(), r.conns.clone(), env("HOST"));
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                seen.fetch_add(1, Ordering::SeqCst);
                let host = host.clone();
                conns.lock().unwrap().push(tokio::spawn(async move {
                    if let Ok(mut s) = tokio::net::TcpStream::connect((host, to)).await {
                        let _ = copy_bidirectional(&mut c, &mut s).await;
                    }
                }));
            }
        });
        r
    }
    fn cut(&self) {
        self.conns.lock().unwrap().drain(..).for_each(|h| h.abort());
    }
}

#[test]
#[ignore]
fn idle() {
    run(async {
        let mut o = wipe("A").await;
        let mut a = account("A");
        fill(&mut o, INBOX, 1, 3).await;
        let relay = Relay::new(port("IMAPS")).await;
        a.imap.port = relay.port;
        accounts::put(a.clone());
        // The loop MailCtrl runs in the background, with what it reports.
        let (tx, rx) = async_channel::unbounded();
        let task = tokio::spawn(crate::bg::idle_loop(a.id.clone(), tx));
        let heard = async |what: &str, within: u64| {
            tokio::time::timeout(Duration::from_secs(within), rx.recv()).await.unwrap_or_else(|_| panic!("not noticed: {what}")).unwrap();
        };
        let quiet = async |what: &str| assert!(tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.is_err(), "woken for nothing: {what}");
        heard("connected", 10).await;
        let seen = client::check_inbox(&a.id, 0, 0).await.unwrap();
        assert!(seen.fresh.is_empty() && seen.unread == 3);
        tokio::time::sleep(Duration::from_millis(500)).await;
        fill(&mut o, INBOX, 4, 1).await;
        let t = Instant::now();
        heard("new mail", 10).await;
        println!("noticed after {:?}", t.elapsed());
        let got = client::check_inbox(&a.id, seen.last_uid, seen.uid_validity).await.unwrap();
        assert_eq!(got.fresh.iter().map(|h| h.subject.as_str()).collect::<Vec<_>>(), ["Message 4"]);
        assert_eq!(got.unread, 4);
        // One removed by another program, then a new one: the count is the same as before.
        o.select(INBOX, true).await.unwrap();
        o.command("STORE 1 +FLAGS (\\Deleted)").await.unwrap();
        o.command("EXPUNGE").await.unwrap();
        quiet("a message was removed").await;
        fill(&mut o, INBOX, 5, 1).await;
        heard("new mail after another was removed", 10).await;
        quiet("nothing new").await;
        // The connection breaks; mail comes in meanwhile.
        let before = relay.seen.load(Ordering::SeqCst);
        relay.cut();
        fill(&mut o, INBOX, 6, 1).await;
        heard("connected again", 40).await;
        assert!(relay.seen.load(Ordering::SeqCst) > before);
        let got2 = client::check_inbox(&a.id, got.last_uid, got.uid_validity).await.unwrap();
        assert_eq!(got2.fresh.iter().map(|h| h.subject.as_str()).collect::<Vec<_>>(), ["Message 5", "Message 6"]);
        fill(&mut o, INBOX, 7, 1).await;
        heard("new mail on the new connection", 10).await;
        task.abort();
        wipe("A").await;
    });
}

/// A connection the server or the network dropped between two actions is made again without an error.
#[test]
#[ignore]
fn dropped_between_actions() {
    run(async {
        let mut o = wipe("A").await;
        let mut a = account("A");
        fill(&mut o, INBOX, 1, 2).await;
        let relay = Relay::new(port("IMAPS")).await;
        a.imap.port = relay.port;
        a.archive_folder = Some("Archive".into());
        accounts::put(a.clone());
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let hs = cache::messages(&a.id, INBOX);
        crate::actions::set_seen(hs.clone(), true).await.unwrap();
        relay.cut();
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        crate::actions::set_flagged(hs, true).await.unwrap();
        o.select(INBOX, false).await.unwrap();
        assert_eq!(o.uid_search("FLAGGED").await.unwrap().len(), 2);
        // Mail that came in after a connection opened the folder is changed too.
        fill(&mut o, INBOX, 3, 2).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let hs = cache::messages(&a.id, INBOX);
        crate::actions::set_flagged(vec![hs[1].clone()], true).await.unwrap();
        crate::actions::archive(vec![hs[0].clone()]).await.unwrap();
        o.command("NOOP").await.unwrap();
        assert_eq!(o.uid_search("FLAGGED").await.unwrap().len(), 3);
        assert_eq!(o.status("Archive").await.unwrap().0, 1);
        // For good this time.
        drop(relay);
        a.imap.port = 1;
        accounts::put(a.clone());
        assert!(crate::actions::refresh(&a.id, INBOX).await.unwrap_err().never_connected());
        wipe("A").await;
    });
}

// ------------------------------------------------------------------ 4. sending

#[test]
#[ignore]
fn send() {
    run(async {
        let mut oa = wipe("A").await;
        let mut ob = wipe("B").await;
        let mut a = account("A");
        let b = account("B");
        crate::actions::refresh_folders(&a.id).await.unwrap();
        a = accounts::get(&a.id).unwrap();
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 256) as u8).collect();
        let long = "Ein ziemlich langer Betreff mit Umlauten äöü ß, damit er über mehr als eine Zeile gefaltet werden muss – 日本語も";
        for (n, (p, s)) in [("SMTPS", Security::Ssl), ("SMTP", Security::StartTls)].into_iter().enumerate() {
            a.smtp = cfg(p, s, "A");
            accounts::put(a.clone());
            let out = OutgoingMessage {
                to: vec![Address::new("Bøb \"B\" (home), Jr.", &user("B").0)],
                bcc: vec![Address::new("Geheim", &user("A").0)],
                subject: format!("{long} {n}"),
                body: format!("Hallo Bøb,\n.\n..two dots\nFrom here on\n{}\ntrailing space \nThe end", "ä".repeat(1500)),
                attachments: vec![
                    OutgoingAttachment { name: "Pläne für 日本 \"neu\".bin".into(), mime_type: "application/octet-stream".into(), bytes: bytes.clone() },
                    OutgoingAttachment { name: "empty.txt".into(), mime_type: "text/plain".into(), bytes: vec![] },
                ],
                in_reply_to: Some("<n1@example.org>".into()),
                references: Some((0..40).map(|i| format!("<reference-number-{i}@example.org>")).collect::<Vec<_>>().join(" ")),
                ..Default::default()
            };
            assert!(client::send(&a.id, &out).await.unwrap_or_else(|e| panic!("{p}: {e}")), "a copy in Sent");
            eventually("the message arrives", async || {
                crate::actions::refresh(&b.id, INBOX).await.unwrap();
                cache::messages(&b.id, INBOX).len() == n + 1
            })
            .await;
            let h = cache::messages(&b.id, INBOX).remove(0);
            assert_eq!(h.subject, out.subject);
            assert_eq!(h.from, Some(Address::new("Zoë Müller, 山", &user("A").0)));
            assert_eq!(h.to, out.to);
            assert_eq!((h.refs.len(), h.refs[18].as_str(), h.refs[19].as_str()), (20, "reference-number-39@example.org", "n1@example.org"), "the last twenty");
            let m = client::open(&b.id, INBOX, h.uid, false, Some(h.clone())).await.unwrap();
            assert_eq!(m.text.unwrap().replace("\r\n", "\n").trim_end(), out.body);
            assert_eq!(m.attachments.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Pläne für 日本 \"neu\".bin", "empty.txt"]);
            assert!(client::attachment_bytes(&b.id, INBOX, h.uid, &m.attachments[0]).await.unwrap() == bytes, "the attachment is the same");
            assert!(client::attachment_bytes(&b.id, INBOX, h.uid, &m.attachments[1]).await.unwrap().is_empty());
            // Bcc: the receiver doesn't see it, the hidden receiver gets the message, the copy in Sent keeps it.
            let raw = |f: Vec<imap::Fetched>| String::from_utf8_lossy(&f.into_iter().find_map(|f| f.whole).unwrap()).to_string();
            ob.unselect().await;
            ob.select(INBOX, false).await.unwrap();
            let got = raw(ob.uid_fetch(&h.uid.to_string(), "UID BODY.PEEK[]").await.unwrap());
            let head = got.split("\r\n\r\n").next().unwrap().to_lowercase();
            assert!(!head.contains("bcc:") && !head.contains("geheim"), "{head}");
            assert!(got.split("\r\n").all(|l| l.len() <= 998 && l.is_ascii()));
            eventually("the hidden receiver gets it", async || oa.status(INBOX).await.unwrap().0 == n as u32 + 1).await;
            oa.unselect().await;
            let sent = oa.select("Sent", false).await.unwrap().exists;
            assert_eq!(sent, n as u32 + 1);
            let copy = oa.fetch(&sent.to_string(), "UID FLAGS BODY.PEEK[]").await.unwrap();
            assert!(copy[0].has_flag("\\Seen"));
            assert!(raw(copy).contains("\r\nBcc: "));
        }
        // An HTML message, sent as it is.
        let html = b"From: alice@example.org\r\nTo: bob@example.org\r\nSubject: Html\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hello <b>Bob</b></p>\r\n.\r\n..\r\n";
        client::send_prepared(&a.id, html).await.unwrap();
        eventually("the HTML message arrives", async || {
            crate::actions::refresh(&b.id, INBOX).await.unwrap();
            subjects(&b, INBOX).iter().any(|s| s == "Html")
        })
        .await;
        let h = cache::messages(&b.id, INBOX).into_iter().find(|h| h.subject == "Html").unwrap();
        assert!(client::open(&b.id, INBOX, h.uid, false, Some(h)).await.unwrap().html.unwrap().ends_with("</p>\r\n.\r\n..\r\n"));
        // A refused recipient: nothing goes out, not to the others either, and no copy in Sent.
        let before = (oa.status("Drafts").await.unwrap().0, ob.status("Drafts").await.unwrap().0);
        let n = { oa.unselect().await; oa.status("Sent").await.unwrap().0 };
        let out = OutgoingMessage { to: vec![Address::new("", &user("B").0), Address::new("", "nobody@example.org")], subject: "Refused".into(), body: "x".into(), ..Default::default() };
        let e = client::send(&a.id, &out).await.unwrap_err();
        println!("refused: {}", e.message());
        assert!(e.message().contains("nobody@example.org"), "{e}");
        tokio::time::sleep(Duration::from_secs(1)).await;
        crate::actions::refresh(&b.id, INBOX).await.unwrap();
        assert!(!subjects(&b, INBOX).iter().any(|s| s == "Refused"));
        assert_eq!(oa.status("Sent").await.unwrap().0, n);
        assert_eq!((oa.status("Drafts").await.unwrap().0, ob.status("Drafts").await.unwrap().0), before);
        wipe("A").await;
        wipe("B").await;
    });
}

// ------------------------------------------------------------------ 5. drafts

/// Drafts stay on the phone until they are sent; answering marks the message on the server.
#[test]
#[ignore]
fn draft_to_sent() {
    run(async {
        let mut oa = wipe("A").await;
        wipe("B").await;
        let a = account("A");
        crate::actions::refresh_folders(&a.id).await.unwrap();
        fill(&mut oa, INBOX, 1, 1).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let h = cache::messages(&a.id, INBOX).remove(0);
        let d = crate::data::drafts::Draft {
            id: accounts::new_id(),
            account_id: a.id.clone(),
            to: vec![Address::new("", &user("B").0)],
            subject: "Re: Message 1".into(),
            body: "Antwort".into(),
            in_reply_to: h.message_id.clone().map(|m| format!("<{m}>")),
            reply_folder: Some(INBOX.into()),
            reply_uid: Some(h.uid),
            ..Default::default()
        };
        crate::data::drafts::save(&d);
        assert_eq!(crate::data::drafts::get(&d.id).unwrap().body, "Antwort");
        let mut bad = d.clone();
        bad.to = vec![Address::new("", "nobody@example.org")];
        client_send(&bad).await.expect_err("refused");
        assert_eq!(oa.status("Drafts").await.unwrap().0, 0, "nothing of a draft on the server");
        client_send(&d).await.unwrap();
        crate::actions::after_sent(&d).await;
        oa.unselect().await;
        oa.select(INBOX, false).await.unwrap();
        assert_eq!(oa.uid_search("ANSWERED").await.unwrap(), [h.uid]);
        assert!(cache::messages(&a.id, INBOX)[0].answered);
        assert_eq!(oa.status("Sent").await.unwrap().0, 1);
        crate::data::drafts::delete(&d.id);
        wipe("A").await;
        wipe("B").await;
    });
}

async fn client_send(d: &crate::data::drafts::Draft) -> Result<bool, MailError> {
    client::send(&d.account_id, &OutgoingMessage { to: d.to.clone(), subject: d.subject.clone(), body: d.body.clone(), in_reply_to: d.in_reply_to.clone(), ..Default::default() }).await
}

const INBOX: &str = "INBOX";
