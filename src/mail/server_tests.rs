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
    // As at a real start: first of all, while the folders are still empty.
    crate::data::lock::init();
    assert!(std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|v| v.contains("nonexistent")));
    secret::test_data_key();
    crate::rt::rt().block_on(async {
        f.await;
        for a in accounts::all() {
            client::close(&a.id);
            let _ = accounts::remove(&a.id);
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
    let _ = accounts::put(a.clone());
    a
}

/// Another mail program on the same account: a connection of its own.
async fn other(who: &str) -> Imap {
    Imap::connect(&cfg("IMAPS", Security::Ssl, who), &[fingerprint()], &user(who).1, Duration::from_secs(20)).await.unwrap()
}

/// What the server calls a standard folder (MAILCTRL_SRV_NAMES="Sent=Sent Items,Trash=Deleted Items").
fn name(k: &str) -> String {
    let v = std::env::var("MAILCTRL_SRV_NAMES").unwrap_or_default();
    v.split(',').filter_map(|p| p.split_once('=')).find(|(a, _)| *a == k).map(|(_, b)| b.to_string()).unwrap_or(k.into())
}

/// Every folder but the standard ones goes, and every message.
async fn wipe(who: &str) -> Imap {
    let mut i = other(who).await;
    let mut l = i.list().await.unwrap().0;
    l.sort_by_key(|e| std::cmp::Reverse(e.name.len()));
    for e in l {
        if ["INBOX", "Drafts", "Sent", "Trash", "Junk", "Archive"].iter().any(|n| name(n) == e.name) {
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
    // What a test (or a server that starts with fewer) left out.
    let have: Vec<String> = i.list().await.unwrap().0.into_iter().map(|e| e.name).collect();
    for n in ["Drafts", "Sent", "Trash", "Junk", "Archive"] {
        if !have.contains(&name(n)) {
            let q = imap::quote(&name(n));
            if i.command(&format!("CREATE {q} (USE (\\{n}))")).await.is_err() {
                i.command(&format!("CREATE {q}")).await.unwrap();
            }
        }
    }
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
            assert!(matches!(Imap::connect(&c, &fp, "wrong", t).await, Err(MailError::Auth(_) | MailError::Refused(_))), "wrong password, {p}");
            match Imap::connect(&c, &[], &pw, t).await {
                Err(MailError::Untrusted(u)) => assert_eq!(u.fingerprint, fp[0]),
                r => panic!("untrusted certificate, {p}: {:?}", r.err()),
            }
        }
        for (p, s) in [("SMTPS", Security::Ssl), ("SMTP", Security::StartTls)] {
            let c = cfg(p, s, "A");
            Smtp::connect(&c, &fp, &pw).await.unwrap().quit().await;
            assert!(matches!(Smtp::connect(&c, &fp, "wrong").await, Err(MailError::Auth(_) | MailError::Refused(_))), "wrong password, {p}");
            assert!(matches!(Smtp::connect(&c, &[], &pw).await, Err(MailError::Untrusted(_))), "untrusted certificate, {p}");
        }
        // The wrong kind of encryption for the port says so, and never signs in unencrypted.
        assert!(matches!(Imap::connect(&cfg("IMAP", Security::Ssl, "A"), &fp, &pw, t).await, Err(MailError::Net { .. })));
        // Adding an account: both servers, and the special folders.
        let a = account("A");
        let found = client::test(&a, &pw).await.unwrap();
        assert_eq!([found.sent_folder, found.drafts_folder, found.trash_folder, found.junk_folder, found.archive_folder].map(|x| x.unwrap()), ["Sent", "Drafts", "Trash", "Junk", "Archive"].map(name));
        assert!(matches!(client::test(&a, "wrong").await, Err(MailError::Auth(_) | MailError::Refused(_))));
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
        let names = ["Drafts", "Sent", "Archive", "Junk", "Trash"].map(name);
        let want = [FolderRole::Drafts, FolderRole::Sent, FolderRole::Archive, FolderRole::Junk, FolderRole::Trash];
        assert_eq!(roles[0], ("Inbox", FolderRole::Inbox));
        assert_eq!(roles[1..], names.iter().map(|n| n.as_str()).zip(want).collect::<Vec<_>>());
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

/// Making, renaming and deleting folders of your own; the standard ones and what is in them are safe.
#[test]
#[ignore]
fn own_folders() {
    run(async {
        let mut i = wipe("A").await;
        let a = account("A");
        crate::actions::refresh_folders(&a.id).await.unwrap();
        let has = |n: &str| cache::folders(&a.id).iter().any(|f| f.full_name == encode_mutf7(n));
        let count = |n: &str| cache::folders(&a.id).iter().find(|f| f.full_name == encode_mutf7(n)).map(|f| f.total);
        // Made, also with other letters and inside another one, and not twice.
        crate::actions::create_folder(&a.id, None, "Größe & Maß").await.unwrap();
        let g = encode_mutf7("Größe & Maß");
        crate::actions::create_folder(&a.id, Some(&g), "Été").await.unwrap();
        assert!(has("Größe & Maß") && has("Größe & Maß/Été"), "{:?}", cache::folders(&a.id));
        assert!(crate::actions::create_folder(&a.id, None, "Größe & Maß").await.is_err(), "a second one with the same name");
        assert!(crate::actions::create_folder(&a.id, None, "Trash bin 2").await.is_ok());
        // Another name: the folder in it and its mail come along.
        let deep = encode_mutf7("Größe & Maß/Été");
        fill(&mut i, &deep, 1, 3).await;
        crate::actions::refresh(&a.id, &deep).await.unwrap();
        assert!(crate::actions::rename_folder(&a.id, &g, "Trash bin 2").await.is_err(), "a name that's in use");
        assert!(has("Größe & Maß"));
        crate::actions::rename_folder(&a.id, &g, "Garden").await.unwrap();
        assert!(!has("Größe & Maß") && has("Garden") && count("Garden/Été") == Some(3), "{:?}", cache::folders(&a.id));
        assert!(cache::messages(&a.id, &deep).is_empty(), "the list under the old name");
        let now = encode_mutf7("Garden/Été");
        crate::actions::refresh(&a.id, &now).await.unwrap();
        assert_eq!(cache::messages(&a.id, &now).len(), 3);
        // A folder with a folder in it, and standard ones, are refused, whatever the page thought.
        assert!(crate::actions::delete_folder(&a.id, "Garden", 9).await.is_err());
        for n in ["INBOX", &name("Sent"), &name("Trash"), &name("Junk"), &name("Drafts")] {
            assert!(crate::actions::delete_folder(&a.id, n, 999).await.is_err(), "delete {n}");
            assert!(crate::actions::rename_folder(&a.id, n, "Other").await.is_err(), "rename {n}");
        }
        // More mail than you were told: nothing happens.
        assert_eq!(client::count_in(&a.id, &now).await.unwrap(), 3);
        fill(&mut i, &now, 4, 1).await;
        assert!(crate::actions::delete_folder(&a.id, &now, 3).await.is_err());
        i.unselect().await;
        assert_eq!(i.status(&now).await.unwrap().0, 4);
        // Told again: the mail is in Trash, the folder is gone.
        crate::actions::delete_folder(&a.id, &now, 4).await.unwrap();
        assert!(!has("Garden/Été") && has("Garden"));
        assert_eq!(count(&name("Trash")), Some(4));
        crate::actions::delete_folder(&a.id, "Garden", 0).await.unwrap();
        assert!(!has("Garden") && crate::actions::delete_folder(&a.id, "Garden", 0).await.is_err(), "already gone");
        i.logout().await;
    });
}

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
        assert_eq!(o.status(&name("Trash")).await.unwrap().0, 1);
        // Deleting in Trash is for good; junk; emptying.
        crate::actions::refresh(&a.id, &name("Trash")).await.unwrap();
        crate::actions::delete(cache::messages(&a.id, &name("Trash"))).await.unwrap();
        assert_eq!(o.status(&name("Trash")).await.unwrap().0, 0);
        crate::actions::junk(vec![now[1].clone()]).await.unwrap();
        assert_eq!(o.status(&name("Junk")).await.unwrap().0, 1);
        crate::actions::empty_folder(&a.id, &name("Junk")).await.unwrap();
        assert_eq!(o.status(&name("Junk")).await.unwrap().0, 0);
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
        assert!(crate::data::later::snooze(std::slice::from_ref(&h), crate::mail::now_ms() + 3_600_000));
        crate::actions::refresh(&a.id, "Work").await.unwrap();
        assert_eq!(crate::data::later::snoozed().len(), 1);
        assert!(client::open(&a.id, "Work", h.uid, false, Some(h.clone())).await.unwrap().text.unwrap().contains("number 1."));
        // Deleted and made again with other mail: the same message numbers, a new UIDVALIDITY.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        o.command("DELETE Work").await.unwrap();
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 100, 3).await;
        // Before the list is up to date, nothing is done to the new mail under the old numbers.
        client::close_all();
        assert!(client::open(&a.id, "Work", h.uid, false, None).await.unwrap().text.unwrap().contains("number 1."), "the copy on the phone");
        assert!(client::open_in_parts(&a.id, "Work", &h).await.is_err());
        assert!(client::set_flag(&a.id, "Work", &[h.uid], cache::validity(&a.id, "Work"), "\\Seen", true).await.is_err());
        assert!(client::delete(&a.id, "Work", &[h.uid], cache::validity(&a.id, "Work"), false).await.is_err());
        o.unselect().await;
        assert_eq!(o.status("Work").await.unwrap(), (3, 3));
        crate::actions::refresh(&a.id, "Work").await.unwrap();
        assert_eq!(subjects(&a, "Work"), ["Message 102", "Message 101", "Message 100"]);
        let h2 = cache::messages(&a.id, "Work").pop().unwrap();
        assert_eq!(h2.uid, h.uid);
        assert!(crate::data::later::snoozed().is_empty(), "the old message's snooze hides another message");
        let text = client::open(&a.id, "Work", h2.uid, false, Some(h2.clone())).await.unwrap().text.unwrap();
        assert!(text.contains("number 100."), "the old message's copy was shown: {text}");
        crate::mail::store::set_enabled(false);
        wipe("A").await;
    });
}

