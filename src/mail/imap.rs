// SPDX-License-Identifier: GPL-3.0-only
//! A small IMAP4rev1 client (RFC 3501) with the extensions MailCtrl uses: IDLE, MOVE, UIDPLUS,
//! COMPRESS=DEFLATE and SPECIAL-USE. Responses are framed here (lines and literals) and parsed with
//! imap-proto into owned values.

use std::collections::HashSet;
use std::time::Duration;

use imap_proto::{AttributeValue, BodyStructure, MailboxDatum, Response, ResponseCode, Status, StatusAttribute};

use super::net::{self, Conn, Wire};
use super::{MailError, Security, ServerConfig, auth_error, refused_error};
use crate::i18n::{f, t};

/// One part of a message's structure (BODYSTRUCTURE), owned.
#[derive(Clone, Debug, Default)]
pub struct Part {
    /// "text/plain", lower case.
    pub ctype: String,
    pub params: Vec<(String, String)>,
    pub id: Option<String>,
    pub encoding: String,
    pub size: u32,
    pub disposition: Option<String>,
    pub disp_params: Vec<(String, String)>,
    pub children: Vec<Part>,
    /// The message inside a message/rfc822 part.
    pub nested: Option<Box<Part>>,
}

impl Part {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn disp_param(&self, name: &str) -> Option<&str> {
        self.disp_params.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn is_multipart(&self) -> bool {
        self.ctype.starts_with("multipart/")
    }
}

/// What a FETCH answer carried, owned.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct Fetched {
    pub seq: u32,
    pub uid: Option<u32>,
    pub flags: Option<Vec<String>>,
    pub size: Option<u32>,
    pub internal_date: Option<String>,
    pub structure: Option<Part>,
    /// BODY[HEADER.FIELDS (...)] or BODY[HEADER].
    pub header: Option<Vec<u8>>,
    /// BODY[] (the whole message).
    pub whole: Option<Vec<u8>>,
    /// BODY[1.2] and the like: (section, bytes).
    pub sections: Vec<(String, Vec<u8>)>,
}

impl Fetched {
    pub fn has_flag(&self, f: &str) -> bool {
        self.flags.as_ref().is_some_and(|l| l.iter().any(|x| x.eq_ignore_ascii_case(f)))
    }
}

#[derive(Clone, Debug)]
pub struct ListEntry {
    pub name: String,
    pub delimiter: Option<String>,
    /// Lower case, with the backslash: "\\noselect", "\\sent".
    pub attributes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Selected {
    pub name: String,
    pub writable: bool,
    pub exists: u32,
    pub uid_validity: u32,
    pub uid_next: u32,
}

/// Untagged answers that matter while a command runs.
#[allow(dead_code)]
enum Untagged {
    /// A line of LIST that couldn't be read.
    UnreadList,
    Exists(u32),
    Expunge(u32),
    Fetch(Fetched),
    List(ListEntry),
    Status { messages: Option<u32>, unseen: Option<u32> },
    Search(Vec<u32>),
    Capabilities(Vec<String>),
    UidValidity(u32),
    UidNext(u32),
    ReadOnly,
    Bye,
    Other,
}

#[allow(dead_code)]
pub struct Imap {
    conn: Conn,
    tag: u32,
    pub caps: HashSet<String>,
    pub selected: Option<Selected>,
    pub compressed: bool,
    pub encrypted: bool,
    /// The open folder got new messages since [Imap::take_arrived] was last asked.
    arrived: bool,
    /// What the server said with the last OK.
    said: String,
    /// The last search was answered with a list (an empty one counts too).
    searched: bool,
}

/// The value of a quoted string as imap-proto hands it over: still with its backslashes.
/// The text of a quoted string. A server may also send it as it is (a literal), which looks the same by now: then
/// there's a quote or a backslash in it that no quoted string can have, and nothing to undo.
fn unescape(s: &str) -> String {
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '"' || c == '\\' && !matches!(it.next(), Some('"' | '\\')) {
            return s.to_string();
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => out.extend(it.next()),
            c => out.push(c),
        }
    }
    out
}

fn owned_cow(c: &std::borrow::Cow<'_, str>) -> String {
    c.to_string()
}

