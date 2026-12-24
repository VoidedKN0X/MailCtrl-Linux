// SPDX-License-Identifier: GPL-3.0-only
//! ManageSieve (RFC 5804): the filter scripts on the mail server. The same rules as for mail itself: encrypted
//! (STARTTLS), unless the account's incoming mail isn't either; the certificates you trust for the account; plain
//! password sign-in.

use std::time::Duration;

use super::net::{self, Conn, Wire};
use super::{MailError, Security, auth_error};
use crate::data::accounts::Account;
use crate::i18n::{f, t};

/// Where servers listen for it.
pub const PORT: u16 = 4190;
/// The largest script (or other answer) read.
const MAX: usize = 1024 * 1024;

pub struct Sieve {
    conn: Conn,
    caps: Vec<(String, String)>,
}

/// One line of an answer: its words, with quoted strings and literals taken apart.
type Words = Vec<String>;

/// NO with what the server says is wrong, or the connection.
enum Refused {
    No(String),
    Mail(MailError),
}

impl From<MailError> for Refused {
    fn from(e: MailError) -> Self {
        Refused::Mail(e)
    }
}

impl From<Refused> for MailError {
    fn from(r: Refused) -> Self {
        match r {
            Refused::No(text) => MailError::other(f("The server said: {text}", &[("text", &text.trim())])),
            Refused::Mail(e) => e,
        }
    }
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n', '\0'], " "))
}

impl Sieve {
    /// Signs in to the filter service of [a]'s incoming mail server.
    pub async fn connect(a: &Account, password: &str) -> Result<Sieve, MailError> {
        let host = &a.imap.host;
        let tcp = net::tcp(host, a.sieve_port).await?;
        let mut s = Sieve { conn: Conn::new(Wire::Plain(tcp), Duration::from_secs(30)), caps: vec![] };
        s.greeting().await?;
        if s.cap("STARTTLS").is_some() {
            s.cmd("STARTTLS").await?;
            s.conn.upgrade(host, &a.trusted_certs).await?;
            s.greeting().await?;
        } else if a.imap.security != Security::None {
            return Err(MailError::other(t("The filter service of this server has no encryption, so MailCtrl doesn't sign in to it.")));
        }
        use base64::Engine;
        let token = base64::engine::general_purpose::STANDARD.encode(format!("\0{}\0{password}", a.imap.username));
        s.conn.send(format!("AUTHENTICATE \"PLAIN\" \"{token}\"\r\n").as_bytes()).await?;
        match s.answer().await {
            Ok(_) => {}
            Err(Refused::No(text)) => return Err(auth_error(&text)),
            Err(Refused::Mail(e)) => return Err(e),
        }
        Ok(s)
    }

    /// What the server says it can do, sent by itself at the start and after STARTTLS.
    async fn greeting(&mut self) -> Result<(), MailError> {
        self.caps = self.answer().await?.into_iter().filter_map(|w| Some((w.first()?.to_uppercase(), w.get(1).cloned().unwrap_or_default()))).collect();
        Ok(())
    }