/// Which folder is Trash or Sent got lost (or wasn't found yet): nothing is deleted for good, and no copy gets lost.
#[test]
#[ignore]
fn roles_that_are_not_known() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        fill(&mut o, INBOX, 1, 3).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let forget = || {
            assert!(accounts::remember(&a.id, |x| {
                x.sent_folder = None;
                x.trash_folder = None;
                x.junk_folder = None;
                x.archive_folder = None;
            }))
        };
        forget();
        crate::actions::delete(vec![cache::messages(&a.id, INBOX).remove(0)]).await.unwrap();
        o.unselect().await;
        assert_eq!((o.status(INBOX).await.unwrap().0, o.status(&name("Trash")).await.unwrap().0), (2, 1));
        assert_eq!(accounts::get(&a.id).unwrap().trash_folder, Some(name("Trash")));
        // In Trash itself, and not knowing that it is: only when you say so.
        forget();
        crate::actions::refresh(&a.id, &name("Trash")).await.unwrap();
        let asked = crate::actions::delete(cache::messages(&a.id, &name("Trash"))).await.unwrap();
        assert_eq!((asked.len(), o.status(&name("Trash")).await.unwrap().0), (1, 1), "you're asked first");
        crate::actions::delete_for_good(asked).await.unwrap();
        assert_eq!(o.status(&name("Trash")).await.unwrap().0, 0);
        forget();
        assert!(client::save_copy(&a.id, &note(9, "a copy")).await.unwrap());
        assert_eq!(o.status(&name("Sent")).await.unwrap().0, 1);
        // Deleting a folder of your own: what is in it goes to Trash first.
        forget();
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 1, 2).await;
        o.unselect().await;
        crate::actions::delete_folder(&a.id, "Work", 2).await.unwrap();
        assert_eq!(o.status(&name("Trash")).await.unwrap().0, 2);
        // An account that is removed isn't left in a damaged list that was kept.
        let kept = accounts::path().with_file_name("accounts.json.unreadable-1");
        std::fs::write(&kept, "x").unwrap();
        assert!(accounts::has_kept());
        assert!(accounts::remove("another") && !kept.exists() && !accounts::has_kept());
        wipe("A").await;
    });
}

#[test]
#[ignore = "needs the test servers"]
fn what_ends_after_an_account_was_removed_leaves_nothing() {
    use crate::mail::store;
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        fill(&mut o, INBOX, 1, 3).await;
        store::set_enabled(true);
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let uid = cache::messages(&a.id, INBOX).pop().unwrap().uid;
        store::put(&a.id, INBOX, uid, b"a copy");
        let left = || {
            let mut dirs = vec![crate::data::sealed_dir()];
            let mut n = 0;
            while let Some(d) = dirs.pop() {
                for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    n += (name == cache::account_dir(&a.id)) as i32;
                    if e.path().is_dir() {
                        dirs.push(e.path());
                    }
                }
            }
            n
        };
        assert_eq!(left(), 2, "lists and copies");
        cache::clear_account(&a.id);
        store::clear_account(&a.id);
        assert_eq!(left(), 0);
        // As a refresh does that was still running.
        cache::start_over(&a.id, INBOX);
        cache::put_folders(&a.id, &[]);
        store::put(&a.id, INBOX, uid, b"a copy");
        assert_eq!(left(), 0);
    });
}