fn convert_part(b: &BodyStructure<'_>) -> Part {
    fn params(p: &imap_proto::BodyParams<'_>) -> Vec<(String, String)> {
        p.as_ref().map(|v| v.iter().map(|(k, v)| (k.to_lowercase(), unescape(v))).collect()).unwrap_or_default()
    }
    fn enc(e: &imap_proto::ContentEncoding<'_>) -> String {
        use imap_proto::ContentEncoding::*;
        match e {
            SevenBit => "7bit".into(),
            EightBit => "8bit".into(),
            Binary => "binary".into(),
            Base64 => "base64".into(),
            QuotedPrintable => "quoted-printable".into(),
            Other(s) => s.to_lowercase(),
        }
    }
    let (common, single) = match b {
        BodyStructure::Basic { common, other, .. } => (common, Some(other)),
        BodyStructure::Text { common, other, .. } => (common, Some(other)),
        BodyStructure::Message { common, other, .. } => (common, Some(other)),
        BodyStructure::Multipart { common, .. } => (common, None),
    };
    let mut p = Part {
        ctype: format!("{}/{}", common.ty.ty, common.ty.subtype).to_lowercase(),
        params: params(&common.ty.params),
        disposition: common.disposition.as_ref().map(|d| d.ty.to_lowercase()),
        disp_params: common.disposition.as_ref().map(|d| params(&d.params)).unwrap_or_default(),
        ..Default::default()
    };
    if let Some(s) = single {
        p.id = s.id.as_ref().map(owned_cow);
        p.encoding = enc(&s.transfer_encoding);
        p.size = s.octets;
    }
    match b {
        BodyStructure::Multipart { bodies, .. } => p.children = bodies.iter().map(convert_part).collect(),
        BodyStructure::Message { body, .. } => p.nested = Some(Box::new(convert_part(body))),
        _ => {}
    }
    p
}

fn section_name(s: &Option<imap_proto::SectionPath>) -> String {
    use imap_proto::{MessageSection, SectionPath};
    match s {
        None => String::new(),
        Some(SectionPath::Full(MessageSection::Header)) => "HEADER".into(),
        Some(SectionPath::Full(MessageSection::Text)) => "TEXT".into(),
        Some(SectionPath::Full(MessageSection::Mime)) => "MIME".into(),
        Some(SectionPath::Part(nums, sub)) => {
            let mut s = nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".");
            match sub {
                Some(MessageSection::Header) => s.push_str(".HEADER"),
                Some(MessageSection::Text) => s.push_str(".TEXT"),
                Some(MessageSection::Mime) => s.push_str(".MIME"),
                None => {}
            }
            s
        }
    }
}

fn convert(resp: Response<'_>) -> Untagged {
    match resp {
        Response::Capabilities(c) => Untagged::Capabilities(
            c.iter()
                .map(|x| match x {
                    imap_proto::Capability::Imap4rev1 => "IMAP4REV1".to_string(),
                    imap_proto::Capability::Auth(a) => format!("AUTH={}", a.to_uppercase()),
                    imap_proto::Capability::Atom(a) => a.to_uppercase(),
                })
                .collect(),
        ),
        Response::Expunge(n) => Untagged::Expunge(n),
        Response::Data { status: Status::Bye, .. } => Untagged::Bye,
        Response::Data { outcome, .. } => match outcome.code {
            Some(ResponseCode::UidValidity(v)) => Untagged::UidValidity(v),
            Some(ResponseCode::UidNext(v)) => Untagged::UidNext(v),
            Some(ResponseCode::ReadOnly) => Untagged::ReadOnly,
            Some(ResponseCode::Capabilities(c)) => Untagged::Capabilities(
                c.iter()
                    .map(|x| match x {
                        imap_proto::Capability::Imap4rev1 => "IMAP4REV1".to_string(),
                        imap_proto::Capability::Auth(a) => format!("AUTH={}", a.to_uppercase()),
                        imap_proto::Capability::Atom(a) => a.to_uppercase(),
                    })
                    .collect(),
            ),
            _ => Untagged::Other,
        },
        Response::MailboxData(d) => match d {
            MailboxDatum::Exists(n) => Untagged::Exists(n),
            MailboxDatum::List(l) => Untagged::List(ListEntry {
                name: l.name.to_string(),
                delimiter: l.delimiter.as_ref().map(owned_cow),
                attributes: l
                    .name_attributes
                    .iter()
                    .map(|a| {
                        use imap_proto::NameAttribute::*;
                        match a {
                            NoInferiors => "\\noinferiors".into(),
                            NoSelect => "\\noselect".into(),
                            Marked => "\\marked".into(),
                            Unmarked => "\\unmarked".into(),
                            All => "\\all".into(),
                            Archive => "\\archive".into(),
                            Drafts => "\\drafts".into(),
                            Flagged => "\\flagged".into(),
                            Junk => "\\junk".into(),
                            Sent => "\\sent".into(),
                            Trash => "\\trash".into(),
                            Extension(s) => s.to_lowercase(),
                            _ => String::new(),
                        }
                    })
                    .collect(),
            }),
            MailboxDatum::Status { status, .. } => {
                let mut messages = None;
                let mut unseen = None;
                for s in status {
                    match s {
                        StatusAttribute::Messages(n) => messages = Some(n),
                        StatusAttribute::Unseen(n) => unseen = Some(n),
                        _ => {}
                    }
                }
                Untagged::Status { messages, unseen }
            }
            MailboxDatum::Search(v) => Untagged::Search(v),
            _ => Untagged::Other,
        },
        Response::Fetch(seq, attrs) => {
            let mut f = Fetched { seq, ..Default::default() };
            for a in attrs {
                match a {
                    AttributeValue::Uid(u) => f.uid = Some(u),
                    AttributeValue::Flags(fl) => f.flags = Some(fl.iter().map(|x| x.to_string()).collect()),
                    AttributeValue::Rfc822Size(n) => f.size = Some(n),
                    AttributeValue::InternalDate(d) => f.internal_date = Some(d.to_string()),
                    AttributeValue::BodyStructure(b) => f.structure = Some(convert_part(&b)),
                    AttributeValue::Rfc822Header(Some(h)) => f.header = Some(h.to_vec()),
                    AttributeValue::Rfc822(Some(d)) => f.whole = Some(d.to_vec()),
                    AttributeValue::BodySection { section, index, data } => {
                        let name = section_name(&section);
                        let bytes = data.map(|d| d.to_vec()).unwrap_or_default();
                        if index.is_some_and(|i| i > 0) {
                            f.sections.push((name, bytes));
                        } else if name.is_empty() {
                            f.whole = Some(bytes);
                        } else if name == "HEADER" {
                            f.header = Some(bytes);
                        } else {
                            f.sections.push((name, bytes));
                        }
                    }
                    _ => {}
                }
            }
            Untagged::Fetch(f)
        }
        _ => Untagged::Other,
    }
}

