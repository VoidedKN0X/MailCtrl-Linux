// SPDX-License-Identifier: GPL-3.0-only
//! Mail: what MailCtrl knows about servers, folders and messages (Models.kt), and talking to the
//! servers (IMAP, SMTP) in the modules below.

pub mod client;
pub mod compress;
pub mod find;
pub mod folder_rules;
pub mod html_doc;
pub mod imap;
pub mod mime;
pub mod net;
#[cfg(test)]
mod odd_mails;
#[cfg(test)]
mod server_tests;
pub mod sieve;
pub mod smtp;
pub mod store;
pub mod threads;

use serde::{Deserialize, Serialize};

use crate::i18n::{f, t};

/// How the connection to a mail server is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Security {
    /// TLS from the first byte (IMAP 993, SMTP 465).
    #[default]
    #[serde(rename = "SSL")]
    Ssl,
    /// Starts plain, then switches to TLS before signing in (IMAP 143, SMTP 587). Refuses if the server can't.
    #[serde(rename = "STARTTLS")]
    StartTls,
    /// No encryption at all. Only for servers on your own network or over a VPN (hydroxide, Proton Mail Bridge).
    #[serde(rename = "NONE")]
    None,
}

/// One server (incoming IMAP or outgoing SMTP).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// Sign-in name; usually the email address.
    pub username: String,
}

/// What a folder is for, from the server's special-use flags (RFC 6154) or its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    All,
    Flagged,
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FolderInfo {
    /// The server's full name (as the server spells it, modified UTF-7 included), e.g. "INBOX".
    pub full_name: String,
    /// The last part of the name, decoded, for showing.
    pub name: String,
    pub role: FolderRole,
    /// How deep in the folder tree (0 = top level).
    pub depth: u32,
    pub unread: u32,
    pub total: u32,
    /// False for folders that only hold other folders.
    pub selectable: bool,
}

/// One person in From, To or Cc.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Address {
    #[serde(default)]
    pub name: String,
    pub email: String,
}

impl Address {
    pub fn new(name: &str, email: &str) -> Self {
        Self { name: name.trim().to_string(), email: email.trim().to_string() }
    }
    /// The name, or the address when there's no name.
    pub fn display(&self) -> String {
        if self.name.trim().is_empty() { self.email.clone() } else { self.name.clone() }
    }
    /// "Name <a@b>" or just the address.
    pub fn full(&self) -> String {
        if self.name.trim().is_empty() { self.email.clone() } else { format!("{} <{}>", self.name, self.email) }
    }
}

/// A message in a list: what the server tells us without downloading the message itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct MessageHeader {
    pub account_id: String,
    pub folder: String,
    pub uid: u32,
    pub from: Option<Address>,
    #[serde(default)]
    pub to: Vec<Address>,
    #[serde(default)]
    pub subject: String,
    /// Sent date in epoch millis (received date when the message has none).
    pub date: i64,
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub has_attachments: bool,
    /// Size on the server in bytes, or -1 when unknown.
    #[serde(default = "minus_one")]
    pub size: i64,
    /// Its Message-ID (without the angle brackets), for putting conversations together.
    #[serde(default)]
    pub message_id: Option<String>,
    /// The Message-IDs it answers ("References" and "In-Reply-To").
    #[serde(default)]
    pub refs: Vec<String>,
}

fn minus_one() -> i64 {
    -1
}

impl MessageHeader {
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.account_id, self.folder, self.uid)
    }
}

/// An attachment (or an inline picture) of an opened message.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Attachment {
    /// Where it sits in the message: part numbers, e.g. "2" or "1.3" ("" for a single-part message).
    pub path: String,
    pub name: String,
    pub mime_type: String,
    /// Size in bytes as the server reports it (encoded), or -1.
    pub size: i64,
    /// For pictures shown inside the message (cid: links).
    pub content_id: Option<String>,
    pub is_inline: bool,
}