/// The keyring gives the key late: a refresh before that doesn't take what can't be read yet for "nothing there".
#[test]
#[ignore]
fn key_comes_late() {
    use crate::data::secret;
    use crate::mail::store;
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        fill(&mut o, INBOX, 1, 3).await;
        store::set_enabled(true);
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let uid = cache::messages(&a.id, INBOX).pop().unwrap().uid;
        let kept = || store::get(&a.id, INBOX, uid).is_some_and(|b| b == b"the copy that was here");
        store::put(&a.id, INBOX, uid, b"the copy that was here");
        assert!(kept());
        // As at a start with a keyring that doesn't answer.
        let start = || {
            cache::reload();
            secret::test_no_key();
            client::close_all();
        };
        start();
        assert!(cache::messages(&a.id, INBOX).is_empty() && cache::is_closed(&a.id, INBOX));
        // No key at all: the server's list shows, and nothing on the phone is touched.
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert_eq!(subjects(&a, INBOX), ["Message 3", "Message 2", "Message 1"]);
        assert!(!cache::is_closed(&a.id, INBOX) && store::has(&a.id, INBOX, uid));
        secret::test_data_key();
        assert_eq!(cache::messages(&a.id, INBOX).len(), 3);
        assert!(kept(), "a refresh without the key");
        // It comes while the refresh runs. What was loaded further down than a refresh from the start reads, stays.
        fill(&mut o, INBOX, 4, 60).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert_eq!(cache::messages(&a.id, INBOX).len(), 63);
        start();
        assert!(cache::messages(&a.id, INBOX).is_empty());
        fill(&mut o, INBOX, 64, 1).await;
        let late = async {
            tokio::time::sleep(Duration::from_millis(3)).await;
            secret::test_data_key();
        };
        tokio::join!(async { crate::actions::refresh(&a.id, INBOX).await.unwrap() }, late);
        let now = subjects(&a, INBOX);
        assert_eq!((now.len(), now[0].as_str(), now[63].as_str()), (64, "Message 64", "Message 1"));
        assert!(kept(), "the key came during the refresh");
        // And the next refresh, with the key, still knows the list.
        start();
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        secret::test_data_key();
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert!(kept() && cache::validity(&a.id, INBOX) != 0);
        store::set_enabled(false);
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
        // Some servers index new mail a moment later.
        eventually("found", async || client::search(&a.id, INBOX, "Message", 50).await.unwrap().len() == 3 && client::search(&a.id, INBOX, "Grüße", 50).await.unwrap().len() == 1).await;
        for (q, n) in [("Message", 3), ("number 2", 1), ("Grüße", 1), ("köln", 1), ("Jörg", 1), ("say \"hi\"", 0), ("back\\slash", 0), ("nothing here", 0)] {
            let r = client::search(&a.id, INBOX, q, 50).await.unwrap_or_else(|e| panic!("{q}: {e}"));
            assert_eq!(r.len(), n, "{q}");
        }
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let h = cache::messages(&a.id, INBOX).remove(0);
        assert_eq!((h.subject.as_str(), h.has_attachments, h.from.as_ref().unwrap().name.as_str()), ("Grüße aus Köln", true, "Jörg"));
        let b = client::open(&a.id, INBOX, h.uid, true, Some(h.clone())).await.unwrap();
        assert!(b.text.as_deref().unwrap().contains("Schöne Grüße") && b.html.concat().contains("<b>Grüße</b>"));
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
        let _ = accounts::put(a.clone());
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
        let _ = accounts::put(a.clone());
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
        let _ = accounts::put(a.clone());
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
            let _ = accounts::put(a.clone());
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
            let sent = oa.select(&name("Sent"), false).await.unwrap().exists;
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
        assert!(client::open(&b.id, INBOX, h.uid, false, Some(h)).await.unwrap().html.concat().ends_with("</p>\r\n.\r\n..\r\n"));
        // A refused recipient: nothing goes out, not to the others either, and no copy in Sent.
        let before = (oa.status(&name("Drafts")).await.unwrap().0, ob.status(&name("Drafts")).await.unwrap().0);
        let n = { oa.unselect().await; oa.status(&name("Sent")).await.unwrap().0 };
        let out = OutgoingMessage { to: vec![Address::new("", &user("B").0), Address::new("", "nobody@example.org")], subject: "Refused".into(), body: "x".into(), ..Default::default() };
        let e = client::send(&a.id, &out).await.unwrap_err();
        println!("refused: {}", e.message());
        assert!(e.message().contains("nobody@example.org"), "{e}");
        tokio::time::sleep(Duration::from_secs(1)).await;
        crate::actions::refresh(&b.id, INBOX).await.unwrap();
        assert!(!subjects(&b, INBOX).iter().any(|s| s == "Refused"));
        assert_eq!(oa.status(&name("Sent")).await.unwrap().0, n);
        assert_eq!((oa.status(&name("Drafts")).await.unwrap().0, ob.status(&name("Drafts")).await.unwrap().0), before);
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
        assert!(crate::data::drafts::save(&d));
        assert_eq!(crate::data::drafts::get(&d.id).unwrap().body, "Antwort");
        let mut bad = d.clone();
        bad.to = vec![Address::new("", "nobody@example.org")];
        client_send(&bad).await.expect_err("refused");
        assert_eq!(oa.status(&name("Drafts")).await.unwrap().0, 0, "nothing of a draft on the server");
        client_send(&d).await.unwrap();
        crate::actions::after_sent(&d).await;
        oa.unselect().await;
        oa.select(INBOX, false).await.unwrap();
        assert_eq!(oa.uid_search("ANSWERED").await.unwrap(), [h.uid]);
        assert!(cache::messages(&a.id, INBOX)[0].answered);
        assert_eq!(oa.status(&name("Sent")).await.unwrap().0, 1);
        crate::data::drafts::delete(&d.id);
        wipe("A").await;
        wipe("B").await;
    });
}

async fn client_send(d: &crate::data::drafts::Draft) -> Result<bool, MailError> {
    client::send(&d.account_id, &OutgoingMessage { to: d.to.clone(), subject: d.subject.clone(), body: d.body.clone(), in_reply_to: d.in_reply_to.clone(), ..Default::default() }).await
}

// ------------------------------------------------------------------ 6. odd mail

#[test]
#[ignore]
fn odd_mail() {
    run(async {
        let mut o = wipe("A").await;
        let a = account("A");
        let all = odd_mails::all();
        let (mut kept, mut n) = (vec![], 0);
        for m in all {
            // A server may refuse the oddest ones.
            match o.append(INBOX, "", &m.raw).await {
                Ok(()) => {
                    n += 1;
                    kept.push(m);
                }
                Err(e) => println!("the server refuses \"{}\": {e}", m.name),
            }
        }
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        while cache::messages(&a.id, INBOX).len() < n {
            let before = cache::messages(&a.id, INBOX).len();
            crate::actions::load_more(&a.id, INBOX).await.unwrap();
            assert!(cache::messages(&a.id, INBOX).len() > before, "{before} of {n} in the list");
        }
        let mut list = cache::messages(&a.id, INBOX);
        list.sort_by_key(|h| h.uid);
        let mut bad = vec![];
        for (h, m) in list.iter().zip(&kept) {
            match client::open(&a.id, INBOX, h.uid, false, Some(h.clone())).await {
                Ok(b) => bad.extend(odd_mails::check(m, &b)),
                Err(e) => bad.push(format!("{}: {e}", m.name)),
            }
            if m.subject.as_ref().is_some_and(|s| *s != h.subject) {
                bad.push(format!("{}: in the list {:?}, not {:?}", m.name, h.subject, m.subject));
            }
        }
        // Once more part by part, as big messages are read.
        for (h, m) in list.iter().zip(&kept) {
            match client::open_in_parts(&a.id, INBOX, h).await {
                // (These only a program with the whole message in hand can put right.)
                Ok(_) if m.name == "a strange content type" || m.files == Some(vec!["plain name.pdf"]) => {}
                Ok(b) => bad.extend(odd_mails::check(m, &b).into_iter().map(|x| format!("in parts: {x}"))),
                Err(e) => bad.push(format!("in parts: {}: {e}", m.name)),
            }
        }
        assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
        wipe("A").await;
    });
}

// ------------------------------------------------------------------ 7. broken connections

/// What the relay does with the next command that matches.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Cut {
    /// The server never sees it.
    Before,
    /// The server does it, but its answer never arrives.
    After,
}