/// An IMAP quoted string (or a literal for anything that can't be quoted).
pub fn quote(s: &str) -> String {
    if s.bytes().any(|b| b == b'\r' || b == b'\n' || b >= 0x80) {
        // Never sent: names with such bytes are kept as the server spelled them (modified UTF-7).
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        return format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""));
    }
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A UID set like "1,3:5" from a list.
pub fn uid_set(uids: &[u32]) -> String {
    uid_sets_of(uids, usize::MAX).pop().unwrap_or_default()
}

/// [uid_set] in pieces: servers take a command line of about 8000 characters at least.
pub fn uid_sets(uids: &[u32]) -> Vec<String> {
    uid_sets_of(uids, 7000)
}

fn uid_sets_of(uids: &[u32], most: usize) -> Vec<String> {
    let mut done = vec![];
    let mut v: Vec<u32> = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut out = String::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        if out.len() > most {
            done.push(std::mem::take(&mut out));
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == end {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&format!("{start}:{end}"));
        }
        i += 1;
    }
    if !out.is_empty() {
        done.push(out);
    }
    done
}

/// The messages in "OK [COPYUID <numbering> <from> <to>]", as ranges.
fn copied(said: &str) -> Option<Vec<(u32, u32)>> {
    let i = said.to_ascii_uppercase().find("[COPYUID ")?;
    let set = said[i + 9..].split(' ').nth(1)?;
    set.split(',')
        .map(|p| {
            let (a, b) = p.split_once(':').unwrap_or((p, p));
            let (a, b) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?);
            Some((a.min(b), a.max(b)))
        })
        .collect()
}

impl Imap {
    /// Connects and signs in. [timeout]: how long to wait for the server to say something.
    pub async fn connect(cfg: &ServerConfig, pinned: &[String], password: &str, timeout: Duration) -> Result<Imap, MailError> {
        let tcp = net::tcp(&cfg.host, cfg.port).await?;
        let stream = match cfg.security {
            Security::Ssl => Wire::Tls(net::tls(tcp, &cfg.host, pinned).await?),
            _ => Wire::Plain(tcp),
        };
        let mut imap = Imap {
            conn: Conn::new(stream, timeout),
            tag: 0,
            caps: HashSet::new(),
            selected: None,
            compressed: false,
            encrypted: cfg.security != Security::None,
            arrived: false,
            said: String::new(),
            searched: false,
        };
        let greeting = imap.read_response().await?;
        let gline = String::from_utf8_lossy(&greeting).to_string();
        if gline.starts_with("* BYE") {
            return Err(MailError::Net { msg: gline.trim_start_matches("* BYE").trim().to_string(), never_connected: true });
        }
        imap.absorb(&greeting);
        if imap.caps.is_empty() {
            imap.command("CAPABILITY").await?;
        }
        if cfg.security == Security::StartTls {
            if !imap.caps.contains("STARTTLS") {
                return Err(MailError::Net { msg: t("The server doesn't offer STARTTLS. Pick SSL/TLS or another port.").into(), never_connected: false });
            }
            imap.command("STARTTLS").await?;
            imap.conn.upgrade(&cfg.host, pinned).await?;
            imap.caps.clear();
            imap.command("CAPABILITY").await?;
        }
        imap.login(&cfg.username, password).await?;
        if imap.caps.is_empty() || !imap.caps.iter().any(|c| c.starts_with("IMAP4")) {
            let _ = imap.command("CAPABILITY").await;
        }
        if imap.caps.contains("COMPRESS=DEFLATE") && imap.command("COMPRESS DEFLATE").await.is_ok() {
            imap.conn.compress();
            imap.compressed = true;
        }
        Ok(imap)
    }