/// A message as opened: headers, text and attachments.
#[derive(Clone, Debug, Default)]
pub struct MessageBody {
    pub header: Option<MessageHeader>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub message_id: Option<String>,
    pub references: Option<String>,
    /// The HTML version, if the message has one: pages that are never put into one document. What one of them
    /// leaves open (a tag, a quote, a style) could swallow the next, and send it along with a picture's address.
    pub html: Vec<String>,
    /// The plain-text version, if the message has one.
    pub text: Option<String>,
    /// The plain text's character set, for checking an inline signature over its exact bytes.
    pub text_charset: String,
    pub attachments: Vec<Attachment>,
    /// Inline pictures (cid:) already downloaded, keyed by content id: (mime type, bytes).
    pub inline_images: std::collections::HashMap<String, (String, Vec<u8>)>,
    /// The message has pictures or other content from the internet that isn't loaded yet.
    pub has_remote_content: bool,
    /// "List-Unsubscribe" link, if there is one (shown, never followed by itself).
    pub unsubscribe: Option<String>,
    /// OpenPGP or S/MIME content still to decrypt or check, if the message has any.
    pub pgp: Option<PgpPayload>,
    /// The sender's "Autocrypt" header (their public key), if there is one.
    pub autocrypt: Option<String>,
    /// This is the decrypted content of an encrypted message (it's kept in memory only).
    pub decrypted: bool,
    /// It was encrypted with S/MIME (so an answer is encrypted with S/MIME too).
    pub smime_encrypted: bool,
    /// What stood around the encrypted part of the message, which isn't shown with it.
    pub outside: Option<Box<mime::Shown>>,
    /// The whole of a message of which only a part was encrypted: what wasn't, and what was, for telling them apart.
    pub apart: Option<Box<(mime::Shown, mime::Shown)>>,
    /// Nothing from the internet may load, not even by a tap: it could carry away what was encrypted.
    pub no_remote: bool,
}

impl MessageBody {
    pub fn h(&self) -> &MessageHeader {
        self.header.as_ref().expect("message header")
    }

    /// What is listed under the message: every attachment, except the pictures its HTML really shows.
    pub fn files(&self) -> Vec<Attachment> {
        files(&self.attachments, &self.inline_images, &self.html)
    }
}

/// Every one of [attachments], except the pictures that [html] really shows (one that is too large to show, alone or with the
/// others, or a drawing, stays in the list, to save it or open it in another app).
pub fn files(attachments: &[Attachment], images: &std::collections::HashMap<String, (String, Vec<u8>)>, html: &[String]) -> Vec<Attachment> {
    let mut shown = std::collections::HashSet::new();
    if attachments.iter().any(|a| a.is_inline) {
        for h in html {
            // (Counted as the page itself does it: in the same order, each picture once.)
            let (room, mut seen) = (crate::ui::htmlview::Room::default(), std::collections::HashSet::new());
            for i in html_doc::convert(h).items {
                match i {
                    html_doc::Item::Image { src: html_doc::ImageSrc::Cid(id), .. } => {
                        let id = if images.contains_key(&id) { id } else { id.trim_matches(|c| c == '<' || c == '>').to_string() };
                        if seen.insert(id.clone()) && images.get(&id).is_some_and(|(_, b)| room.take(b).is_some()) {
                            shown.insert(id);
                        }
                    }
                    html_doc::Item::Image { src: html_doc::ImageSrc::Data { bytes, .. }, .. } => {
                        room.take(&bytes);
                    }
                    _ => {}
                }
            }
        }
    }
    attachments.iter().filter(|a| !(a.is_inline && a.content_id.as_ref().is_some_and(|c| shown.contains(c)))).cloned().collect()
}

/// OpenPGP or S/MIME in a received message, as found when it was opened.
#[derive(Clone, Debug)]
pub enum PgpPayload {
    /// PGP/MIME encrypted (RFC 3156): the encrypted message.
    Encrypted(Vec<u8>),
    /// PGP/MIME signed: the first part exactly as signed, and the signature. [inside]: what that part shows, when
    /// it's only a part of the message.
    Signed { content: Vec<u8>, signature: Vec<u8>, inside: Option<Box<mime::Shown>> },
    /// An encrypted block ("-----BEGIN PGP MESSAGE-----") in the plain text.
    InlineEncrypted(String),
    /// A cleartext-signed text ("-----BEGIN PGP SIGNED MESSAGE-----"): the text, and its bytes in its own
    /// character set (what was signed).
    InlineSigned { text: String, raw: Vec<u8>, charset: String },
    /// S/MIME encrypted (`smime.p7m`, enveloped-data).
    SmimeEncrypted(Vec<u8>),
    /// S/MIME signed (`multipart/signed` with `smime.p7s`).
    SmimeSigned { content: Vec<u8>, signature: Vec<u8>, inside: Option<Box<mime::Shown>> },
    /// S/MIME opaque signed (`smime.p7m`, signed-data): the message is inside the signature.
    SmimeOpaque(Vec<u8>),
}