/// Between MailCtrl and the server without encryption, so that it can cut at one command.
struct Snip {
    port: u16,
    rule: Arc<Mutex<Option<(&'static str, Cut)>>>,
    down: Arc<std::sync::atomic::AtomicBool>,
    /// As a server without MOVE.
    old: Arc<std::sync::atomic::AtomicBool>,
    /// As a server that says NO to commands with this in it.
    no: Arc<Mutex<Option<&'static str>>>,
    /// What becomes of each line of the server's answers.
    lines: Arc<Mutex<Option<fn(&str) -> Option<String>>>>,
}

impl Snip {
    async fn new(to: u16) -> Snip {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s = Snip { port: l.local_addr().unwrap().port(), rule: Default::default(), down: Default::default(), old: Default::default(), no: Default::default(), lines: Default::default() };
        let (rule, down, old, no, lines, host) = (s.rule.clone(), s.down.clone(), s.old.clone(), s.no.clone(), s.lines.clone(), env("HOST"));
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rule, down, old, no, lines, host) = (rule.clone(), down.clone(), old.clone(), no.clone(), lines.clone(), host.clone());
                tokio::spawn(async move {
                    if down.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(srv) = tokio::net::TcpStream::connect((host, to)).await else { return };
                    let ((mut cr, mut cw), (mut sr, mut sw)) = (c.into_split(), srv.into_split());
                    let (mut up, mut back) = (vec![0u8; 65536], vec![0u8; 65536]);
                    loop {
                        tokio::select! {
                            n = cr.read(&mut up) => {
                                let Ok(n @ 1..) = n else { return };
                                let text = String::from_utf8_lossy(&up[..n]).to_string();
                                let hit = { let mut r = rule.lock().unwrap(); if r.is_some_and(|r| text.contains(r.0)) { r.take() } else { None } };
                                match hit {
                                    Some((_, Cut::Before)) => return,
                                    Some((_, Cut::After)) => {
                                        let _ = sw.write_all(&up[..n]).await;
                                        tokio::time::sleep(Duration::from_millis(500)).await;
                                        return;
                                    }
                                    None => {}
                                }
                                let refused = no.lock().unwrap().is_some_and(|w| text.contains(w));
                                if refused {
                                    let tag = text.split(' ').next().unwrap_or("");
                                    if cw.write_all(format!("{tag} NO not here\r\n").as_bytes()).await.is_err() { return }
                                    continue;
                                }
                                if sw.write_all(&up[..n]).await.is_err() { return }
                            }
                            n = sr.read(&mut back) => {
                                let Ok(n @ 1..) = n else { return };
                                // Compressed, the commands couldn't be told apart.
                                let c = b"COMPRESS=DEFLATE";
                                if let Some(i) = back[..n].windows(c.len()).position(|w| w == c) {
                                    back[i] = b'X';
                                }
                                if old.load(Ordering::SeqCst) {
                                    while let Some(i) = back[..n].windows(6).position(|w| w == b" MOVE " || w == b" MOVE]") {
                                        back[i + 1] = b'X';
                                    }
                                }
                                let f = *lines.lock().unwrap();
                                let sent = match f {
                                    Some(f) => String::from_utf8_lossy(&back[..n]).split_inclusive("\r\n").filter_map(f).collect::<String>().into_bytes(),
                                    None => back[..n].to_vec(),
                                };
                                if cw.write_all(&sent).await.is_err() { return }
                            }
                            _ = async { while !down.load(Ordering::SeqCst) { tokio::time::sleep(Duration::from_millis(20)).await } } => return,
                        }
                    }
                });
            }
        });
        s
    }
    fn at(&self, what: &'static str, how: Cut) {
        *self.rule.lock().unwrap() = Some((what, how));
    }
    fn used(&self) -> bool {
        self.rule.lock().unwrap().is_none()
    }
    fn no(&self, what: Option<&'static str>) {
        *self.no.lock().unwrap() = what;
    }
    fn lines(&self, f: Option<fn(&str) -> Option<String>>) {
        *self.lines.lock().unwrap() = f;
    }
    fn off(&self, v: bool) {
        self.down.store(v, Ordering::SeqCst);
    }
}

/// An account without encryption through a relay, when the server lets people in that way.
async fn snipped(who: &str) -> Option<(Account, Snip)> {
    let snip = Snip::new(port("IMAP")).await;
    let mut a = account(who);
    a.imap = ServerConfig { port: snip.port, security: Security::None, ..a.imap };
    let _ = accounts::put(a.clone());
    if let Err(e) = Imap::connect(&a.imap, &[], &user(who).1, Duration::from_secs(20)).await {
        println!("skipped, no sign-in without encryption: {e}");
        return None;
    }
    let l = crate::actions::refresh_folders(&a.id).await.unwrap();
    assert!(l.len() >= 6);
    Some((accounts::get(&a.id).unwrap(), snip))
}

/// The connection breaks right before or right after each command that changes something: done once, in the end.
#[test]
#[ignore]
fn cut_while_changing() {
    run(async {
        let mut o = wipe("A").await;
        let Some((a, snip)) = snipped("A").await else { return };
        let mut n = 0;
        for how in [Cut::Before, Cut::After] {
            fill(&mut o, INBOX, n + 1, 6).await;
            n += 6;
            crate::actions::refresh(&a.id, INBOX).await.unwrap();
            let hs = cache::messages(&a.id, INBOX);
            assert_eq!(hs.len(), 6);
            snip.at("STORE", how);
            crate::actions::set_seen(vec![hs[0].clone()], true).await.unwrap();
            assert!(snip.used());
            for (what, h) in [("MOVE", 1), ("MOVE", 2)] {
                snip.at(what, how);
                if h == 1 { crate::actions::archive(vec![hs[h].clone()]).await } else { crate::actions::delete(vec![hs[h].clone()]).await.map(|_| ()) }.unwrap();
                assert!(snip.used());
            }
            snip.at("UID FETCH", how);
            crate::actions::refresh(&a.id, INBOX).await.unwrap();
            o.unselect().await;
            o.select(INBOX, false).await.unwrap();
            assert_eq!(o.uid_search("ALL").await.unwrap().len(), 4, "{how:?}");
            assert_eq!(o.uid_search("SEEN").await.unwrap(), [hs[0].uid]);
            for f in ["Archive", &name("Trash")] {
                o.unselect().await;
                assert_eq!(o.status(f).await.unwrap().0, 1, "{f}, {how:?}");
            }
            wipe("A").await;
        }
    });
}

/// A server that can only copy and delete: cut after the copy, there's still only one.
#[test]
#[ignore]
fn moved_once_without_move() {
    run(async {
        let mut o = wipe("A").await;
        let Some((a, snip)) = snipped("A").await else { return };
        snip.old.store(true, Ordering::SeqCst);
        client::close(&a.id);
        for (n, (at, how)) in [("UID COPY", Cut::Before), ("UID COPY", Cut::After), ("Deleted", Cut::Before), ("Deleted", Cut::After), ("EXPUNGE", Cut::After)].into_iter().enumerate() {
            fill(&mut o, INBOX, n as u32 * 2 + 1, 2).await;
            crate::actions::refresh(&a.id, INBOX).await.unwrap();
            let hs = cache::messages(&a.id, INBOX);
            assert_eq!(hs.len(), 2, "{at} {how:?}");
            snip.at(at, how);
            crate::actions::archive(hs).await.unwrap();
            assert!(snip.used(), "{at} {how:?}");
            // On a fresh connection it isn't tried again at once, but kept for later.
            crate::actions::catch_up(&a.id).await.unwrap();
            o.unselect().await;
            assert_eq!((o.status(INBOX).await.unwrap().0, o.status("Archive").await.unwrap().0), (0, n as u32 * 2 + 2), "{at} {how:?}");
        }
        o.logout().await;
    });
}

/// Without UIDPLUS, and no answer to what else is marked as deleted: nothing is deleted, whoever marked it.
#[test]
#[ignore]
fn nothing_goes_without_knowing_what_is_marked() {
    run(async {
        let mut o = wipe("A").await;
        let Some((a, snip)) = snipped("A").await else { return };
        fill(&mut o, INBOX, 1, 3).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let hs = cache::messages(&a.id, INBOX);
        let (mine, other) = (hs[0].clone(), hs[1].uid);
        o.select(INBOX, true).await.unwrap();
        o.uid_store(&other.to_string(), "\\Deleted", true).await.unwrap();
        snip.lines(Some(|l| if l.starts_with("* SEARCH") { None } else { Some(l.replace("UIDPLUS", "XIDPLUS")) }));
        client::close(&a.id);
        assert!(client::delete_for_good(&a.id, INBOX, &[mine.uid], 0).await.is_err());
        snip.lines(None);
        client::close(&a.id);
        o.unselect().await;
        assert_eq!(o.status(INBOX).await.unwrap().0, 3);
        o.select(INBOX, true).await.unwrap();
        assert_eq!(o.uid_search("DELETED").await.unwrap(), [other]);
        o.logout().await;
    });
}