    fn cap(&self, name: &str) -> Option<&str> {
        self.caps.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The Sieve extensions the server has ("fileinto", "vacation", …).
    pub fn extensions(&self) -> Vec<String> {
        self.cap("SIEVE").unwrap_or_default().split_whitespace().map(str::to_lowercase).collect()
    }

    async fn literal(&mut self, n: usize) -> Result<String, MailError> {
        if n > MAX {
            return Err(MailError::dropped());
        }
        while self.conn.buf.len() < n {
            self.conn.fill().await?;
        }
        let b: Vec<u8> = self.conn.buf.drain(..n).collect();
        Ok(String::from_utf8_lossy(&b).to_string())
    }

    /// One line of the answer; a string can be a literal, which the line then goes on after.
    async fn words(&mut self) -> Result<Words, MailError> {
        let mut out = vec![];
        let mut size = 0;
        loop {
            let line = self.conn.line().await?;
            size += line.len();
            let mut literal = None;
            let mut it = line.chars().peekable();
            while let Some(c) = it.next() {
                match c {
                    ' ' => {}
                    '"' => {
                        let mut s = String::new();
                        while let Some(c) = it.next() {
                            match c {
                                '"' => break,
                                '\\' => s.extend(it.next()),
                                c => s.push(c),
                            }
                        }
                        out.push(s);
                    }
                    '{' => literal = it.by_ref().take_while(|c| *c != '}').collect::<String>().trim_end_matches('+').parse::<usize>().ok(),
                    c => {
                        let mut s = c.to_string();
                        // A code like (WARNINGS) or (QUOTA/MAXSCRIPTS) stays one word.
                        let code = c == '(';
                        while let Some(&n) = it.peek() {
                            if n == ' ' && !code {
                                break;
                            }
                            s.push(n);
                            it.next();
                            if n == ')' && code {
                                break;
                            }
                        }
                        out.push(s);
                    }
                }
            }
            match literal {
                Some(n) => {
                    size += n;
                    if size > MAX {
                        return Err(MailError::dropped());
                    }
                    out.push(self.literal(n).await?);
                }
                None => return Ok(out),
            }
        }
    }

    /// The lines before OK.
    async fn answer(&mut self) -> Result<Vec<Words>, Refused> {
        let mut out: Vec<Words> = vec![];
        loop {
            let first_quoted = {
                while self.conn.buf.is_empty() {
                    self.conn.fill().await?;
                }
                matches!(self.conn.buf[0], b'"' | b'{')
            };
            let w = self.words().await?;
            if !first_quoted {
                let text = w.iter().skip(1).rfind(|x| !x.starts_with('(')).cloned().unwrap_or_default();
                match w.first().map(|x| x.to_uppercase()).as_deref() {
                    Some("OK") => return Ok(out),
                    Some("NO") => return Err(Refused::No(text)),
                    Some("BYE") => return Err(Refused::Mail(if text.is_empty() { MailError::dropped() } else { MailError::Net { msg: text, never_connected: false } })),
                    _ => {}
                }
            }
            out.push(w);
            if out.len() > 10_000 {
                return Err(MailError::dropped().into());
            }
        }
    }

    async fn cmd(&mut self, c: &str) -> Result<Vec<Words>, Refused> {
        self.conn.send(format!("{c}\r\n").as_bytes()).await?;
        self.answer().await
    }

    /// The scripts, and whether each is the one in use.
    pub async fn list(&mut self) -> Result<Vec<(String, bool)>, MailError> {
        Ok(self.cmd("LISTSCRIPTS").await?.into_iter().filter(|w| !w.is_empty()).map(|w| (w[0].clone(), w.get(1).is_some_and(|x| x.eq_ignore_ascii_case("ACTIVE")))).collect())
    }

    pub async fn get(&mut self, name: &str) -> Result<String, MailError> {
        Ok(self.cmd(&format!("GETSCRIPT {}", quote(name))).await?.into_iter().next().and_then(|w| w.into_iter().next()).unwrap_or_default())
    }

    /// Keeps [text] as [name]. The server checks it first and says what's wrong with it.
    pub async fn put(&mut self, name: &str, text: &str) -> Result<(), MailError> {
        let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let mut b = format!("PUTSCRIPT {} {{{}+}}\r\n", quote(name), text.len()).into_bytes();
        b.extend_from_slice(text.as_bytes());
        b.extend_from_slice(b"\r\n");
        self.conn.send(&b).await?;
        self.answer().await?;
        Ok(())
    }

    /// Puts [name] in use, and any other out of it; "" for none.
    pub async fn activate(&mut self, name: &str) -> Result<(), MailError> {
        self.cmd(&format!("SETACTIVE {}", quote(name))).await?;
        Ok(())
    }

    /// Only one that isn't in use can be deleted.
    pub async fn delete(&mut self, name: &str) -> Result<(), MailError> {
        self.cmd(&format!("DELETESCRIPT {}", quote(name))).await?;
        Ok(())
    }

    pub async fn logout(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(3), self.cmd("LOGOUT")).await;
    }
}