impl PgpPayload {
    pub fn size(&self) -> usize {
        match self {
            PgpPayload::Encrypted(d) | PgpPayload::SmimeEncrypted(d) | PgpPayload::SmimeOpaque(d) => d.len(),
            PgpPayload::Signed { content, signature, .. } | PgpPayload::SmimeSigned { content, signature, .. } => content.len() + signature.len(),
            PgpPayload::InlineEncrypted(s) => s.len(),
            PgpPayload::InlineSigned { text, raw, .. } => text.len() + raw.len(),
        }
    }
}

/// Something to send.
#[derive(Clone, Debug, Default)]
pub struct OutgoingMessage {
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<OutgoingAttachment>,
    /// The message this answers (Message-ID), for threading in the other person's mail app.
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// Encrypt and/or sign with OpenPGP (PGP/MIME).
    pub pgp: Option<crate::crypto::PgpOutgoing>,
    /// Encrypt and/or sign with S/MIME instead (RFC 8551).
    pub smime: Option<crate::crypto::SmimeOutgoing>,
    /// "Autocrypt" header value with your public key, when the account sends it.
    pub autocrypt: Option<String>,
    /// The address to send from when it isn't the account's own (one of its identities).
    pub from: Option<String>,
    /// With encryption: the real subject travels inside the encrypted part, and the outside says "...".
    pub protect_subject: bool,
}

#[derive(Clone, Debug)]
pub struct OutgoingAttachment {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// A certificate the system doesn't trust (self-signed, a private CA): shown so you can decide to trust it.
#[derive(Clone, Debug, PartialEq)]
pub struct UntrustedCert {
    pub host: String,
    /// SHA-256 of the server's certificate, as upper-case hex.
    pub fingerprint: String,
    pub subject: String,
    pub issuer: String,
    /// Epoch millis.
    pub valid_until: i64,
}

/// Something went wrong talking to a mail server; [MailError::message] is for people.
#[derive(Clone, Debug, PartialEq)]
pub enum MailError {
    /// The server's certificate isn't trusted.
    Untrusted(UntrustedCert),
    /// Signing in failed: wrong username or password (or an app password is needed).
    Auth(String),
    /// The same, and the server clearly said that it's the user name or the password: it isn't sent again by itself.
    Refused(String),
    /// The app is locked and the password is sealed with the app PIN.
    Locked,
    /// The account's password was removed ("Forgot PIN?") and has to be typed again.
    PasswordNeeded,
    /// The keyring didn't answer, so the password couldn't be read. It's asked again.
    Keyring,
    /// The network or the server. [never_connected]: the server was never reached (safe to try again).
    Net { msg: String, never_connected: bool },
    /// The connection broke after the whole message was handed over, before the server said it had it: it may
    /// have been sent, so it's never sent again by itself.
    MaybeSent,
    /// It should go to Trash, and there is none: nothing was deleted. Only you can say that it goes for good.
    NoTrash,
    /// Anything else, said for people.
    Other(String),
}

impl MailError {
    pub fn message(&self) -> String {
        match self {
            MailError::Untrusted(_) => t("The server's certificate isn't trusted").to_string(),
            MailError::Auth(m) | MailError::Refused(m) | MailError::Other(m) => m.clone(),
            MailError::Net { msg, .. } => msg.clone(),
            MailError::MaybeSent => t("The connection was lost at the very end, so this may already have arrived. MailCtrl can't tell, and doesn't send it again by itself. If you do, it may arrive twice.").to_string(),
            MailError::NoTrash => t("This account has no Trash, so nothing was deleted.").to_string(),
            MailError::Locked => t("MailCtrl is locked. Unlock it to check this account.").to_string(),
            MailError::Keyring => t("This phone's keyring didn't answer, so the password couldn't be read.").to_string(),
            MailError::PasswordNeeded => t("The password for this account is needed again").to_string(),
        }
    }
    pub fn other(s: impl Into<String>) -> Self {
        MailError::Other(s.into())
    }
    pub fn generic() -> Self {
        MailError::Other(t("Something went wrong").to_string())
    }
    pub fn gone() -> Self {
        MailError::Other(t("This message isn't on the server any more").to_string())
    }
    pub fn no_account() -> Self {
        MailError::Other(t("That account isn't there any more").to_string())
    }
    pub fn timeout() -> Self {
        MailError::Net { msg: t("The server didn't answer in time").to_string(), never_connected: false }
    }
    pub fn dropped() -> Self {
        MailError::Net { msg: t("Something went wrong").to_string(), never_connected: false }
    }
    /// The server said it was done, but what it has to say wasn't (all) there: nothing is concluded from it.
    pub fn cut() -> Self {
        MailError::Net { msg: t("The server's answer was incomplete. Try again.").to_string(), never_connected: false }
    }
    pub fn never_connected(&self) -> bool {
        matches!(self, MailError::Net { never_connected: true, .. })
    }
    /// This error came before a message was handed over: certain not to be sent, safe to try again.
    pub fn not_sent(self) -> Self {
        match self {
            MailError::Net { msg, .. } => MailError::Net { msg, never_connected: true },
            e => e,
        }
    }
    /// The connection itself broke (worth signing in again once).
    pub fn is_net(&self) -> bool {
        matches!(self, MailError::Net { .. })
    }
}

impl std::fmt::Display for MailError {
    fn fmt(&self, fm: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(fm, "{}", self.message())
    }
}

impl std::error::Error for MailError {}

/// A refused sign-in, with what the server said about it: that often tells exactly what's wrong.
pub fn auth_error(server_text: &str) -> MailError {
    let said: String = server_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let said: String = said.chars().take(300).collect();
    let lower = said.to_lowercase();
    if lower.contains("application-specific password") {
        MailError::Auth(t("This account needs an app password, not your normal password. Make one in your account's security settings (two-step sign-in has to be on), then paste it here.").into())
    } else if lower.contains("web browser") || lower.contains("webalert") {
        MailError::Auth(t("The provider blocked this sign-in until you confirm it in a web browser. Sign in to your mail on the web, approve it, then try again.").into())
    } else if said.is_empty() {
        MailError::Auth(t("Wrong username or password. Providers with two-step sign-in need an app password.").into())
    } else {
        MailError::Auth(format!("{}\n\n{}", t("Wrong username or password. Providers with two-step sign-in need an app password."), f("The server said: {text}", &[("text", &said)])))
    }
}

/// [auth_error], for a clear no to this user name and password.
pub fn refused_error(server_text: &str) -> MailError {
    match auth_error(server_text) {
        MailError::Auth(m) => MailError::Refused(m),
        e => e,
    }
}

/// A line break or another control character: none may ever reach a mail header or an SMTP command.
pub fn has_control_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}