/// What you do without a connection is done on the server later, also when MailCtrl was restarted in between, and
/// not to other mail when the folder was made anew.
#[test]
#[ignore]
fn changes_without_a_connection() {
    use crate::data::pending;
    run(async {
        let mut o = wipe("A").await;
        let Some((a, snip)) = snipped("A").await else { return };
        fill(&mut o, INBOX, 1, 6).await;
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        let hs = cache::messages(&a.id, INBOX);
        snip.off(true);
        crate::actions::set_seen(vec![hs[0].clone()], true).await.unwrap();
        crate::actions::set_flagged(vec![hs[1].clone(), hs[0].clone()], true).await.unwrap();
        crate::actions::archive(vec![hs[2].clone()]).await.unwrap();
        crate::actions::delete(vec![hs[3].clone()]).await.unwrap();
        crate::actions::set_flagged(vec![hs[1].clone()], false).await.unwrap();
        assert!(crate::actions::refresh(&a.id, INBOX).await.is_err());
        assert!(crate::actions::empty_folder(&a.id, INBOX).await.is_err());
        assert_eq!(cache::messages(&a.id, INBOX).len(), 4, "gone from the list, the rest still there");
        assert_eq!(pending::of(&a.id).len(), 5);
        // Another program deletes one of them meanwhile, and new mail comes in.
        o.select(INBOX, true).await.unwrap();
        o.uid_store(&hs[3].uid.to_string(), "\\Deleted", true).await.unwrap();
        o.remove(&[hs[3].uid]).await.unwrap();
        fill(&mut o, INBOX, 7, 1).await;
        snip.off(false);
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        assert!(pending::of(&a.id).is_empty());
        let l = cache::messages(&a.id, INBOX);
        assert_eq!(l.len(), 5);
        assert!(l.iter().find(|h| h.uid == hs[0].uid).is_some_and(|h| h.seen && h.flagged));
        assert!(l.iter().find(|h| h.uid == hs[1].uid).is_some_and(|h| !h.flagged));
        o.unselect().await;
        assert_eq!(o.status("Archive").await.unwrap().0, 1);
        assert_eq!(o.status(&name("Trash")).await.unwrap().0, 0);
        // A folder deleted and made again has the same numbers for other mail.
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 20, 2).await;
        crate::actions::refresh(&a.id, "Work").await.unwrap();
        snip.off(true);
        crate::actions::delete(cache::messages(&a.id, "Work")).await.unwrap();
        o.command("DELETE Work").await.unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 30, 2).await;
        snip.off(false);
        crate::actions::refresh(&a.id, "Work").await.unwrap();
        assert_eq!(cache::messages(&a.id, "Work").len(), 2, "the new mail is left alone");
        wipe("A").await;
    });
}

/// A deletion the server refused, noticed in the background just before you empty the folder: you look again first,
/// also when the list was read again in between.
#[test]
#[ignore]
fn refused_before_emptying() {
    use crate::data::pending;
    run(async {
        let mut o = wipe("A").await;
        let Some((a, snip)) = snipped("A").await else { return };
        let trash = name("Trash");
        for (i, read_again) in [(0, false), (1, true)] {
            fill(&mut o, &trash, i * 3 + 1, 3).await;
            crate::actions::refresh(&a.id, &trash).await.unwrap();
            let hs = cache::messages(&a.id, &trash);
            assert_eq!(hs.len(), 3);
            snip.off(true);
            crate::actions::delete(vec![hs[0].clone()]).await.unwrap();
            snip.off(false);
            assert_eq!(pending::of(&a.id).len(), 1);
            snip.no(Some("STORE"));
            crate::actions::catch_up(&a.id).await.unwrap();
            snip.no(None);
            assert!(pending::of(&a.id).is_empty());
            if read_again {
                crate::actions::refresh(&a.id, &trash).await.unwrap();
            }
            assert!(crate::actions::empty_folder(&a.id, &trash).await.is_err(), "look again first ({read_again})");
            o.unselect().await;
            assert_eq!(o.status(&trash).await.unwrap().0, 3, "nothing is gone");
            crate::actions::refresh(&a.id, &trash).await.unwrap();
            assert_eq!(cache::messages(&a.id, &trash).len(), 3);
            crate::actions::empty_folder(&a.id, &trash).await.unwrap();
            o.unselect().await;
            assert_eq!(o.status(&trash).await.unwrap().0, 0);
        }
    });
}

/// A submission server for the tests that breaks off where it's told, and counts what it took.
struct FakeSmtp {
    port: u16,
    how: Arc<Mutex<&'static str>>,
    taken: Arc<Mutex<Vec<String>>>,
}

impl FakeSmtp {
    async fn new() -> FakeSmtp {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s = FakeSmtp { port: l.local_addr().unwrap().port(), how: Arc::new(Mutex::new("")), taken: Default::default() };
        let (how, taken) = (s.how.clone(), s.taken.clone());
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (how, taken) = (how.clone(), taken.clone());
                tokio::spawn(async move {
                    let (r, mut w) = c.into_split();
                    let mut r = BufReader::new(r);
                    let at = |x: &str| *how.lock().unwrap() == x;
                    if at("greeting") {
                        return;
                    }
                    let _ = w.write_all(b"220 hi\r\n").await;
                    loop {
                        let mut l = String::new();
                        if r.read_line(&mut l).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let word = l.split_whitespace().next().unwrap_or("").to_uppercase();
                        if at(&word) {
                            return;
                        }
                        let answer = match word.as_str() {
                            "EHLO" => "250-hi\r\n250 AUTH PLAIN\r\n",
                            "AUTH" => "235 ok\r\n",
                            "DATA" => {
                                let _ = w.write_all(b"354 go\r\n").await;
                                let mut text = String::new();
                                loop {
                                    let mut l = String::new();
                                    if r.read_line(&mut l).await.unwrap_or(0) == 0 || at("text") {
                                        return;
                                    }
                                    if l == ".\r\n" {
                                        break;
                                    }
                                    text.push_str(&l);
                                }
                                if at("busy") {
                                    let _ = w.write_all(b"451 try later\r\n").await;
                                    continue;
                                }
                                taken.lock().unwrap().push(text);
                                if at("answer") {
                                    return;
                                }
                                "250 taken\r\n"
                            }
                            _ => "250 ok\r\n",
                        };
                        let _ = w.write_all(answer.as_bytes()).await;
                    }
                });
            }
        });
        s
    }
}