    async fn login(&mut self, user: &str, password: &str) -> Result<(), MailError> {
        // Only plain password sign-in; never NTLM, which leaks the phone's name.
        let r = if self.caps.contains("AUTH=PLAIN") {
            use base64::Engine;
            let token = base64::engine::general_purpose::STANDARD.encode(format!("\0{user}\0{password}"));
            if self.caps.contains("SASL-IR") {
                self.command_secret(&format!("AUTHENTICATE PLAIN {token}")).await
            } else {
                self.authenticate_plain(&token).await
            }
        } else if self.caps.contains("LOGINDISABLED") {
            return Err(MailError::Net { msg: t("The server doesn't offer STARTTLS. Pick SSL/TLS or another port.").into(), never_connected: false });
        } else {
            self.command_secret(&format!("LOGIN {} {}", literal_or_quote(user), literal_or_quote(password))).await
        };
        match r {
            Ok(_) => Ok(()),
            // Not about the password (RFC 5530): too many connections, or the server has a problem.
            Err(CmdError::No(text)) if ["[LIMIT]", "[UNAVAILABLE]", "[INUSE]", "[SERVERBUG]", "[CONTACTADMIN]"].iter().any(|c| text.to_uppercase().starts_with(c)) => {
                Err(MailError::other(f("The server said: {text}", &[("text", &text.split_once(']').map(|x| x.1.trim()).unwrap_or(&text))])))
            }
            // A clear no: with its own code, or without any. Another code may mean something else (RFC 5530).
            Err(CmdError::No(text)) if !text.trim_start().starts_with('[') || text.trim_start().to_uppercase().starts_with("[AUTHENTICATIONFAILED]") => Err(refused_error(&text)),
            Err(CmdError::No(text)) | Err(CmdError::Bad(text)) => Err(auth_error(&text)),
            Err(CmdError::Mail(e)) => Err(e),
        }
    }

    async fn authenticate_plain(&mut self, token: &str) -> Result<Vec<Untagged>, CmdError> {
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        self.conn.send(format!("{tag} AUTHENTICATE PLAIN\r\n").as_bytes()).await.map_err(CmdError::Mail)?;
        let first = self.read_response().await.map_err(CmdError::Mail)?;
        if first.starts_with(b"+") {
            self.conn.send(format!("{token}\r\n").as_bytes()).await.map_err(CmdError::Mail)?;
        }
        self.finish(&tag, if first.starts_with(b"+") { None } else { Some(first) }).await
    }

    /// Takes in capabilities from a greeting or a tagged answer's [CAPABILITY ...] code.
    fn absorb(&mut self, raw: &[u8]) {
        if let Ok((_, r)) = Response::parse(raw) {
            match convert(r) {
                Untagged::Capabilities(c) => self.caps = c.into_iter().collect(),
                _ => {}
            }
        }
        // Tagged OK with [CAPABILITY ...]: imap-proto keeps the code in the outcome.
        let text = String::from_utf8_lossy(raw);
        if let Some(i) = text.find("[CAPABILITY ") {
            let rest = &text[i + 12..];
            if let Some(j) = rest.find(']') {
                self.caps = rest[..j].split_whitespace().map(|s| s.to_uppercase()).collect();
            }
        }
    }

    /// One complete response: a line and every literal it announces.
    async fn read_response(&mut self) -> Result<Vec<u8>, MailError> {
        let mut pos = 0usize;
        loop {
            let found = self.conn.buf[pos..].windows(2).position(|w| w == b"\r\n").map(|i| pos + i);
            let Some(eol) = found else {
                self.conn.fill().await?;
                continue;
            };
            let line = &self.conn.buf[..eol];
            // A literal: "{123}" (or "{123+}") right before the CRLF.
            if line.ends_with(b"}") {
                if let Some(open) = line.iter().rposition(|b| *b == b'{') {
                    let num = String::from_utf8_lossy(&line[open + 1..line.len() - 1]).trim_end_matches('+').to_string();
                    if let Ok(n) = num.parse::<usize>() {
                        let need = eol + 2 + n;
                        while self.conn.buf.len() < need {
                            self.conn.fill().await?;
                        }
                        pos = need;
                        continue;
                    }
                }
            }
            let out: Vec<u8> = self.conn.buf.drain(..eol + 2).collect();
            return Ok(out);
        }
    }