/// The same text with every control character turned into a space.
pub fn without_control_chars(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// A header value taken from a received message on one line: folded lines joined, other control characters dropped.
pub fn unfolded_header(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' || c == '\n' {
            while matches!(chars.peek(), Some('\r') | Some('\n') | Some(' ') | Some('\t')) {
                chars.next();
            }
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Now, in epoch millis.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Decodes IMAP's modified UTF-7 folder names (RFC 3501 5.1.3); names that aren't valid stay as they are.
pub fn decode_mutf7(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find('-') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let enc = &after[..j];
        if enc.is_empty() {
            out.push('&');
        } else {
            use base64::Engine;
            let b64 = enc.replace(',', "/");
            let padded = match b64.len() % 4 {
                2 => format!("{b64}=="),
                3 => format!("{b64}="),
                _ => b64,
            };
            match base64::engine::general_purpose::STANDARD.decode(padded.as_bytes()) {
                Ok(bytes) if bytes.len() % 2 == 0 => {
                    let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                    out.push_str(&String::from_utf16_lossy(&units));
                }
                _ => {
                    out.push('&');
                    out.push_str(enc);
                    out.push('-');
                }
            }
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

/// Encodes a name in IMAP's modified UTF-7 (for creating or naming folders typed by people).
#[allow(dead_code)]
pub fn encode_mutf7(s: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut pending: Vec<u16> = vec![];
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if pending.is_empty() {
            return;
        }
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        let enc = base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes).replace('/', ",");
        out.push('&');
        out.push_str(&enc);
        out.push('-');
        pending.clear();
    };
    for c in s.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut pending, &mut out);
            if c == '&' { out.push_str("&-") } else { out.push(c) }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutf7() {
        assert_eq!(decode_mutf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_mutf7("&ZeVnLIqe-"), "日本語");
        assert_eq!(decode_mutf7("A&-B"), "A&B");
        assert_eq!(encode_mutf7("Entwürfe"), "Entw&APw-rfe");
        assert_eq!(encode_mutf7("A&B"), "A&-B");
    }
    #[test]
    fn unfold() {
        assert_eq!(unfolded_header("<a@b>\r\n <c@d>"), "<a@b> <c@d>");
    }
}