/// The connection breaks at every step of sending: a message is never lost and never sent twice.
#[test]
#[ignore]
fn cut_while_sending() {
    use crate::actions::SendOutcome;
    use crate::data::{drafts, later};
    run(async {
        let mut o = wipe("A").await;
        let mut a = account("A");
        crate::actions::refresh_folders(&a.id).await.unwrap();
        a = accounts::get(&a.id).unwrap();
        let smtp = FakeSmtp::new().await;
        a.smtp = ServerConfig { host: "127.0.0.1".into(), port: smtp.port, security: Security::None, username: "a".into() };
        let _ = accounts::put(a.clone());
        let draft = |s: &str| {
            let d = drafts::Draft { account_id: a.id.clone(), to: vec![Address::new("", "bob@example.org")], subject: s.into(), body: "x\n".repeat(2000), ..Default::default() };
            assert!(drafts::save(&d));
            d
        };
        let sent = async |o: &mut Imap| {
            o.unselect().await;
            o.status(&name("Sent")).await.unwrap().0
        };
        // Before the end of the message: not sent. A refusal makes it a draft again.
        for how in ["greeting", "EHLO", "AUTH", "MAIL", "RCPT", "DATA", "busy"] {
            *smtp.how.lock().unwrap() = how;
            let d = draft(how);
            let r = crate::actions::send(d.clone(), vec![], None, None).await;
            if how == "busy" {
                assert!(r.is_err());
                assert_eq!(drafts::get(&d.id).map(|d| d.subject).as_deref(), Some(how));
                assert!(later::all().unwrap().is_empty());
            } else {
                // Without a connection it waits, and goes out by itself.
                assert!(matches!(r, Ok(SendOutcome::NoConnection)), "{how}");
                let i = later::items().unwrap().remove(0);
                assert!(drafts::get(&d.id).is_none() && i.waits == 1 && i.error.is_none() && !i.handed, "{how}");
                assert_eq!(crate::actions::take_back(&d.id).unwrap().subject, how);
            }
            // Sent later instead: tried again by itself, except when the server refuses it.
            crate::actions::send(d.clone(), vec![], None, Some(now_ms() - 1)).await.unwrap_or_else(|e| panic!("{e}"));
            assert!(drafts::get(&d.id).is_none());
            let failed = crate::bg::send_one(&d.id).await;
            let i = later::items().unwrap().remove(0);
            assert_eq!((failed.is_some(), i.error.is_some()), (how == "busy", how == "busy"), "{how}: {:?}", i.error);
            assert!(smtp.taken.lock().unwrap().is_empty(), "{how}");
            assert_eq!(crate::actions::take_back(&d.id).unwrap().subject, how);
            drafts::delete(&d.id);
        }
        assert_eq!(sent(&mut o).await, 0);
        // Right after it: maybe sent. Never again by itself, and you're told.
        *smtp.how.lock().unwrap() = "answer";
        let d = draft("answer");
        assert!(matches!(crate::actions::send(d.clone(), vec![], None, None).await, Ok(SendOutcome::Maybe(_))));
        assert!(later::items().unwrap()[0].error.is_some() && drafts::get(&d.id).is_none());
        assert!(crate::bg::send_one(&d.id).await.is_none());
        assert_eq!(smtp.taken.lock().unwrap().len(), 1);
        later::finish(&d.id, true, None);
        // It breaks while the text goes out: MailCtrl can't always tell how far it came.
        *smtp.how.lock().unwrap() = "text";
        let d = draft("text");
        match crate::actions::send(d.clone(), vec![], None, None).await {
            Ok(SendOutcome::Maybe(_) | SendOutcome::NoConnection) => assert!(later::finish(&d.id, true, None)),
            r => assert!(r.is_err() && drafts::get(&d.id).is_some()),
        }
        drafts::delete(&d.id);
        assert_eq!(smtp.taken.lock().unwrap().len(), 1);
        // MailCtrl ends during that time: the same after the next start.
        *smtp.how.lock().unwrap() = "";
        let d = draft("killed");
        crate::actions::send(d.clone(), vec![], None, Some(now_ms() - 1)).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(later::handing_over(&d.id));
        assert!(crate::bg::send_one(&d.id).await.is_some(), "you're told");
        assert_eq!(smtp.taken.lock().unwrap().len(), 1, "not sent again");
        // "Send now" sends it.
        crate::actions::send_now(&d.id);
        assert!(crate::bg::send_one(&d.id).await.is_none());
        assert_eq!((smtp.taken.lock().unwrap().len(), later::all().unwrap().len()), (2, 0));
        assert_eq!(sent(&mut o).await, 1);
        // The list got damaged, and with it what says that a message was sent, or was being handed over.
        for field in ["copy", "handed"] {
            let d = draft(field);
            crate::actions::send(d.clone(), vec![], None, Some(now_ms() - 1)).await.unwrap_or_else(|e| panic!("{e}"));
            let mut rows = serde_json::to_value(later::all().unwrap()).unwrap();
            rows[0][field] = "tru".into();
            let list = crate::data::secret::SealedJson::new("outbox");
            assert!(list.write(&rows));
            let v = later::settled().unwrap();
            assert!(v.len() == 1 && v[0].error.is_some(), "{field}");
            assert!(list.read_checked::<Vec<later::OutboxItem>>().unwrap() == (v, crate::data::intact::State::Good), "{field}: saved that way");
            assert!(crate::bg::send_one(&d.id).await.is_none());
            assert_eq!((smtp.taken.lock().unwrap().len(), sent(&mut o).await), (2, 1), "{field}: not sent");
            // The same when it's sent without having been looked at first.
            assert!(list.write(&rows));
            assert!(crate::bg::send_one(&d.id).await.is_none());
            assert_eq!(smtp.taken.lock().unwrap().len(), 2, "{field}");
            assert_eq!(crate::actions::take_back(&d.id).unwrap().subject, field);
            drafts::delete(&d.id);
        }
        // The copy for Sent: the connection to the other server breaks, once and for longer.
        wipe("B").await;
        let Some((_, snip)) = snipped("B").await else { return };
        let mut a = accounts::get(&a.id).unwrap();
        a.imap = ServerConfig { port: snip.port, security: Security::None, ..a.imap };
        let _ = accounts::put(a.clone());
        crate::actions::refresh(&a.id, INBOX).await.unwrap();
        for (n, how) in [Cut::Before, Cut::After].into_iter().enumerate() {
            snip.at("APPEND", how);
            let d = draft("copy");
            assert!(matches!(crate::actions::send(d, vec![], None, None).await, Ok(SendOutcome::Sent { copy_saved: true })));
            assert!(snip.used());
            assert_eq!(sent(&mut o).await, 2 + n as u32, "{how:?}");
        }
        snip.off(true);
        let d = draft("copy later");
        assert!(matches!(crate::actions::send(d.clone(), vec![], None, None).await, Ok(SendOutcome::Sent { copy_saved: true })));
        assert_eq!((later::items().unwrap().len(), later::all().unwrap().len()), (0, 1), "kept, but not among the messages to send");
        crate::bg::send_one(&d.id).await;
        assert_eq!(later::all().unwrap().len(), 1);
        snip.off(false);
        crate::bg::send_one(&d.id).await;
        assert_eq!((later::all().unwrap().len(), sent(&mut o).await, smtp.taken.lock().unwrap().len()), (0, 4, 5));
        wipe("A").await;
    });
}

fn same(l: &str) -> Option<String> {
    Some(l.to_string())
}

