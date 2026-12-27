// SPDX-License-Identifier: GPL-3.0-only
//! A small SMTP submission client (RFC 5321, 6409): SSL/TLS or STARTTLS (required, never optional), AUTH
//! PLAIN or LOGIN, then the message. The greeting names "[127.0.0.1]" instead of the phone's name.

use std::time::Duration;

use super::net::{self, Conn, Wire};
use super::{MailError, Security, ServerConfig, auth_error, refused_error};
use crate::i18n::{f, t};

/// A server that doesn't do TLS the way it's set won't do it later either: said, rather than tried again.
fn refused(e: MailError) -> MailError {
    if e == net::tls_error() { MailError::other(e.message()) } else { e }
}

pub struct Smtp {
    conn: Conn,
    ext: Vec<String>,
}

struct Reply {
    code: u16,
    text: String,
}

impl Smtp {
    /// Connects, says hello, switches to TLS when asked, and signs in.
    pub async fn connect(cfg: &ServerConfig, pinned: &[String], password: &str) -> Result<Smtp, MailError> {
        let tcp = net::tcp(&cfg.host, cfg.port).await?;
        let wire = match cfg.security {
            Security::Ssl => Wire::Tls(net::tls(tcp, &cfg.host, pinned).await.map_err(refused)?),
            _ => Wire::Plain(tcp),
        };
        let mut s = Smtp { conn: Conn::new(wire, Duration::from_secs(30)), ext: vec![] };
        let hello = s.reply().await?;
        if hello.code != 220 {
            return Err(MailError::Net { msg: hello.text, never_connected: true });
        }
        s.ehlo().await?;
        if cfg.security == Security::StartTls {
            if !s.has("STARTTLS") {
                return Err(MailError::other(t("The server doesn't offer STARTTLS. Pick SSL/TLS or another port.")));
            }
            let r = s.cmd("STARTTLS").await?;
            if r.code != 220 {
                return Err(MailError::other(t("The server doesn't offer STARTTLS. Pick SSL/TLS or another port.")));
            }
            s.conn.upgrade(&cfg.host, pinned).await.map_err(refused)?;
            s.ehlo().await?;
        }
        s.login(&cfg.username, password).await?;
        Ok(s)
    }