    async fn command_secret(&mut self, cmd: &str) -> Result<Vec<Untagged>, CmdError> {
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        self.conn.send(format!("{tag} {cmd}\r\n").as_bytes()).await.map_err(CmdError::Mail)?;
        self.finish(&tag, None).await
    }

    /// Sends [cmd] and collects the untagged answers until the tagged one.
    async fn run(&mut self, cmd: &str) -> Result<Vec<Untagged>, CmdError> {
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        self.conn.send(format!("{tag} {cmd}\r\n").as_bytes()).await.map_err(CmdError::Mail)?;
        self.finish(&tag, None).await
    }

    async fn finish(&mut self, tag: &str, mut first: Option<Vec<u8>>) -> Result<Vec<Untagged>, CmdError> {
        let mut out = vec![];
        loop {
            let raw = match first.take() {
                Some(r) => r,
                None => self.read_response().await.map_err(CmdError::Mail)?,
            };
            if raw.starts_with(tag.as_bytes()) && raw.get(tag.len()) == Some(&b' ') {
                let rest = String::from_utf8_lossy(&raw[tag.len() + 1..]).trim_end().to_string();
                let upper = rest.to_uppercase();
                self.absorb(&raw);
                if upper.starts_with("OK") {
                    if let Some(i) = upper.find("[READ-ONLY]") {
                        let _ = i;
                        if let Some(s) = self.selected.as_mut() {
                            s.writable = false;
                        }
                    }
                    self.said = rest;
                    return Ok(out);
                }
                let text = rest.get(3..).unwrap_or("").trim().to_string();
                return Err(if upper.starts_with("NO") { CmdError::No(text) } else { CmdError::Bad(text) });
            }
            if raw.starts_with(b"+") {
                // A continuation nobody asked for: end it.
                continue;
            }
            match Response::parse(&raw) {
                Ok((_, r)) => {
                    let mut u = convert(r);
                    if let Untagged::List(l) = &mut u {
                        // Quoted names lose their backslashes; a name sent as a literal has none to lose.
                        l.delimiter = l.delimiter.as_deref().map(unescape);
                        if !raw[..raw.len().saturating_sub(2)].windows(2).any(|w| w == b"\r\n") {
                            l.name = unescape(&l.name);
                        }
                    }
                    match &u {
                        Untagged::Capabilities(c) => self.caps = c.iter().cloned().collect(),
                        Untagged::Exists(n) => self.now_exists(*n),
                        Untagged::Expunge(_) => {
                            if let Some(s) = self.selected.as_mut() {
                                s.exists = s.exists.saturating_sub(1);
                            }
                        }
                        Untagged::Bye => {
                            // The tagged answer may still come; if not, reading fails next.
                        }
                        _ => {}
                    }
                    out.push(u);
                }
                // A folder it can't read: the list isn't whole.
                Err(_) if raw.get(..7).is_some_and(|x| x.eq_ignore_ascii_case(b"* LIST ")) => out.push(Untagged::UnreadList),
                Err(_) => {
                    // Something imap-proto doesn't know: skipped (a server may say things on its own).
                }
            }
        }
    }

    fn now_exists(&mut self, n: u32) {
        if let Some(s) = self.selected.as_mut() {
            self.arrived |= n > s.exists;
            s.exists = n;
        }
    }

    /// Whether messages were added to the open folder since the last time this was asked. (Not to be
    /// told from the count alone: one removed and one added leaves it the same.)
    pub fn take_arrived(&mut self) -> bool {
        std::mem::take(&mut self.arrived)
    }

    /// Sends [cmd]; a NO or BAD becomes an error with what the server said.
    pub async fn command(&mut self, cmd: &str) -> Result<(), MailError> {
        self.run(cmd).await.map(|_| ()).map_err(|e| e.into_mail())
    }

    pub fn has(&self, cap: &str) -> bool {
        self.caps.contains(&cap.to_uppercase())
    }

    pub async fn noop(&mut self) -> Result<(), MailError> {
        self.command("NOOP").await
    }

