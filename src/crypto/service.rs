// SPDX-License-Identifier: GPL-3.0-only
//! OpenPGP and S/MIME for the app (PgpService.kt, SmimeService.kt): reading encrypted and signed mail,
//! making what's sent, and remembering key passphrases for as long as Settings says (in memory only, and
//! never after MailCtrl locks).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use super::pgp_engine::{self as pe, KeyInfo, SigCheck, SigStatus, UnlockedKey};
use super::smime_engine::{self as se, CertInfo};
use super::{PgpOutgoing, SmimeOutgoing, pgp_friendly, smime_friendly};
use crate::data::accounts::Account;
use crate::data::drafts::Draft;
use crate::data::{pgpkeys, smimecerts};
use crate::i18n::{f, t};
use crate::mail::{MailError, MessageBody, PgpPayload, mime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmimeSigStatus {
    Valid,
    Bad,
    Unsupported,
    NoCert,
}

/// An S/MIME signature on a message, as shown.
#[derive(Clone, Debug)]
pub struct SmimeSigView {
    pub status: SmimeSigStatus,
    pub signer: Option<CertInfo>,
    /// It leads to a certificate authority the phone trusts.
    pub trusted: bool,
    /// The signer's certificate, to keep for encrypting to them; None when it's already here or can't encrypt.
    pub offer: Option<Vec<u8>>,
}

/// A message as shown after OpenPGP / S/MIME: its (decrypted) content and what was found out.
#[derive(Clone, Debug)]
pub struct PgpView {
    pub body: MessageBody,
    pub encrypted: bool,
    pub signature: Option<SigCheck>,
    /// It's encrypted to this key of yours, whose passphrase is needed.
    pub locked: Option<KeyInfo>,
    pub error: Option<String>,
    pub smime: bool,
    pub smime_signature: Option<SmimeSigView>,
    /// The message was inside an S/MIME signature (opaque signed) and has been taken out of it.
    pub unwrapped: bool,
    /// The decrypted inner message, so its attachments can be opened (memory only).
    pub inner: Option<Vec<u8>>,
    /// Only the signed (or encrypted) part of the message is in [body]: this is everything.
    pub whole: Option<Box<MessageBody>>,
    /// The signature can't be checked, and it is for a part of the message only: all of it is in [body].
    pub part_signed: bool,
    /// [whole] has something that wasn't encrypted, next to what was.
    pub part_encrypted: bool,
}

impl PgpView {
    /// A good signature: what [body] shows is exactly what it covers.
    pub fn good(&self) -> bool {
        self.signature.as_ref().is_some_and(|s| s.status == pe::SigStatus::Valid) || self.smime_signature.as_ref().is_some_and(|s| s.status == SmimeSigStatus::Valid)
    }

    /// With a good signature over one part of the message, only that part is shown: text put around someone's
    /// signed message must not look signed by them. The rest is kept in [whole].
    fn only_signed(mut self, inside: Option<Box<mime::Shown>>) -> Self {
        match (inside, self.good()) {
            (Some(i), true) => self.cut(*i),
            (Some(_), false) => self.part_signed = true,
            _ => {}
        }
        self.apart_from_outside()
    }

    /// The same for a signed text in the plain text ([signed]), next to other text, an HTML version or files.
    fn only_signed_text(mut self, signed: String) -> Self {
        let more = !self.body.html.is_empty() || !self.body.attachments.is_empty() || self.body.text.as_deref().unwrap_or("").trim() != signed.trim();
        if !self.good() {
            self.part_signed = more && (self.signature.is_some() || self.smime_signature.is_some());
        } else if more {
            self.cut(mime::Shown { text: Some(signed), ..Default::default() });
        }
        self.apart_from_outside()
    }

    /// An encrypted (or signed) part with something around it: that is only shown with the whole message, and said.
    /// With a signature that isn't good, there's nothing to keep it apart from: all is shown, as not signed.
    fn apart_from_outside(mut self) -> Self {
        let Some(o) = self.body.outside.take() else { return self };
        let mut all = self.whole.take().map_or_else(|| self.body.clone(), |w| *w);
        let i = mime::Shown { text: all.text.take(), html: std::mem::take(&mut all.html), attachments: std::mem::take(&mut all.attachments), inline_images: std::mem::take(&mut all.inline_images) };
        all.apart = Some(Box::new(((*o).clone(), i.clone())));
        let s = o.and(i);
        all.has_remote_content = crate::mail::html_doc::any_remote(&s.html);
        (all.text, all.html, all.attachments, all.inline_images, all.outside) = (s.text, s.html, s.attachments, s.inline_images, None);
        if self.good() || self.encrypted {
            self.whole = Some(Box::new(all));
        } else {
            self.body = all;
            self.part_signed = true;
        }
        self
    }

    fn cut(&mut self, i: mime::Shown) {
        self.whole = Some(Box::new(self.body.clone()));
        self.body.has_remote_content = crate::mail::html_doc::any_remote(&i.html);
        self.body.text = i.text;
        self.body.html = i.html;
        self.body.attachments = i.attachments;
        self.body.inline_images = i.inline_images;
    }

    fn of(body: MessageBody) -> Self {
        Self { body, encrypted: false, signature: None, locked: None, error: None, smime: false, smime_signature: None, unwrapped: false, inner: None, whole: None, part_signed: false, part_encrypted: false }
    }
}

/// A public key found in a message (Autocrypt), offered for import.
#[derive(Clone)]
pub struct KeyOffer {
    pub info: KeyInfo,
    pub key: pe::Key,
    /// You already have a different key for this address.
    pub replaces: bool,
}

// ------------------------------------------------------------------ passphrases

static UNLOCKED: Mutex<Option<HashMap<String, (UnlockedKey, Option<Instant>)>>> = Mutex::new(None);

/// The key, open, when its passphrase is remembered (or it has none).
pub fn unlocked_key(fp: &str) -> Option<UnlockedKey> {
    {
        let mut g = UNLOCKED.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        if let Some((k, until)) = m.get(fp) {
            if until.is_none_or(|u| Instant::now() < u) {
                return Some(k.clone());
            }
            m.remove(fp);
        }
    }
    let stored = pgpkeys::get(fp)?;
    if !stored.key.is_secret() || pe::needs_passphrase(&stored.key) {
        return None;
    }
    pe::unlock(&stored.key, "").ok()
}

pub fn is_open(fp: &str) -> bool {
    unlocked_key(fp).is_some()
}

/// Opens the key with [passphrase] and remembers it for as long as Settings says.
pub fn unlock(fp: &str, passphrase: &str) -> Result<UnlockedKey, pe::PgpFailure> {
    let stored = pgpkeys::get(fp).ok_or(pe::PgpFailure::NoSecretKey)?;
    let key = pe::unlock(&stored.key, passphrase)?;
    let keep = crate::data::prefs::load().pgp_passphrase;
    if keep != 0 {
        let until = if keep < 0 { None } else { Some(Instant::now() + std::time::Duration::from_secs(keep as u64)) };
        UNLOCKED.lock().unwrap().get_or_insert_with(HashMap::new).insert(fp.to_string(), (key.clone(), until));
    }
    Ok(key)
}

/// Forgets every remembered passphrase (MailCtrl locked, or you changed the setting).
pub fn forget() {
    *UNLOCKED.lock().unwrap() = None;
}

// ------------------------------------------------------------------ reading

fn lookup(id: u64) -> Option<pe::Key> {
    pgpkeys::by_key_id(id)
}

/// Decrypts and checks [body] as far as it can. [key]: a key opened just now for this message.
pub fn read(body: &MessageBody, key: Option<&UnlockedKey>) -> PgpView {
    let mut v = open(body, key);
    v.part_encrypted = v.encrypted && v.whole.is_some() && (v.part_encrypted || body.outside.is_some());
    // S/MIME has no way to see that an encrypted message was changed on its way; only a good signature shows that.
    v.body.no_remote = v.encrypted && v.smime && !v.good();
    let (mixed, unsure) = (v.part_encrypted, v.encrypted && v.smime);
    if let Some(w) = &mut v.whole {
        // Text that anyone could write next to text that was encrypted: nothing in there may go out.
        w.no_remote = mixed || unsure;
        if !mixed {
            w.apart = None;
        }
    }
    v
}

fn open(body: &MessageBody, key: Option<&UnlockedKey>) -> PgpView {
    let Some(p) = body.pgp.clone() else { return PgpView::of(body.clone()) };
    let mut plain = body.clone();
    plain.pgp = None;
    match p {
        PgpPayload::Signed { content, signature, inside } => {
            let mut v = PgpView::of(body.clone());
            v.signature = Some(pe::verify_detached(&content, &signature, &lookup));
            v.only_signed(inside)
        }
        PgpPayload::InlineSigned { text, raw, charset } => {
            let decode = |b: &[u8]| -> String {
                let (bytes, txt) = mime::decode_section(b, "8bit", "text/plain", Some(&charset));
                txt.unwrap_or_else(|| String::from_utf8_lossy(&bytes).to_string())
            };
            let c = if raw.is_empty() { pe::parse_cleartext(&text) } else { pe::parse_cleartext_raw(&raw, &decode) };
            match c {
                Some(c) => {
                    let mut b = body.clone();
                    // Without the lines of the signature; other texts of the message stay.
                    let all = c.around.as_ref().unwrap_or(&c.shown);
                    b.text = Some(body.text.as_ref().map_or_else(|| all.clone(), |t| t.replacen(&text, all, 1)));
                    b.pgp = None;
                    let mut v = PgpView::of(b);
                    v.signature = Some(pe::verify_cleartext(&c, &lookup));
                    v.only_signed_text(c.shown)
                }
                None => PgpView::of(body.clone()),
            }
        }
        PgpPayload::Encrypted(data) => decrypt(body, &data, key, false),
        PgpPayload::InlineEncrypted(text) => {
            let Some(block) = inline_block(&text) else { return PgpView::of(body.clone()) };
            // The text around the block, an HTML version that says more than that, and files weren't encrypted.
            let rest = body.text.as_deref().unwrap_or(&text).replacen(&block, "\n", 1).lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
            let words = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            let html: Vec<String> = Some(&body.html).filter(|h| !h.is_empty()).filter(|h| {
                let said = h.iter().map(|h| crate::mail::html_doc::to_plain_text(h)).collect::<Vec<_>>().join("\n");
                let block = said.find("-----BEGIN PGP MESSAGE-----").and_then(|i| said[i..].find("-----END PGP MESSAGE-----").map(|e| said[i..i + e + 25].to_string()));
                words(&block.map_or(said.clone(), |b| said.replacen(&b, "", 1))) != words(&rest)
            }).cloned().unwrap_or_default();
            let mut only = body.clone();
            let around = mime::Shown { text: (!rest.is_empty()).then_some(rest), html, attachments: std::mem::take(&mut only.attachments), inline_images: std::mem::take(&mut only.inline_images) };
            only.outside = (!around.is_empty()).then(|| Box::new(around));
            (only.text, only.html, only.has_remote_content, only.pgp) = (None, vec![], false, None);
            let part = only.outside.is_some();
            let mut v = decrypt(&only, block.as_bytes(), key, true);
            if v.error.is_none() && v.locked.is_none() {
                if let Some(inner) = v.inner.take() {
                    let clear = String::from_utf8_lossy(&inner).to_string();
                    // Signed in cleartext, then encrypted: check that signature too.
                    let c = pe::parse_cleartext(&clear);
                    let all = c.as_ref().map(|c| c.around.as_ref().unwrap_or(&c.shown).clone()).unwrap_or_else(|| clear.clone());
                    // A signature over all that was encrypted covers the text around a signed text in there too.
                    let signed = if v.signature.is_some() { all.clone() } else { c.as_ref().map_or_else(String::new, |c| c.shown.clone()) };
                    if v.signature.is_none() {
                        v.signature = c.as_ref().map(|c| pe::verify_cleartext(c, &lookup));
                    }
                    only.text = Some(all);
                    only.decrypted = true;
                    v.body = only;
                    v = v.only_signed_text(signed);
                }
            }
            v.part_encrypted = part;
            v
        }
        PgpPayload::SmimeSigned { content, signature, inside } => {
            let mut v = PgpView::of(body.clone());
            v.smime = true;
            v.smime_signature = Some(smime_check(Some(&content), &signature).0);
            v.only_signed(inside)
        }
        PgpPayload::SmimeOpaque(data) => smime_opaque(body, &data, false),
        PgpPayload::SmimeEncrypted(data) => match smime_decrypt(&data) {
            Ok(inner) => {
                let (dec, signed) = mime::decrypted_body(body, &inner);
                let mut shown = dec;
                shown.smime_encrypted = true;
                let mut v = match signed {
                    Some(PgpPayload::SmimeSigned { content, signature, inside }) => {
                        let mut v = PgpView::of(shown);
                        v.smime_signature = Some(smime_check(Some(&content), &signature).0);
                        v.only_signed(inside)
                    }
                    Some(PgpPayload::SmimeOpaque(d)) => smime_opaque(&shown, &d, true),
                    _ => PgpView::of(shown),
                };
                v.encrypted = true;
                v.smime = true;
                if v.whole.is_none() {
                    v = v.apart_from_outside();
                }
                if v.inner.is_none() {
                    v.inner = Some(inner);
                }
                v
            }
            Err(e) => {
                let mut v = PgpView::of(plain);
                v.encrypted = true;
                v.smime = true;
                v.error = Some(smime_friendly(e));
                v.apart_from_outside()
            }
        },
    }
}

fn inline_block(text: &str) -> Option<String> {
    let start = text.lines().scan(0usize, |pos, l| {
        let p = *pos;
        *pos += l.len() + 1;
        Some((p, l))
    });
    for (p, l) in start {
        if l.trim_start_matches([' ', '\t']).starts_with("-----BEGIN PGP MESSAGE-----") {
            let end_marker = "-----END PGP MESSAGE-----";
            let rest = &text[p..];
            let e = rest.find(end_marker)? + end_marker.len();
            return Some(rest[..e].to_string());
        }
    }
    None
}

fn decrypt(body: &MessageBody, data: &[u8], key: Option<&UnlockedKey>, inline: bool) -> PgpView {
    let ids = pe::recipients(data);
    let mine: Vec<pgpkeys::StoredKey> = pgpkeys::secret_keys().into_iter().filter(|k| ids.contains(&0) || ids.iter().any(|id| k.key.has_key_id(*id))).collect();
    let mut locked = body.clone();
    if !inline {
        locked.text = None;
    }
    locked.html.clear();
    locked.attachments.clear();
    locked.inline_images.clear();
    locked.has_remote_content = false;
    locked.pgp = None;
    if mine.is_empty() {
        let mut v = PgpView::of(locked);
        v.encrypted = true;
        v.error = Some(pgp_friendly(pe::PgpFailure::NoSecretKey));
        return v.apart_from_outside();
    }
    let mut open: Vec<UnlockedKey> = key.cloned().into_iter().collect();
    for k in &mine {
        if let Some(u) = unlocked_key(&k.info.fingerprint) {
            if !open.iter().any(|o| o.fingerprint == u.fingerprint) {
                open.push(u);
            }
        }
    }
    if open.is_empty() {
        let mut v = PgpView::of(locked);
        v.encrypted = true;
        v.locked = Some(mine[0].info.clone());
        return v.apart_from_outside();
    }
    match pe::decrypt(data, &open, &lookup) {
        Ok(dec) => {
            if inline {
                let mut v = PgpView::of(locked);
                v.encrypted = true;
                v.signature = dec.signature;
                v.inner = Some(dec.data);
                return v;
            }
            let (mut inner, signed) = mime::decrypted_body(body, &dec.data);
            // (An S/MIME signature in there isn't taken apart, so nothing stands around it.)
            inner.outside = body.outside.clone();
            let mut v = PgpView::of(inner);
            v.encrypted = true;
            v.inner = Some(dec.data);
            match (dec.signature, signed) {
                (None, Some(PgpPayload::Signed { content, signature, inside })) => {
                    v.signature = Some(pe::verify_detached(&content, &signature, &lookup));
                    v.only_signed(inside)
                }
                (sig, _) => {
                    v.signature = sig;
                    v.apart_from_outside()
                }
            }
        }
        Err(e) => {
            let mut v = PgpView::of(locked);
            v.encrypted = true;
            v.error = Some(pgp_friendly(e));
            v.apart_from_outside()
        }
    }
}

/// An S/MIME signature check that never fails the whole message: a broken signature reads as "bad".
pub fn smime_check(content: Option<&[u8]>, signature: &[u8]) -> (SmimeSigView, Option<Vec<u8>>) {
    let v = se::verify(content, signature);
    let status = match v.status {
        se::SigStatus::Valid => SmimeSigStatus::Valid,
        se::SigStatus::Bad => SmimeSigStatus::Bad,
        se::SigStatus::Unsupported => SmimeSigStatus::Unsupported,
        se::SigStatus::NoCert => SmimeSigStatus::NoCert,
    };
    let info = v.signer.as_ref().and_then(|s| se::info(s).ok());
    let trusted = status == SmimeSigStatus::Valid && v.signer.as_ref().is_some_and(|s| se::trusted(s, &v.certs));
    let offer = v.signer.clone().filter(|_| status == SmimeSigStatus::Valid && info.as_ref().is_some_and(|i| i.can_encrypt && smimecerts::get(&i.fingerprint).is_none()));
    (SmimeSigView { status, signer: info, trusted, offer }, v.content)
}

fn smime_opaque(body: &MessageBody, data: &[u8], encrypted: bool) -> PgpView {
    let (sig, content) = smime_check(None, data);
    let Some(content) = content else {
        let mut b = body.clone();
        b.pgp = None;
        let mut v = PgpView::of(b);
        v.encrypted = encrypted;
        v.smime = true;
        v.smime_signature = Some(sig);
        return v.apart_from_outside();
    };
    let (mut shown, _) = mime::decrypted_body(body, &content);
    shown.decrypted = encrypted;
    let mut v = PgpView::of(shown);
    v.encrypted = encrypted;
    v.smime = true;
    v.smime_signature = Some(sig);
    v.unwrapped = true;
    v.inner = Some(content);
    v.apart_from_outside()
}

fn smime_decrypt(data: &[u8]) -> Result<Vec<u8>, se::SmimeFailure> {
    let ids = smimecerts::identities();
    if ids.is_empty() {
        return Err(se::SmimeFailure::NotForYou);
    }
    se::decrypt(data, &ids)
}

/// Keeps the certificate of someone whose signature checked out, for encrypting to them later.
pub fn keep_cert(cert: &[u8]) {
    smimecerts::import_contacts(&[cert.to_vec()]);
}

/// The sender's key from their Autocrypt header, when it's for their address and isn't on the phone yet.
pub fn autocrypt_offer(body: &MessageBody) -> Option<KeyOffer> {
    let header = pe::autocrypt_parse(body.autocrypt.as_deref()?)?;
    let from = body.header.as_ref()?.from.as_ref()?.email.trim().to_lowercase();
    if header.addr != from {
        return None;
    }
    let key = pe::read_keys(&header.key_data).ok()?.into_iter().next().map(|k| pe::public_of(&k))?;
    let info = pe::info(&key);
    if !info.emails().contains(&from) || pgpkeys::get(&info.fingerprint).is_some() {
        return None;
    }
    Some(KeyOffer { replaces: !pgpkeys::any_for_email(&from).is_empty(), info, key })
}

// ------------------------------------------------------------------ sending

fn recipients(d: &Draft) -> Vec<String> {
    let mut v: Vec<String> = d.to.iter().chain(&d.cc).chain(&d.bcc).map(|a| a.email.trim().to_lowercase()).collect();
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
    v
}

/// Recipients of [d] with no OpenPGP key to encrypt to.
pub fn missing_keys(d: &Draft) -> Vec<String> {
    recipients(d).into_iter().filter(|e| pgpkeys::for_email(e).is_empty()).collect()
}

/// Recipients of [d] with no S/MIME certificate to encrypt to.
pub fn missing_certs(d: &Draft) -> Vec<String> {
    recipients(d).into_iter().filter(|e| smimecerts::for_email(e).is_empty()).collect()
}

/// What [d] needs to be sent encrypted and/or signed with OpenPGP, or None for a plain message.
pub fn pgp_outgoing(a: &Account, d: &Draft, signer: Option<UnlockedKey>) -> Result<Option<PgpOutgoing>, MailError> {
    if d.smime || (!d.encrypt && !d.sign) {
        return Ok(None);
    }
    let own = a
        .pgp_key
        .as_deref()
        .and_then(pgpkeys::get)
        .filter(|k| k.key.is_secret())
        .ok_or_else(|| MailError::other(t("This account has no OpenPGP key. Pick or make one in the account's settings, or turn Encrypt and Sign off.")))?;
    let sig = if d.sign {
        Some(signer.or_else(|| unlocked_key(&own.info.fingerprint)).ok_or_else(|| MailError::other(t("Your key is locked: enter its passphrase to sign")))?)
    } else {
        None
    };
    let to = if d.encrypt {
        let missing = missing_keys(d);
        if !missing.is_empty() {
            return Err(MailError::other(f("No key to encrypt to for {list}", &[("list", &missing.join(", "))])));
        }
        let mut keys: Vec<pe::Key> = recipients(d).iter().filter_map(|e| pgpkeys::for_email(e).into_iter().next().map(|k| pe::public_of(&k.key))).collect();
        // Encrypted to yourself too, so you can read it in Sent.
        if !pe::encryption_key_usable(&own.key) {
            return Err(MailError::other(t("Your own key can't be encrypted to (it has expired or was revoked)")));
        }
        keys.push(pe::public_of(&own.key));
        keys
    } else {
        vec![]
    };
    Ok(Some(PgpOutgoing { encrypt_to: to, signer: sig }))
}

/// What [d] needs to be sent encrypted and/or signed with S/MIME, or None when it isn't.
pub fn smime_outgoing(a: &Account, d: &Draft) -> Result<Option<SmimeOutgoing>, MailError> {
    if !d.smime || (!d.encrypt && !d.sign) {
        return Ok(None);
    }
    let own = a
        .smime_cert
        .as_deref()
        .and_then(smimecerts::get)
        .and_then(|c| c.identity.clone().map(|i| (c.info, i)))
        .ok_or_else(|| MailError::other(t("This account has no S/MIME certificate. Import yours under Settings › S/MIME certificates, or turn Encrypt and Sign off.")))?;
    let now = crate::mail::now_ms();
    if d.sign && (!own.0.can_sign || own.0.expired(now)) {
        return Err(MailError::other(t("Your S/MIME certificate has expired or isn't meant for this (signing or encrypting).")));
    }
    let to = if d.encrypt {
        let missing = missing_certs(d);
        if !missing.is_empty() {
            return Err(MailError::other(f("No S/MIME certificate for {list}. Turn Encrypt off, or ask them for a signed message first.", &[("list", &missing.join(", "))])));
        }
        if !own.0.can_encrypt {
            return Err(MailError::other(t("Your S/MIME certificate has expired or isn't meant for this (signing or encrypting).")));
        }
        let mut v: Vec<Vec<u8>> = recipients(d).iter().filter_map(|e| smimecerts::for_email(e).into_iter().next().map(|c| c.cert)).collect();
        v.push(own.1.cert().to_vec());
        v
    } else {
        vec![]
    };
    Ok(Some(SmimeOutgoing { signer: if d.sign { Some(own.1) } else { None }, encrypt_to: to }))
}

/// The Autocrypt header for [a], when it's turned on and the account has a key.
pub fn autocrypt_header(a: &Account) -> Option<String> {
    if !a.autocrypt {
        return None;
    }
    let own = pgpkeys::get(a.pgp_key.as_deref()?)?;
    Some(pe::autocrypt_build(&a.email.trim().to_lowercase(), &pe::public_bytes(&own.key)))
}

/// A signature line, for people: (title, detail, problem).
pub fn describe(sig: &SigCheck, from: Option<&str>) -> (String, Option<String>, bool) {
    match sig.status {
        SigStatus::Valid => {
            let who = sig.signer_user_ids.first().cloned().unwrap_or_else(|| pe::key_id_text(sig.key_id));
            let other = from.map(|f| f.trim().to_lowercase()).filter(|f| !sig.signer_emails().contains(f));
            let detail = if sig.key_problem {
                Some(t("The key has expired or was revoked, or isn't meant for signing").to_string())
            } else {
                other.map(|_| f("The key is for {address}, not the sender's address", &[("address", &sig.signer_emails().join(", "))]))
            };
            let problem = detail.is_some();
            (f("Signed by {name}", &[("name", &who)]), detail, problem)
        }
        SigStatus::UnknownKey => (t("Signed with an unknown key").into(), Some(f("Key {id} isn't on this phone, so the signature can't be checked", &[("id", &pe::key_id_text(sig.key_id))])), true),
        SigStatus::Bad => (t("Bad signature").into(), Some(t("This message was changed after it was signed, or the signature is forged").into()), true),
    }
}