/// However a list of folders comes back, an ordinary delete never deletes for good: it goes to Trash, waits, or is left.
#[test]
#[ignore]
fn a_list_that_is_not_whole() {
    use crate::actions as act;
    use crate::data::pending;
    run(async {
        let Some((a, snip)) = snipped("A").await else { return };
        let trash = name("Trash");
        // How, whether it can be seen that it isn't whole.
        let cases: [(&str, fn(&str) -> Option<String>, bool); 5] = [
            ("empty", |l| if l.starts_with("* LIST ") { None } else { same(l) }, true),
            ("cut off after the inbox", |l| if l.starts_with("* LIST ") && !l.contains("INBOX") { None } else { same(l) }, false),
            ("a line that can't be read", |l| if l.starts_with("* LIST ") && l.contains("\\Trash") { Some("* LIST (\\Trash \"/ Tr\r\n".into()) } else { same(l) }, true),
            ("without the inbox and Trash", |l| if l.starts_with("* LIST ") && (l.contains("INBOX") || l.contains("\\Trash")) { None } else { same(l) }, true),
            ("without Trash", |l| if l.starts_with("* LIST ") && l.contains("\\Trash") { None } else { same(l) }, false),
        ];
        for (what, lines, seen) in cases {
            let mut o = wipe("A").await;
            fill(&mut o, INBOX, 1, 4).await;
            o.unselect().await;
            act::refresh_folders(&a.id).await.unwrap();
            assert_eq!(accounts::get(&a.id).unwrap().trash_folder, Some(trash.clone()));
            act::refresh(&a.id, INBOX).await.unwrap();
            snip.lines(Some(lines));
            // Trash is known: it stays known, and mail goes there.
            assert_eq!(act::refresh_folders(&a.id).await.is_err(), what == "empty", "{what}");
            assert_eq!(accounts::get(&a.id).unwrap().trash_folder, Some(trash.clone()), "{what}");
            assert!(act::delete(vec![cache::messages(&a.id, INBOX).remove(0)]).await.unwrap().is_empty());
            assert_eq!((o.status(INBOX).await.unwrap().0, o.status(&trash).await.unwrap().0), (3, 1), "{what}");
            // It isn't known.
            let forget = || assert!(accounts::remember(&a.id, |x| x.trash_folder = None));
            forget();
            let left = act::delete(vec![cache::messages(&a.id, INBOX).remove(0)]).await.unwrap();
            assert_eq!((o.status(INBOX).await.unwrap().0, o.status(&trash).await.unwrap().0), (3, 1), "{what}: nothing is deleted");
            if seen {
                assert!(left.is_empty() && pending::of(&a.id).len() == 1, "{what}: it waits");
                assert_eq!(cache::messages(&a.id, INBOX).len(), 2);
                // Only that one waits.
                act::set_flagged(vec![cache::messages(&a.id, INBOX).remove(0)], true).await.unwrap();
                act::refresh(&a.id, INBOX).await.unwrap();
                assert_eq!((pending::of(&a.id).len(), cache::messages(&a.id, INBOX).len()), (1, 2), "{what}");
                snip.lines(None);
                act::refresh(&a.id, INBOX).await.unwrap();
                assert!(pending::of(&a.id).is_empty());
                assert_eq!((o.status(INBOX).await.unwrap().0, o.status(&trash).await.unwrap().0), (2, 2), "{what}: Trash is back, nobody is asked");
                assert_eq!(act::take_no_trash(), 0);
                // It never gets whole: after three occasions it's back in its list, still on the server, and said once.
                forget();
                snip.lines(Some(lines));
                assert!(act::delete(vec![cache::messages(&a.id, INBOX).remove(0)]).await.unwrap().is_empty());
                for _ in 0..3 {
                    act::refresh(&a.id, INBOX).await.unwrap();
                    assert_eq!((pending::of(&a.id).len(), cache::messages(&a.id, INBOX).len()), (1, 1), "{what}: one occasion");
                }
                assert!(!pending::half_answered(&pending::of(&a.id)[0], now_ms() + 20 * 60_000), "{what}: the second");
                act::refresh(&a.id, INBOX).await.unwrap();
                assert_eq!((pending::of(&a.id).len(), cache::messages(&a.id, INBOX).len(), o.status(INBOX).await.unwrap().0), (0, 2, 2), "{what}: the third");
                assert_eq!((act::take_given_up(), act::take_given_up(), act::take_no_trash()), (1, 0, 0));
                snip.lines(None);
            } else {
                assert!(left.len() == 1 && pending::of(&a.id).is_empty(), "{what}: you're asked");
                assert_eq!(cache::messages(&a.id, INBOX).len(), 3, "{what}: it's still in the list");
                // Deleted without a connection: back in the list, and said once.
                snip.off(true);
                for h in cache::messages(&a.id, INBOX).into_iter().take(2) {
                    assert!(act::delete(vec![h]).await.unwrap().is_empty());
                }
                assert_eq!(cache::messages(&a.id, INBOX).len(), 1);
                snip.off(false);
                act::refresh(&a.id, INBOX).await.unwrap();
                assert!(pending::of(&a.id).is_empty());
                assert_eq!((cache::messages(&a.id, INBOX).len(), o.status(INBOX).await.unwrap().0), (3, 3), "{what}");
                assert_eq!((act::take_no_trash(), act::take_no_trash()), (2, 0));
                // You said so: only that one.
                act::delete_for_good(left).await.unwrap();
                assert_eq!((o.status(INBOX).await.unwrap().0, o.status(&trash).await.unwrap().0), (2, 1), "{what}");
                snip.lines(None);
            }
            client::close(&a.id);
        }
        // A Trash that refuses: everything stays, and it's said.
        let mut o = wipe("A").await;
        fill(&mut o, INBOX, 1, 2).await;
        o.unselect().await;
        act::refresh_folders(&a.id).await.unwrap();
        act::refresh(&a.id, INBOX).await.unwrap();
        for old in [false, true] {
            snip.old.store(old, Ordering::SeqCst);
            client::close(&a.id);
            snip.no(Some(if old { "COPY" } else { "MOVE" }));
            assert!(act::delete(vec![cache::messages(&a.id, INBOX).remove(0)]).await.is_err());
            snip.no(None);
            assert_eq!((o.status(INBOX).await.unwrap().0, cache::messages(&a.id, INBOX).len()), (2, 2), "without MOVE: {old}");
        }
        // A known Trash that is gone from the server: the one that is there now is found.
        for old in [false, true] {
            snip.old.store(old, Ordering::SeqCst);
            client::close(&a.id);
            assert!(accounts::remember(&a.id, |x| x.trash_folder = Some(name("Gone"))));
            let before = o.status(&trash).await.unwrap().0;
            assert!(act::delete(vec![cache::messages(&a.id, INBOX).remove(0)]).await.unwrap().is_empty());
            assert_eq!(o.status(&trash).await.unwrap().0, before + 1, "without MOVE: {old}");
            assert_eq!(accounts::get(&a.id).unwrap().trash_folder, Some(trash.clone()));
        }
        snip.old.store(false, Ordering::SeqCst);
        wipe("A").await;
    });
}

/// An answer without the number of messages, without the folder's numbering or with messages missing says nothing about
/// what is gone.
#[test]
#[ignore]
fn answers_that_are_not_whole() {
    use crate::actions as act;
    use crate::data::pending;
    run(async {
        let mut o = wipe("A").await;
        let Some((a, snip)) = snipped("A").await else { return };
        fill(&mut o, INBOX, 1, 3).await;
        o.command("CREATE Work").await.unwrap();
        fill(&mut o, "Work", 10, 2).await;
        o.unselect().await;
        crate::mail::store::set_enabled(true);
        act::refresh_folders(&a.id).await.unwrap();
        act::refresh(&a.id, INBOX).await.unwrap();
        let uids: Vec<u32> = cache::messages(&a.id, INBOX).iter().map(|h| h.uid).collect();
        client::prefetch(&a.id, INBOX, cache::messages(&a.id, INBOX)).await;
        let kept = || uids.iter().filter(|u| crate::mail::store::has(&a.id, INBOX, **u)).count();
        assert_eq!(kept(), 3);
        let cases: [(&str, fn(&str) -> Option<String>, bool); 3] = [
            ("without EXISTS", |l| if l.ends_with(" EXISTS\r\n") { None } else { same(l) }, true),
            ("without UIDVALIDITY", |l| if l.contains("[UIDVALIDITY") { None } else { same(l) }, true),
            ("one message missing", |l| if l.starts_with("* 2 FETCH ") { None } else { same(l) }, false),
        ];
        for (what, lines, fails) in cases {
            client::close(&a.id);
            tokio::time::sleep(Duration::from_millis(300)).await;
            // Something that waits.
            snip.off(true);
            act::set_flagged(vec![cache::messages(&a.id, INBOX).remove(0)], true).await.unwrap();
            snip.off(false);
            snip.lines(Some(lines));
            assert_eq!(act::refresh(&a.id, INBOX).await.is_err(), fails, "{what}");
            assert_eq!((cache::messages(&a.id, INBOX).len(), kept()), (3, 3), "{what}");
            assert_eq!(pending::of(&a.id).len(), fails as usize, "{what}: it still waits");
            snip.lines(None);
            act::refresh(&a.id, INBOX).await.unwrap();
            assert!(pending::of(&a.id).is_empty() && cache::messages(&a.id, INBOX)[0].flagged, "{what}");
        }
        // One that is really gone goes.
        o.select(INBOX, true).await.unwrap();
        o.remove(&uids[..1]).await.unwrap();
        o.unselect().await;
        act::refresh(&a.id, INBOX).await.unwrap();
        assert_eq!((cache::messages(&a.id, INBOX).len(), kept()), (2, 2));
        // How many are in a folder isn't said: that isn't none.
        client::close(&a.id);
        snip.lines(Some(|l| if l.starts_with("* STATUS ") { None } else { same(l) }));
        assert!(client::count_in(&a.id, "Work").await.is_err());
        assert!(act::delete_folder(&a.id, "Work", 0).await.is_err() && act::delete_folder(&a.id, "Work", 2).await.is_err());
        snip.lines(None);
        assert!(o.list().await.unwrap().0.iter().any(|e| e.name == "Work"));
        crate::mail::store::set_enabled(false);
        wipe("A").await;
    });
}