    fn has(&self, ext: &str) -> bool {
        self.ext.iter().any(|e| e.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case(ext)))
    }

    fn auth_methods(&self) -> Vec<String> {
        self.ext
            .iter()
            .filter(|e| e.to_uppercase().starts_with("AUTH ") || e.to_uppercase().starts_with("AUTH="))
            .flat_map(|e| e[5..].split_whitespace().map(|m| m.to_uppercase()).collect::<Vec<_>>())
            .collect()
    }

    async fn ehlo(&mut self) -> Result<(), MailError> {
        let r = self.cmd("EHLO [127.0.0.1]").await?;
        if r.code != 250 {
            let r2 = self.cmd("HELO [127.0.0.1]").await?;
            if r2.code != 250 {
                return Err(MailError::other(r2.text));
            }
            self.ext.clear();
            return Ok(());
        }
        self.ext = r.text.lines().skip(1).map(|l| l.trim().to_string()).collect();
        Ok(())
    }

    async fn login(&mut self, user: &str, password: &str) -> Result<(), MailError> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let methods = self.auth_methods();
        if methods.is_empty() {
            // A server that needs no sign-in (some local relays).
            return Ok(());
        }
        let r = if methods.iter().any(|m| m == "PLAIN") {
            let token = b64.encode(format!("\0{user}\0{password}"));
            self.cmd(&format!("AUTH PLAIN {token}")).await?
        } else if methods.iter().any(|m| m == "LOGIN") {
            let r1 = self.cmd("AUTH LOGIN").await?;
            if r1.code != 334 {
                return Err(auth_error(&r1.text));
            }
            let r2 = self.cmd(&b64.encode(user)).await?;
            if r2.code != 334 {
                return Err(auth_error(&r2.text));
            }
            self.cmd(&b64.encode(password)).await?
        } else {
            return Err(auth_error(""));
        };
        if r.code == 235 {
            Ok(())
        } else if r.code / 100 == 4 {
            // A problem for now (RFC 4954), not a wrong password.
            Err(MailError::other(f("The server said: {text}", &[("text", &r.text)])))
        } else if r.code == 535 {
            Err(refused_error(&r.text))
        } else {
            Err(auth_error(&r.text))
        }
    }

    async fn reply(&mut self) -> Result<Reply, MailError> {
        let mut text = String::new();
        loop {
            let line = self.conn.line().await?;
            let code: u16 = line.get(..3).and_then(|c| c.parse().ok()).unwrap_or(0);
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line.get(4..).unwrap_or(""));
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok(Reply { code, text });
            }
        }
    }

    async fn cmd(&mut self, c: &str) -> Result<Reply, MailError> {
        self.conn.send(format!("{c}\r\n").as_bytes()).await?;
        self.reply().await
    }

    /// Sends [data] (CRLF line ends) from [from] to [to]. A refusal is reported with what the server said. A
    /// message only counts once the line that ends it is there: a connection that breaks before that is safe to
    /// try again ([MailError::never_connected]), one that breaks after it is [MailError::MaybeSent].
    /// [handing_over] is called right before that line goes out; when it says false, it doesn't go out.
    pub async fn send(&mut self, from: &str, to: &[String], data: &[u8], handing_over: impl FnOnce() -> bool) -> Result<(), MailError> {
        self.send_text(from, to, data).await.map_err(MailError::not_sent)?;
        if !handing_over() {
            // Closed without that line, the server drops what it has.
            return Err(MailError::other(t("MailCtrl couldn't write to this phone's storage, so it stopped before the message went out")));
        }
        let r = async {
            self.conn.send(b".\r\n").await?;
            self.reply().await
        }
        .await
        .map_err(|e| if e.is_net() { MailError::MaybeSent } else { e })?;
        if r.code / 100 != 2 {
            return Err(MailError::other(r.text));
        }
        Ok(())
    }

    async fn send_text(&mut self, from: &str, to: &[String], data: &[u8]) -> Result<(), MailError> {
        let size = if self.has("SIZE") { format!(" SIZE={}", data.len()) } else { String::new() };
        // Addresses with other letters than a-z (RFC 6531) only when the server says it can pass them on.
        let other = std::iter::once(from).chain(to.iter().map(|x| x.as_str())).find(|a| !a.is_ascii());
        let utf8 = match other {
            None => "",
            Some(_) if self.has("SMTPUTF8") => " SMTPUTF8",
            Some(a) => return Err(MailError::other(f("Your mail server can't send to or from an address with letters like these: {address}", &[("address", &a)]))),
        };
        let r = self.cmd(&format!("MAIL FROM:<{from}>{size}{utf8}")).await?;
        if r.code != 250 {
            return Err(MailError::other(r.text));
        }
        for rcpt in to {
            let r = self.cmd(&format!("RCPT TO:<{rcpt}>")).await?;
            if r.code != 250 && r.code != 251 {
                return Err(MailError::other(format!("{rcpt}: {}", r.text)));
            }
        }
        let r = self.cmd("DATA").await?;
        if r.code != 354 {
            return Err(MailError::other(r.text));
        }
        let mut out = Vec::with_capacity(data.len() + data.len() / 50 + 8);
        let mut at_line_start = true;
        for &b in data {
            if at_line_start && b == b'.' {
                out.push(b'.');
            }
            out.push(b);
            at_line_start = b == b'\n';
        }
        if !out.ends_with(b"\r\n") {
            out.extend_from_slice(b"\r\n");
        }
        self.conn.timeout = Duration::from_secs(120);
        self.conn.send(&out).await
    }

    pub async fn quit(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(3), self.cmd("QUIT")).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A stand-in server that takes everything; returns the commands it got.
    async fn talk(offers: &'static str, to: &str, noted: bool) -> (Result<(), MailError>, Vec<String>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (r, mut w) = l.accept().await.unwrap().0.into_split();
            let (mut lines, mut got, mut data) = (BufReader::new(r).lines(), vec![], false);
            w.write_all(b"220 test\r\n").await.unwrap();
            while let Ok(Some(c)) = lines.next_line().await {
                let answer = match c.as_str() {
                    "." => { data = false; "250 taken\r\n".to_string() }
                    _ if data => continue,
                    "DATA" => { data = true; "354 go\r\n".into() }
                    "QUIT" => "221 bye\r\n".into(),
                    x if x.starts_with("EHLO") => format!("250-test\r\n{offers}250 SIZE 1000000\r\n"),
                    _ => "250 ok\r\n".into(),
                };
                got.push(c);
                if w.write_all(answer.as_bytes()).await.is_err() {
                    break;
                }
            }
            got
        });
        let cfg = ServerConfig { host: "127.0.0.1".into(), port, security: Security::None, username: "a".into() };
        let mut s = Smtp::connect(&cfg, &[], "b").await.unwrap();
        let r = s.send("alice@example.org", &[to.to_string()], b"Subject: x\r\n\r\nhi\r\n", || noted).await;
        s.quit().await;
        (r, server.await.unwrap())
    }

    #[test]
    fn letters_beyond_ascii_only_when_offered() {
        crate::rt::rt().block_on(async {
            let mail = |v: &[String]| v.iter().find(|c| c.starts_with("MAIL")).cloned();
            let (r, got) = talk("250-SMTPUTF8\r\n", "jürgen@example.org", true).await;
            assert!(r.is_ok());
            assert!(mail(&got).unwrap().ends_with(" SMTPUTF8"), "{got:?}");
            // An ordinary address doesn't ask for it.
            let (r, got) = talk("250-SMTPUTF8\r\n", "bob@example.org", true).await;
            assert!(r.is_ok() && !mail(&got).unwrap().contains("SMTPUTF8"), "{got:?}");
            // Not offered: said so, and nothing was sent.
            let (r, got) = talk("", "jürgen@example.org", true).await;
            assert!(matches!(&r, Err(MailError::Other(m)) if m.contains("jürgen@example.org")), "{r:?}");
            assert!(mail(&got).is_none(), "{got:?}");
            // It can't be noted that it's being handed over: the line that ends it never goes out.
            let (r, got) = talk("", "bob@example.org", false).await;
            assert!(matches!(&r, Err(MailError::Other(_))) && got.iter().any(|c| c == "DATA") && !got.iter().any(|c| c == "."), "{r:?} {got:?}");
        });
    }
}