    pub async fn logout(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(3), self.run("LOGOUT")).await;
    }

    /// Every folder, and whether that is all of them: not without an inbox, or when a line couldn't be read.
    pub async fn list(&mut self) -> Result<(Vec<ListEntry>, bool), MailError> {
        let r = self.run("LIST \"\" \"*\"").await.map_err(|e| e.into_mail())?;
        let read = !r.iter().any(|u| matches!(u, Untagged::UnreadList));
        let l: Vec<ListEntry> = r.into_iter().filter_map(|u| if let Untagged::List(l) = u { Some(l) } else { None }).collect();
        let whole = read && l.iter().any(|e| e.name.eq_ignore_ascii_case("INBOX"));
        Ok((l, whole))
    }

    /// Whether the server has [mailbox] (asked by its name, whatever its list says).
    pub async fn has_folder(&mut self, mailbox: &str) -> Result<bool, MailError> {
        match self.command(&format!("STATUS {} (MESSAGES)", quote(mailbox))).await {
            Ok(()) => Ok(true),
            Err(e) if e.is_net() => Err(e),
            Err(_) => Ok(false),
        }
    }

    pub async fn status(&mut self, mailbox: &str) -> Result<(u32, u32), MailError> {
        let r = self.run(&format!("STATUS {} (MESSAGES UNSEEN)", quote(mailbox))).await.map_err(|e| e.into_mail())?;
        for u in r {
            if let Untagged::Status { messages: Some(n), unseen } = u {
                return Ok((n, unseen.unwrap_or(0)));
            }
        }
        // (Not "empty": a folder may be deleted because of it.)
        Err(MailError::cut())
    }

    /// Opens [mailbox] for changes ([write]) or read-only. Kept open for the next command in it.
    pub async fn select(&mut self, mailbox: &str, write: bool) -> Result<&Selected, MailError> {
        if let Some(s) = &self.selected {
            if s.name == mailbox && (!write || s.writable) {
                return Ok(self.selected.as_ref().unwrap());
            }
        }
        self.selected = Some(Selected { name: mailbox.to_string(), writable: write, ..Default::default() });
        let r = self.run(&format!("{} {}", if write { "SELECT" } else { "EXAMINE" }, quote(mailbox))).await;
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                self.selected = None;
                return Err(e.into_mail());
            }
        };
        // Without how many messages it has, nothing is known about it: that isn't an empty folder.
        if !r.iter().any(|u| matches!(u, Untagged::Exists(_))) {
            self.selected = None;
            return Err(MailError::cut());
        }
        let s = self.selected.as_mut().unwrap();
        for u in r {
            match u {
                Untagged::Exists(n) => s.exists = n,
                Untagged::UidValidity(v) => s.uid_validity = v,
                Untagged::UidNext(v) => s.uid_next = v,
                Untagged::ReadOnly => s.writable = false,
                _ => {}
            }
        }
        self.arrived = false;
        Ok(self.selected.as_ref().unwrap())
    }

    /// [Imap::select], and the folder as it is now: one that was still open is brought up to date first.
    /// Without that the server answers from how the folder was at the last command, and only then says
    /// what was added and removed.
    pub async fn select_now(&mut self, mailbox: &str, write: bool) -> Result<&Selected, MailError> {
        if let Some(before) = self.selected.as_ref().filter(|s| s.name == mailbox && (!write || s.writable)).map(|s| s.exists) {
            self.noop().await?;
            // Suddenly empty: perhaps the folder was deleted (and made again). Some servers only say that all its
            // messages are gone, and would keep showing the old, empty one.
            if before > 0 && self.selected.as_ref().is_some_and(|s| s.exists == 0) {
                self.unselect().await;
            }
        }
        self.select(mailbox, write).await
    }

    /// [Imap::select], for an action on messages [uids]. A folder that was still open doesn't have messages
    /// that came in since, and the server skips those without a word: it's asked first when one is newer
    /// than what this connection has seen.
    pub async fn select_for(&mut self, mailbox: &str, write: bool, uids: &[u32]) -> Result<(), MailError> {
        let newest = uids.iter().copied().max().unwrap_or(0);
        let kept = self.selected.as_ref().is_some_and(|s| s.name == mailbox && (!write || s.writable));
        if kept && self.selected.as_ref().is_some_and(|s| newest >= s.uid_next) {
            self.noop().await?;
            if let Some(s) = self.selected.as_mut() {
                s.uid_next = newest.saturating_add(1);
            }
        }
        self.select(mailbox, write).await.map(|_| ())
    }

    /// Closes the open folder (without expunging), so the next command is about folders in general.
    pub async fn unselect(&mut self) {
        if self.selected.take().is_some() {
            if self.has("UNSELECT") {
                let _ = self.command("UNSELECT").await;
            } else {
                // EXAMINE of a folder that can't exist closes the current one without expunging.
                let _ = self.run("EXAMINE \"\"").await;
            }
        }
    }

    pub async fn uid_fetch(&mut self, set: &str, items: &str) -> Result<Vec<Fetched>, MailError> {
        let r = self.run(&format!("UID FETCH {set} ({items})")).await.map_err(|e| e.into_mail())?;
        Ok(r.into_iter().filter_map(|u| if let Untagged::Fetch(f) = u { f.uid.map(|_| f) } else { None }).collect())
    }

    /// FETCH by message numbers (the newest messages of a folder).
    pub async fn fetch(&mut self, set: &str, items: &str) -> Result<Vec<Fetched>, MailError> {
        let r = self.run(&format!("FETCH {set} ({items})")).await.map_err(|e| e.into_mail())?;
        Ok(r.into_iter().filter_map(|u| if let Untagged::Fetch(f) = u { Some(f) } else { None }).collect())
    }

    pub async fn uid_search(&mut self, criteria: &str) -> Result<Vec<u32>, MailError> {
        let charset = if criteria.is_ascii() { "" } else { "CHARSET UTF-8 " };
        let cmd = format!("UID SEARCH {charset}{criteria}");
        let r = self.run(&cmd).await.map_err(|e| e.into_mail())?;
        self.searched = r.iter().any(|u| matches!(u, Untagged::Search(_)));
        let mut out = vec![];
        for u in r {
            if let Untagged::Search(v) = u {
                out.extend(v);
            }
        }
        Ok(out)
    }

    /// A search with literals for non-ASCII text (sent as UTF-8 literals).
    pub async fn uid_search_text(&mut self, keys: &[(&str, &str)]) -> Result<Vec<u32>, MailError> {
        // OR a b c d ...: built as nested ORs.
        let ascii = keys.iter().all(|(_, v)| v.is_ascii());
        let parts: Vec<String> = keys.iter().map(|(k, v)| format!("{k} {}", quote(v))).collect();
        let mut expr = parts.last().cloned().unwrap_or_default();
        for p in parts.iter().rev().skip(1) {
            expr = format!("OR {p} {expr}");
        }
        if ascii {
            return self.uid_search(&expr).await;
        }
        // Non-ASCII: each value as a literal.
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        let mut pieces: Vec<(String, Option<Vec<u8>>)> = vec![];
        let n = keys.len();
        let mut prefix = String::new();
        for _ in 1..n {
            prefix.push_str("OR ");
        }
        let mut first = true;
        for (i, (k, v)) in keys.iter().enumerate() {
            let _ = i;
            let head = if first { format!("{tag} UID SEARCH CHARSET UTF-8 {prefix}{k} ") } else { format!(" {k} ") };
            first = false;
            pieces.push((head, Some(v.as_bytes().to_vec())));
        }
        for (head, lit) in pieces {
            let lit = lit.unwrap();
            self.conn.send(format!("{head}{{{}}}\r\n", lit.len()).as_bytes()).await?;
            let cont = self.read_response().await?;
            if !cont.starts_with(b"+") {
                return Err(CmdError::Bad(String::from_utf8_lossy(&cont).to_string()).into_mail());
            }
            self.conn.send(&lit).await?;
        }
        self.conn.send(b"\r\n").await?;
        let r = self.finish(&tag, None).await.map_err(|e| e.into_mail())?;
        let mut out = vec![];
        for u in r {
            if let Untagged::Search(v) = u {
                out.extend(v);
            }
        }
        Ok(out)
    }

    pub async fn uid_store(&mut self, set: &str, flag: &str, add: bool) -> Result<(), MailError> {
        self.command(&format!("UID STORE {set} {}FLAGS.SILENT ({flag})", if add { "+" } else { "-" })).await
    }

    /// Moves messages: MOVE when the server has it, else COPY and [Imap::remove].
    pub async fn uid_move(&mut self, uids: &[u32], target: &str) -> Result<(), MailError> {
        if self.has("MOVE") {
            return self.command(&format!("UID MOVE {} {}", uid_set(uids), quote(target))).await;
        }
        self.may_remove(uids).await?;
        let done = self.uid_copy(uids, target).await?;
        if done.is_empty() { Ok(()) } else { self.remove(&done).await }
    }

    /// Copies messages, and gives those the server says it copied (COPYUID, RFC 4315; without that all of them: it said
    /// OK). Only these may be deleted here.
    pub async fn uid_copy(&mut self, uids: &[u32], target: &str) -> Result<Vec<u32>, MailError> {
        self.command(&format!("UID COPY {} {}", uid_set(uids), quote(target))).await?;
        Ok(match copied(&self.said) {
            Some(set) => uids.iter().copied().filter(|u| set.iter().any(|(a, b)| (a..=b).contains(&u))).collect(),
            None => uids.to_vec(),
        })
    }

    /// Whether [uids] can be deleted from the open folder without anything else going along. Without UIDPLUS a server
    /// only knows "delete everything that is marked", so nothing else may be marked (by another program).
    pub async fn may_remove(&mut self, uids: &[u32]) -> Result<(), MailError> {
        if self.has("UIDPLUS") {
            return Ok(());
        }
        // First what changed since the last command.
        self.noop().await?;
        let marked = self.uid_search("DELETED").await?;
        if !self.searched {
            // Whether something else is marked isn't known, and a plain EXPUNGE would take it along.
            return Err(MailError::cut());
        }
        if marked.iter().all(|u| uids.contains(u)) {
            return Ok(());
        }
        Err(MailError::other(t("Nothing was deleted or moved. Another app marked other mail in this folder as deleted, and this server would delete that too. Finish or undo that in the other app first.")))
    }

    /// Deletes messages from the open folder for good: exactly [uids], also when it's done again after a broken
    /// connection.
    pub async fn remove(&mut self, uids: &[u32]) -> Result<(), MailError> {
        self.may_remove(uids).await?;
        let sets = uid_sets(uids);
        for s in &sets {
            self.uid_store(s, "\\Deleted", true).await?;
        }
        if self.has("UIDPLUS") {
            for s in &sets {
                self.command(&format!("UID EXPUNGE {s}")).await?;
            }
            return Ok(());
        }
        // Once more, right before: something else may have been marked meanwhile.
        if let Err(e) = self.may_remove(uids).await {
            if !e.is_net() {
                for s in &sets {
                    let _ = self.uid_store(s, "\\Deleted", false).await;
                }
            }
            return Err(e);
        }
        self.command("EXPUNGE").await
    }

    /// Stores a message in [mailbox] (the copy in Sent).
    pub async fn append(&mut self, mailbox: &str, flags: &str, data: &[u8]) -> Result<(), MailError> {
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        let literal_plus = self.has("LITERAL+");
        let head = format!("{tag} APPEND {} ({flags}) {{{}{}}}\r\n", quote(mailbox), data.len(), if literal_plus { "+" } else { "" });
        self.conn.send(head.as_bytes()).await?;
        if !literal_plus {
            let cont = self.read_response().await?;
            if !cont.starts_with(b"+") {
                let text = String::from_utf8_lossy(&cont).to_string();
                return Err(MailError::other(text));
            }
        }
        self.conn.send(data).await?;
        self.conn.send(b"\r\n").await?;
        self.finish(&tag, None).await.map(|_| ()).map_err(|e| e.into_mail())
    }

    /// Starts IDLE. Returns when the server confirmed it.
    pub async fn idle_start(&mut self) -> Result<String, MailError> {
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        self.conn.send(format!("{tag} IDLE\r\n").as_bytes()).await?;
        loop {
            let r = self.read_response().await?;
            if r.starts_with(b"+") {
                return Ok(tag);
            }
            if r.starts_with(tag.as_bytes()) {
                return Err(MailError::other(String::from_utf8_lossy(&r).to_string()));
            }
            self.note_untagged(&r);
        }
    }

    /// While idling: waits for the next thing the server says ([Imap::take_arrived] tells whether that
    /// was new mail).
    pub async fn idle_wait(&mut self) -> Result<(), MailError> {
        let r = self.read_response().await?;
        self.note_untagged(&r);
        Ok(())
    }

    /// Ends IDLE and waits for its tagged answer.
    pub async fn idle_done(&mut self, tag: &str) -> Result<(), MailError> {
        self.conn.send(b"DONE\r\n").await?;
        loop {
            let r = self.read_response().await?;
            if r.starts_with(tag.as_bytes()) {
                return Ok(());
            }
            self.note_untagged(&r);
        }
    }

    fn note_untagged(&mut self, raw: &[u8]) {
        if let Ok((_, r)) = Response::parse(raw) {
            match convert(r) {
                Untagged::Exists(n) => self.now_exists(n),
                Untagged::Expunge(_) => {
                    if let Some(s) = self.selected.as_mut() {
                        s.exists = s.exists.saturating_sub(1);
                    }
                }
                _ => {}
            }
        }
    }
}

enum CmdError {
    No(String),
    Bad(String),
    Mail(MailError),
}

impl CmdError {
    fn into_mail(self) -> MailError {
        match self {
            CmdError::Mail(e) => e,
            CmdError::No(s) | CmdError::Bad(s) => {
                let u = s.to_uppercase();
                if u.contains("[AUTHENTICATIONFAILED]") || u.contains("INVALID CREDENTIALS") || u.contains("APPLICATION-SPECIFIC PASSWORD") {
                    auth_error(&s)
                } else if s.trim().is_empty() {
                    MailError::generic()
                } else {
                    MailError::other(s)
                }
            }
        }
    }
}

impl From<CmdError> for MailError {
    fn from(e: CmdError) -> Self {
        e.into_mail()
    }
}

fn literal_or_quote(s: &str) -> String {
    quote(s)
}