/// The server's list of filter scripts leaves out MailCtrl's own: its rules aren't written over.
#[test]
#[ignore]
fn filters_missing_from_the_list() {
    use crate::actions as act;
    use crate::data::filters::{Field, Filters, Op, Rule, SCRIPT, When};
    if std::env::var("MAILCTRL_SRV_SIEVE").is_err() {
        return println!("skipped: MAILCTRL_SRV_SIEVE isn't set");
    }
    run(async {
        let Some((mut a, _imap)) = snipped("A").await else { return };
        let snip = Snip::new(port("SIEVE")).await;
        a.sieve_port = snip.port;
        let _ = accounts::put(a.clone());
        let direct = async || {
            let mut b = a.clone();
            b.sieve_port = port("SIEVE");
            crate::mail::sieve::Sieve::connect(&b, &user("A").1).await.unwrap()
        };
        let clean = async || {
            let mut s = direct().await;
            s.activate("").await.unwrap();
            let _ = s.delete(SCRIPT).await;
            s.logout().await;
        };
        clean().await;
        let rule = |text: &str| Rule { flagged: true, when: vec![When { field: Field::Subject, op: Op::Contains, text: text.into() }], ..Default::default() };
        let one = Filters { rules: vec![rule("one")], ..Default::default() };
        act::save_filters(&a.id, &Filters::default(), one.clone()).await.unwrap();
        snip.lines(Some(|l| if l.starts_with('"') && l.contains("ailctrl") || l.starts_with("\"MailCtrl") { None } else { same(l) }));
        println!("the list: {:?}", direct().await.list().await);
        assert!(act::filters(&a.id).await.is_err());
        assert!(act::save_filters(&a.id, &Filters::default(), Filters { rules: vec![rule("two")], ..Default::default() }).await.is_err());
        snip.lines(None);
        assert_eq!(act::filters(&a.id).await.unwrap().filters.rules, one.rules);
        clean().await;
    });
}

// ------------------------------------------------------------------ 8. filters on the server

/// Rules made in MailCtrl work for mail that's really delivered, next to a script that was there already.
#[test]
#[ignore]
fn filters() {
    use crate::actions as act;
    use crate::data::filters::{Away, Field, Filters, Op, Rule, SCRIPT, When};
    if std::env::var("MAILCTRL_SRV_SIEVE").is_err() {
        return println!("skipped: MAILCTRL_SRV_SIEVE isn't set");
    }
    run(async {
        let mut o = wipe("A").await;
        let mut ob = wipe("B").await;
        let mut a = account("A");
        a.sieve_port = port("SIEVE");
        let _ = accounts::put(a.clone());
        // As it was before: nothing in use, nothing there.
        let clean = async || {
            for (n, _) in act::filters(&a.id).await.unwrap().others {
                act::delete_filter_script(&a.id, &n).await.unwrap();
            }
            let mut s = crate::mail::sieve::Sieve::connect(&a, &user("A").1).await.unwrap();
            s.activate("").await.unwrap();
            let _ = s.delete(SCRIPT).await;
            s.logout().await;
        };
        clean().await;
        let start = act::filters(&a.id).await.unwrap();
        assert!(start.filters.rules.is_empty() && start.others.is_empty());
        assert!(["fileinto", "imap4flags", "include", "vacation"].iter().all(|e| start.can.iter().any(|c| c == e)), "{:?}", start.can);
        o.command("CREATE \"Re&AOc-us\"").await.unwrap();
        // A script from another program, with a name and a text that need care.
        let old = "require \"imap4flags\"; # Größe {5}\r\nif header :contains \"subject\" \"old\" { addflag \"\\\\Flagged\"; }\r\n";
        act::save_filter_script(&a.id, "my \"old\" one", old).await.unwrap();
        assert_eq!(act::filter_script(&a.id, "my \"old\" one").await.unwrap(), old);
        act::use_filter_script(&a.id, "my \"old\" one", true).await.unwrap();
        // A mistake is refused with the server's own words, and what was there stays.
        let e = act::save_filter_script(&a.id, "my \"old\" one", "if nonsense {").await.unwrap_err();
        println!("a mistake: {}", e.message());
        assert_eq!(act::filter_script(&a.id, "my \"old\" one").await.unwrap(), old);

        let rule = |field, op, text: &str| Rule { when: vec![When { field, op, text: text.into() }], ..Default::default() };
        let mut f = start.filters;
        f.rules = vec![
            Rule { folder: "Reçus".into(), seen: true, ..rule(Field::Subject, Op::Contains, "facture É") },
            Rule { folder: name("Trash"), ..rule(Field::From, Op::Is, "nobody@example.org") },
            Rule { folder: name("Junk"), on: false, ..rule(Field::Subject, Op::Contains, "stays") },
            Rule { flagged: true, stop: false, ..rule(Field::To, Op::Contains, &a.email) },
        ];
        f.away = Away { on: true, subject: "Afwezig – été".into(), text: format!("Back on Monday.\n.\nAlice \"A\"\n{}", crate::mail::now_ms()) }; // new every time: the same one goes out once a week
        let nothing = Filters::default();
        act::save_filters(&a.id, &nothing, f.clone()).await.unwrap();
        // Another phone that hadn't seen these yet doesn't write over them.
        assert!(act::save_filters(&a.id, &nothing, nothing.clone()).await.is_err());
        let now = act::filters(&a.id).await.unwrap();
        assert_eq!(now.filters.rules, f.rules);
        assert_eq!(now.others, [("my \"old\" one".to_string(), true)], "still in use, after ours");
        assert!(now.active && !now.changed);
        // The other script out of use and back in, with our rules staying in use.
        act::use_filter_script(&a.id, "my \"old\" one", false).await.unwrap();
        let now = act::filters(&a.id).await.unwrap();
        assert!(now.active && !now.others[0].1 && now.filters.rules == f.rules);
        act::use_filter_script(&a.id, "my \"old\" one", true).await.unwrap();
        assert!(act::filters(&a.id).await.unwrap().others[0].1);

        let b = account("B");
        let mut b2 = b.clone();
        b2.smtp = cfg("SMTPS", Security::Ssl, "B");
        let _ = accounts::put(b2);
        for subject in ["La facture É 12", "This stays", "Something else"] {
            client::send(&b.id, &OutgoingMessage { to: vec![Address::new("", &a.email)], subject: subject.into(), body: "x".into(), ..Default::default() }).await.unwrap();
        }
        let got = async |f: &str| {
            let _ = act::refresh(&a.id, f).await;
            subjects(&a, f)
        };
        eventually("delivered", async || got(INBOX).await.len() == 2 && got("Re&AOc-us").await.len() == 1).await;
        assert!(cache::messages(&a.id, "Re&AOc-us")[0].seen);
        let inbox = cache::messages(&a.id, INBOX);
        assert!(inbox.iter().all(|h| h.flagged && !h.seen), "{inbox:?}");
        // The answer while away, once.
        ob.unselect().await;
        eventually("an answer", async || ob.status(INBOX).await.unwrap().0 > 0).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        act::refresh(&b.id, INBOX).await.unwrap();
        let answers = cache::messages(&b.id, INBOX);
        assert_eq!(answers.iter().map(|h| h.subject.as_str()).collect::<Vec<_>>(), ["Afwezig – été"]);
        let text = client::open(&b.id, INBOX, answers[0].uid, false, Some(answers[0].clone())).await.unwrap().text.unwrap();
        assert!(text.contains("Back on Monday.\n.\nAlice \"A\"") || text.contains("Back on Monday.\r\n.\r\nAlice \"A\""), "{text:?}");

        // Changed by another program: shown as text, never written over by itself.
        let mine = act::filter_script(&a.id, SCRIPT).await.unwrap();
        act::save_filter_script(&a.id, SCRIPT, &format!("{mine}\r\n# by hand\r\nkeep;\r\n")).await.unwrap();
        let now = act::filters(&a.id).await.unwrap();
        assert!(now.changed && now.others.iter().any(|(n, on)| n == SCRIPT && *on));
        assert!(act::save_filters(&a.id, &nothing, nothing.clone()).await.is_err());
        // Deleting one that's in use.
        act::delete_filter_script(&a.id, "my \"old\" one").await.unwrap();
        // A wrong password, and a port without a filter service.
        clean().await;
        assert!(act::filters(&a.id).await.unwrap().others.is_empty());
        assert!(matches!(crate::mail::sieve::Sieve::connect(&a, "wrong").await, Err(MailError::Auth(_) | MailError::Refused(_))));
        a.sieve_port = 1;
        let _ = accounts::put(a.clone());
        assert!(act::filters(&a.id).await.unwrap_err().is_net());
        wipe("A").await;
        wipe("B").await;
    });
}

const INBOX: &str = "INBOX";
