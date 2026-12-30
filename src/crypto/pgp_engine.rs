//! OpenPGP with rPGP: keys, encrypting, signing, decrypting and checking signatures.
//! No GTK code here, so all of it is tested on the computer.
//!
//! Keys are made as version 4 keys with the classic algorithms (EdDSA and Curve25519 ECDH, or RSA) that every
//! OpenPGP program reads, including GnuPG, Thunderbird and Proton. Messages are encrypted with AES-256 and an
//! integrity check (SEIPD version 1, "MDC"), compressed, and signed with SHA-256.
//!
//! rPGP reads and writes the packets but has no idea of a certificate's validity (expiry, revocation, key
//! flags), so that part is done here, in [`CertView`].

use std::collections::HashSet;
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use pgp::composed::{
    ArmorOptions, DecryptionOptions, DetachedSignature, EncryptionCaps, Esk, Message, MessageBuilder,
    PublicOrSecret, SecretKeyParamsBuilder, SignedKeyDetails, SignedPublicKey, SignedPublicSubKey,
    SignedSecretKey, SubkeyParamsBuilder, TheRing,
};
use pgp::crypto::ecc_curve::ECCCurve;
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::public_key::PublicKeyAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::packet::{
    Features, KeyFlags, Packet, PacketParser, Signature, SignatureConfig, SignatureType, Subpacket, SubpacketData,
    SubpacketType,
};
use pgp::ser::Serialize;
use pgp::types::{
    CompressionAlgorithm, DecryptionKey, EskType, ExpirationDuration, KeyDetails, KeyId, Password, PlainSecretParams, PublicParams,
    S2kParams, SecretParams, SigningKey, StringToKey, Tag, Timestamp,
};
use rand10::{Rng, RngExt};

/// The system-seeded generator of the rand version the OpenPGP library is built on.
fn thread_rng() -> rand10::rngs::ThreadRng {
    rand10::rng()
}
use sha1::{Digest, Sha1};

/// Keys bigger than this aren't read (a normal key is a few kilobytes).
pub const MAX_KEY_BYTES: usize = 2 * 1024 * 1024;

/// Decrypted content bigger than this isn't kept.
pub const MAX_PLAIN_BYTES: usize = 64 * 1024 * 1024;

// ---------------------------------------------------------------------- types

/// The kind of key MailCtrl makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyType {
    /// Ed25519 for signing and Curve25519 (X25519) for encryption: small, fast, and what GnuPG makes by default.
    Curve25519,
    /// RSA with 4096 bits, for people writing to very old OpenPGP software.
    Rsa4096,
}

/// What MailCtrl shows about a key.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct KeyInfo {
    /// The primary key's fingerprint, 40 hex digits (64 for version 6 keys), upper case.
    pub fingerprint: String,
    pub key_id: u64,
    pub user_ids: Vec<String>,
    /// Milliseconds since 1970.
    pub created: i64,
    /// When the key stops working (milliseconds since 1970), or None when it never expires.
    pub expires: Option<i64>,
    pub revoked: bool,
    /// It has a valid key to encrypt to right now.
    pub can_encrypt: bool,
    /// It has a valid key to sign with right now.
    pub can_sign: bool,
    /// The secret key is here too (it's one of your own keys).
    pub secret: bool,
    /// The secret key needs a passphrase.
    pub protected: bool,
    pub algorithm: String,
}

impl KeyInfo {
    /// The addresses in the user IDs, lower case, each once.
    pub fn emails(&self) -> Vec<String> {
        unique_emails(&self.user_ids)
    }

    pub fn primary_user_id(&self) -> String {
        self.user_ids.first().cloned().unwrap_or_default()
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        matches!(self.expires, Some(e) if e <= now_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigStatus {
    /// Checked against a known key, and it matches.
    Valid,
    /// Signed with a key that isn't known here, so it can't be checked.
    UnknownKey,
    /// The signature doesn't match: the message was changed, or the signature is forged.
    Bad,
}

/// What checking a signature found.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct SigCheck {
    pub status: SigStatus,
    /// The key ID the signature names.
    pub key_id: u64,
    /// The signer's key (primary fingerprint), when it's known.
    pub signer_fingerprint: Option<String>,
    pub signer_user_ids: Vec<String>,
    /// When it was signed, milliseconds since 1970.
    pub created: Option<i64>,
    /// Valid, but the key has expired or was revoked, or isn't meant for signing.
    pub key_problem: bool,
}

impl SigCheck {
    fn new(status: SigStatus, key_id: u64) -> Self {
        SigCheck {
            status,
            key_id,
            signer_fingerprint: None,
            signer_user_ids: Vec::new(),
            created: None,
            key_problem: false,
        }
    }

    pub fn signer_emails(&self) -> Vec<String> {
        unique_emails(&self.signer_user_ids)
    }
}

/// OpenPGP data that can't be used; says why, for showing it to people.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PgpFailure {
    /// Not OpenPGP data (or not the kind expected).
    NotPgp,
    /// Encrypted, but not to any of your keys; or a key without its secret part.
    NoSecretKey,
    /// Damaged, or changed on the way.
    Broken,
    /// Encrypted without integrity protection, which can be tampered with (EFAIL): refused.
    NotProtected,
    /// Too big to handle.
    TooBig,
    /// A recipient has no key to encrypt to.
    NoEncryptionKey,
    /// Your key can't sign (expired, revoked, or no signing key).
    NoSigningKey,
    /// The passphrase didn't open the secret key.
    WrongPassphrase,
}

impl std::fmt::Display for PgpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            PgpFailure::NotPgp => "Not OpenPGP data",
            PgpFailure::NoSecretKey => "Not encrypted to any of your keys",
            PgpFailure::Broken => "Damaged OpenPGP data",
            PgpFailure::NotProtected => "Encrypted without integrity protection",
            PgpFailure::TooBig => "Too big",
            PgpFailure::NoEncryptionKey => "A recipient has no key to encrypt to",
            PgpFailure::NoSigningKey => "The key can't sign",
            PgpFailure::WrongPassphrase => "Wrong passphrase",
        };
        f.write_str(s)
    }
}

impl std::error::Error for PgpFailure {}

#[derive(Clone)]
enum KeyData {
    Public(SignedPublicKey),
    Secret(SignedSecretKey),
}

/// A public or secret key (a whole certificate / transferable key).
#[derive(Clone)]
pub struct Key {
    data: KeyData,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key({}{})", self.fingerprint(), if self.is_secret() { ", secret" } else { "" })
    }
}

impl Key {
    /// The binary transferable key (public or secret, as it is).
    pub fn to_bytes(&self) -> Vec<u8> {
        match &self.data {
            KeyData::Public(k) => k.to_bytes(),
            KeyData::Secret(k) => k.to_bytes(),
        }
        .unwrap_or_default()
    }

    /// The first key in binary data written by [`Key::to_bytes`].
    pub fn from_bytes(b: &[u8]) -> Result<Key, PgpFailure> {
        if b.len() > MAX_KEY_BYTES {
            return Err(PgpFailure::TooBig);
        }
        parse_binary_keys(b).into_iter().next().ok_or(PgpFailure::NotPgp)
    }

    pub fn is_secret(&self) -> bool {
        matches!(self.data, KeyData::Secret(_))
    }

    pub fn fingerprint(&self) -> String {
        match &self.data {
            KeyData::Public(k) => hex_fp(&k.primary_key),
            KeyData::Secret(k) => hex_fp(&k.primary_key),
        }
    }

    /// Whether the primary key or one of the subkeys has this key ID.
    pub fn has_key_id(&self, id: u64) -> bool {
        match &self.data {
            KeyData::Public(k) => {
                key_id_of(&k.primary_key) == id || k.public_subkeys.iter().any(|s| key_id_of(&s.key) == id)
            }
            KeyData::Secret(k) => {
                key_id_of(&k.primary_key) == id
                    || k.public_subkeys.iter().any(|s| key_id_of(&s.key) == id)
                    || k.secret_subkeys.iter().any(|s| key_id_of(&s.key) == id)
            }
        }
    }

    fn public(&self) -> SignedPublicKey {
        match &self.data {
            KeyData::Public(k) => k.clone(),
            KeyData::Secret(k) => k.to_public_key(),
        }
    }
}

/// A secret key opened with its passphrase. Lives in memory only, for as long as the passphrase is remembered.
#[derive(Clone)]
pub struct UnlockedKey {
    pub fingerprint: String,
    /// The key with the passphrase protection taken off the parts that could be opened.
    key: SignedSecretKey,
    /// Key IDs of the parts whose secret is here and open.
    open: HashSet<u64>,
}

impl std::fmt::Debug for UnlockedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UnlockedKey({})", self.fingerprint)
    }
}

/// A decrypted message: its content, and its signature when it was signed too.
pub struct Decrypted {
    pub data: Vec<u8>,
    pub signature: Option<SigCheck>,
}

/// A cleartext-signed text ("-----BEGIN PGP SIGNED MESSAGE-----"), as it reads and as it was signed.
pub struct Cleartext {
    /// The signed text itself: all that may be shown as signed.
    pub shown: String,
    /// The whole text with the armor lines taken out, when there is more than what was signed.
    pub around: Option<String>,
    /// What was signed: the signed lines, trailing spaces removed, joined with CRLF.
    pub signed: Vec<u8>,
    pub signature: Vec<u8>,
}

// ---------------------------------------------------------------------- names

fn is_java_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r')
}

/// "local@domain" with no spaces or angle brackets, and something on both sides of an '@'.
fn looks_like_email(s: &str) -> bool {
    if s.is_empty() || s.chars().any(|c| c == '<' || c == '>' || is_java_space(c)) {
        return false;
    }
    let chars: Vec<char> = s.chars().collect();
    chars.iter().enumerate().any(|(i, &c)| c == '@' && i > 0 && i < chars.len() - 1)
}

/// The address in a user ID ("Name <a@b>" or just "a@b"), in lower case.
pub fn email_of(user_id: &str) -> Option<String> {
    let mut found: Option<&str> = None;
    let mut rest = user_id;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        match after.find(['<', '>']) {
            Some(end) if after.as_bytes()[end] == b'>' => {
                let inner = &after[..end];
                if looks_like_email(inner) {
                    found = Some(inner);
                    rest = &after[end + 1..];
                    continue;
                }
                rest = after;
            }
            _ => rest = after,
        }
    }
    let email = match found {
        Some(e) => Some(e),
        None => {
            let t = user_id.trim();
            if looks_like_email(t) { Some(t) } else { None }
        }
    };
    email.map(|e| e.to_lowercase())
}

fn unique_emails(user_ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in user_ids.iter().filter_map(|u| email_of(u)) {
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

/// "1234 5678 9ABC …": a fingerprint in groups of four, for reading out and comparing.
pub fn pretty(fingerprint: &str) -> String {
    let chars: Vec<char> = fingerprint.chars().collect();
    chars.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// "0x1234ABCD5678EF90"
pub fn key_id_text(key_id: u64) -> String {
    format!("0x{key_id:016X}")
}

fn hex_fp(k: &impl KeyDetails) -> String {
    format!("{:X}", k.fingerprint())
}

fn id_u64(id: &KeyId) -> u64 {
    let b = id.as_ref();
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_be_bytes(a)
}

fn key_id_of(k: &impl KeyDetails) -> u64 {
    id_u64(&k.legacy_key_id())
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------------- armor

/// One armored block: what it says it is ("PUBLIC KEY BLOCK", "MESSAGE", …) and its binary content.
struct Block {
    typ: String,
    data: Vec<u8>,
}

/// Whether the bytes look like armored text rather than binary OpenPGP data.
fn is_armored(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(64 * 1024)];
    head.windows(15).any(|w| w == b"-----BEGIN PGP ")
}

fn split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' => {
                out.push(&text[start..i]);
                if i + 1 < b.len() && b[i + 1] == b'\n' {
                    i += 1;
                }
                start = i + 1;
            }
            b'\n' => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&text[start..]);
    out
}

fn base64_lenient() -> base64::engine::GeneralPurpose {
    let cfg = base64::engine::GeneralPurposeConfig::new()
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, cfg)
}

/// The armor type of a "-----BEGIN PGP …-----" line ([A-Z0-9 ,/]+), or None.
fn begin_type(line: &str) -> Option<&str> {
    let t = line.strip_prefix("-----BEGIN PGP ")?.strip_suffix("-----")?;
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || " ,/".contains(c)) {
        return None;
    }
    Some(t)
}

fn is_armor_header(line: &str) -> bool {
    let mut chars = line.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    for c in chars {
        if c == ':' {
            return true;
        }
        if !(c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
    }
    false
}

/// The base64 lines of one block: armor headers (before the first blank line) and the checksum dropped.
fn decode_block(body: &[String]) -> Option<Vec<u8>> {
    let mut k = 0;
    // Headers ("Version: …", "Comment: …") come first; base64 never contains a colon.
    while k < body.len() && !body[k].is_empty() && is_armor_header(&body[k]) {
        k += 1;
    }
    let mut data = String::new();
    for line in &body[k..] {
        if line.is_empty() {
            continue;
        }
        // "=AbCd": the optional CRC-24 checksum (base64 lines never start with '=').
        if line.starts_with('=') {
            break;
        }
        data.extend(line.chars().filter(|c| c.is_ascii_alphanumeric() || "+/=".contains(*c)));
    }
    if data.is_empty() {
        return None;
    }
    base64_lenient().decode(data).ok()
}

/// Every armored block in the text, in order. Cleartext-signed messages ("SIGNED MESSAGE") are skipped: their
/// text isn't base64. Quoted blocks ("> -----BEGIN …") are left alone on purpose. Pasted, mailed and
/// hand-edited blocks still open: text around them, CRLF or LF, indented lines, headers or none, with or without
/// the checksum line.
fn armor_blocks(text: &str) -> Vec<Block> {
    let lines = split_lines(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(typ) = begin_type(lines[i].trim()) else {
            i += 1;
            continue;
        };
        let end = format!("-----END PGP {typ}-----");
        let mut j = i + 1;
        let mut body = Vec::new();
        while j < lines.len() && lines[j].trim() != end {
            body.push(lines[j].trim().to_string());
            j += 1;
        }
        if j >= lines.len() {
            break; // no END line: not a usable block
        }
        if typ != "SIGNED MESSAGE" {
            if let Some(data) = decode_block(&body) {
                out.push(Block { typ: typ.to_string(), data });
            }
        }
        i = j + 1;
    }
    out
}

/// The binary content: decoded from armor when it's armored (the first block of one of `types`), or as is.
fn binary(bytes: &[u8], types: &[&str]) -> Result<Vec<u8>, PgpFailure> {
    if !is_armored(bytes) {
        return Ok(bytes.to_vec());
    }
    let text = String::from_utf8_lossy(bytes);
    armor_blocks(&text)
        .into_iter()
        .find(|b| types.is_empty() || types.contains(&b.typ.as_str()))
        .map(|b| b.data)
        .ok_or(PgpFailure::NotPgp)
}

// ---------------------------------------------------------------------- keys

fn s2k_params<R: Rng + rand10::CryptoRng>(rng: &mut R) -> S2kParams {
    let mut iv = vec![0u8; 16];
    rng.fill(&mut iv[..]);
    // 0xE0: about 16 million bytes hashed per try, so guessing passphrases is slow.
    S2kParams::Cfb {
        sym_alg: SymmetricKeyAlgorithm::AES256,
        s2k: StringToKey::new_iterated(&mut *rng, HashAlgorithm::Sha256, 0xE0),
        iv: iv.into(),
    }
}

fn sp(data: SubpacketData) -> Result<Subpacket, PgpFailure> {
    Subpacket::regular(data).map_err(|_| PgpFailure::Broken)
}

/// The smaller prime of an RSA key first, as OpenPGP asks (RFC 9580, 5.5.5.1): rPGP leaves them as they come, and newer versions of
/// GnuPG say "Bad secret key" to the other order. For a key without a passphrase yet.
fn primes_in_order(key: &mut SignedSecretKey) -> Result<(), PgpFailure> {
    let k = &key.primary_key;
    if let Some(secret) = in_order(k.secret_params(), k.public_key())? {
        key.primary_key = pgp::packet::SecretKey::new(k.public_key().clone(), secret).map_err(|_| PgpFailure::Broken)?;
    }
    for sub in &mut key.secret_subkeys {
        let k = &sub.key;
        if let Some(secret) = in_order(k.secret_params(), k.public_key())? {
            sub.key = pgp::packet::SecretSubkey::new(k.public_key().clone(), secret).map_err(|_| PgpFailure::Broken)?;
        }
    }
    Ok(())
}

/// The secret half with p and q changed over, None when p is the smaller one already. (The number u that belongs to them is worked
/// out again by rPGP whenever it writes the key.)
fn in_order(secret: &SecretParams, public: &impl KeyDetails) -> Result<Option<SecretParams>, PgpFailure> {
    let SecretParams::Plain(PlainSecretParams::RSA(k)) = secret else { return Ok(None) };
    let (d, p, q, u) = k.to_bytes().map_err(|_| PgpFailure::Broken)?;
    let mut numbers = [d, q, p, u];
    let out = swapped(&numbers, public);
    for n in &mut numbers {
        crate::data::guard::wipe(n);
    }
    out
}

/// (`numbers`: d, then the two primes already changed over, then u.)
fn swapped(numbers: &[Vec<u8>; 4], public: &impl KeyDetails) -> Result<Option<SecretParams>, PgpFailure> {
    let [_, q, p, _] = numbers;
    let first = |x: &[u8]| x.iter().position(|b| *b != 0).unwrap_or(x.len());
    if (p.len() - first(p), &p[first(p)..]) < (q.len() - first(q), &q[first(q)..]) {
        return Ok(None);
    }
    // (Room for all of it at once: a buffer that grows leaves copies behind.)
    let mut body = Vec::with_capacity(numbers.iter().map(|n| n.len() + 2).sum());
    let written = numbers.iter().try_for_each(|n| pgp::types::Mpi::from_slice(n).to_writer(&mut body));
    let plain = written.is_ok().then(|| PlainSecretParams::try_from_reader_no_checksum(&body[..], public.version(), public.algorithm(), public.public_params()));
    crate::data::guard::wipe(&mut body);
    Ok(Some(SecretParams::Plain(plain.and_then(|p| p.ok()).ok_or(PgpFailure::Broken)?)))
}

/// Makes a new key for `email`, protected with `passphrase` (AES-256, iterated and salted SHA-256; none when
/// empty), valid for `valid_seconds` (0 = no end date).
pub fn generate(
    name: &str,
    email: &str,
    passphrase: &str,
    kind: KeyType,
    valid_seconds: u64,
) -> Result<Key, PgpFailure> {
    let user_id = if name.trim().is_empty() {
        format!("<{}>", email.trim())
    } else {
        format!("{} <{}>", name.trim(), email.trim())
    };
    let (primary_type, sub_type) = match kind {
        KeyType::Curve25519 => (pgp::composed::KeyType::Ed25519Legacy, pgp::composed::KeyType::ECDH(ECCCurve::Curve25519Legacy)),
        KeyType::Rsa4096 => (pgp::composed::KeyType::Rsa(4096), pgp::composed::KeyType::Rsa(4096)),
    };
    let mut rng = thread_rng();
    let pw = if passphrase.is_empty() { None } else { Some(passphrase.to_string()) };

    let mut sub = SubkeyParamsBuilder::default();
    sub.key_type(sub_type).can_encrypt(EncryptionCaps::All);
    let mut params = SecretKeyParamsBuilder::default();
    params
        .key_type(primary_type)
        .can_certify(true)
        .can_sign(true)
        .primary_user_id(user_id)
        .subkey(sub.build().map_err(|_| PgpFailure::Broken)?);
    let mut key = params
        .build()
        .map_err(|_| PgpFailure::Broken)?
        .generate(&mut rng)
        .map_err(|_| PgpFailure::Broken)?;
    if kind == KeyType::Rsa4096 {
        primes_in_order(&mut key)?;
    }
    if let Some(pw) = pw.as_deref().map(Password::from) {
        key.primary_key.set_password_with_s2k(&pw, s2k_params(&mut rng)).map_err(|_| PgpFailure::Broken)?;
        for sub in &mut key.secret_subkeys {
            sub.key.set_password_with_s2k(&pw, s2k_params(&mut rng)).map_err(|_| PgpFailure::Broken)?;
        }
    }

    // rPGP's own self-signatures carry no key expiry and fixed preferences: made again here, the way MailCtrl wants
    // them (SHA-512, like the Android app).
    let password: Password = pw.as_deref().map(Password::from).unwrap_or_else(Password::empty);
    let now = Timestamp::now();
    let expiry = if valid_seconds > 0 {
        let secs = u32::try_from(valid_seconds).unwrap_or(u32::MAX);
        std::num::NonZero::new(secs).map(ExpirationDuration::from_secs)
    } else {
        None
    };
    let primary = key.primary_key.clone();
    let mut flags = KeyFlags::default();
    flags.set_certify(true);
    flags.set_sign(true);
    let mut features = Features::new();
    features.set_seipd_v1(true);
    let mut cert = SignatureConfig::v4(SignatureType::CertPositive, primary.algorithm(), HashAlgorithm::Sha512);
    cert.hashed_subpackets = vec![
        sp(SubpacketData::SignatureCreationTime(now))?,
        sp(SubpacketData::IssuerFingerprint(primary.fingerprint()))?,
        sp(SubpacketData::KeyFlags(flags))?,
    ];
    if let Some(e) = expiry {
        cert.hashed_subpackets.push(sp(SubpacketData::KeyExpirationTime(e))?);
    }
    cert.hashed_subpackets.extend([
        sp(SubpacketData::PreferredSymmetricAlgorithms(
            vec![SymmetricKeyAlgorithm::AES256, SymmetricKeyAlgorithm::AES192, SymmetricKeyAlgorithm::AES128].into(),
        ))?,
        sp(SubpacketData::PreferredHashAlgorithms(
            vec![HashAlgorithm::Sha512, HashAlgorithm::Sha384, HashAlgorithm::Sha256, HashAlgorithm::Sha224].into(),
        ))?,
        sp(SubpacketData::PreferredCompressionAlgorithms(
            vec![
                CompressionAlgorithm::ZLIB,
                CompressionAlgorithm::BZip2,
                CompressionAlgorithm::ZIP,
                CompressionAlgorithm::Uncompressed,
            ]
            .into(),
        ))?,
        sp(SubpacketData::Features(features))?,
        sp(SubpacketData::IsPrimary(true))?,
    ]);
    cert.unhashed_subpackets = vec![sp(SubpacketData::IssuerKeyId(primary.legacy_key_id()))?];
    let user = key.details.users.first_mut().ok_or(PgpFailure::Broken)?;
    let sig = cert
        .sign_certification(&primary, primary.public_key(), &password, Tag::UserId, &user.id)
        .map_err(|_| PgpFailure::Broken)?;
    user.signatures = vec![sig];

    for subkey in &mut key.secret_subkeys {
        let mut flags = KeyFlags::default();
        flags.set_encrypt_comms(true);
        flags.set_encrypt_storage(true);
        let mut bind = SignatureConfig::v4(SignatureType::SubkeyBinding, primary.algorithm(), HashAlgorithm::Sha512);
        bind.hashed_subpackets = vec![
            sp(SubpacketData::SignatureCreationTime(now))?,
            sp(SubpacketData::IssuerFingerprint(primary.fingerprint()))?,
            sp(SubpacketData::KeyFlags(flags))?,
        ];
        if let Some(e) = expiry {
            bind.hashed_subpackets.push(sp(SubpacketData::KeyExpirationTime(e))?);
        }
        bind.unhashed_subpackets = vec![sp(SubpacketData::IssuerKeyId(primary.legacy_key_id()))?];
        let sig = bind
            .sign_subkey_binding(&primary, primary.public_key(), &password, subkey.key.public_key())
            .map_err(|_| PgpFailure::Broken)?;
        subkey.signatures = vec![sig];
    }
    Ok(Key { data: KeyData::Secret(key) })
}

/// Keys one after the other in binary data; stops at the first one that can't be read.
fn parse_binary_keys(bytes: &[u8]) -> Vec<Key> {
    let mut found = Vec::new();
    let Ok(iter) = PublicOrSecret::from_bytes_many(bytes) else {
        return found;
    };
    for item in iter {
        match item {
            Ok(PublicOrSecret::Public(k)) => found.push(Key { data: KeyData::Public(k) }),
            Ok(PublicOrSecret::Secret(k)) => found.push(Key { data: KeyData::Secret(k) }),
            Err(_) => break,
        }
    }
    found
}

/// Every key in the bytes: armored (any number of blocks, with text around them) or binary (one or several keys
/// one after the other). Public and secret keys both come back; anything else is skipped.
pub fn read_keys(bytes: &[u8]) -> Result<Vec<Key>, PgpFailure> {
    if bytes.len() > MAX_KEY_BYTES {
        return Err(PgpFailure::TooBig);
    }
    let parts: Vec<Vec<u8>> = if is_armored(bytes) {
        armor_blocks(&String::from_utf8_lossy(bytes))
            .into_iter()
            .filter(|b| b.typ.contains("KEY BLOCK"))
            .map(|b| b.data)
            .collect()
    } else {
        vec![bytes.to_vec()]
    };
    Ok(parts.iter().flat_map(|p| parse_binary_keys(p)).collect())
}

/// The public half of a secret key, to give to other people.
pub fn public_of(k: &Key) -> Key {
    Key { data: KeyData::Public(k.public()) }
}

fn push_unique<T: PartialEq>(into: &mut Vec<T>, items: impl IntoIterator<Item = T>) {
    for i in items {
        if !into.contains(&i) {
            into.push(i);
        }
    }
}

fn merge_details(old: &SignedKeyDetails, new: &mut SignedKeyDetails) {
    let mut revocations = old.revocation_signatures.clone();
    push_unique(&mut revocations, new.revocation_signatures.drain(..));
    new.revocation_signatures = revocations;
    let mut direct = old.direct_signatures.clone();
    push_unique(&mut direct, new.direct_signatures.drain(..));
    new.direct_signatures = direct;
    let mut users = old.users.clone();
    for u in new.users.drain(..) {
        match users.iter_mut().find(|o| o.id == u.id) {
            Some(o) => push_unique(&mut o.signatures, u.signatures),
            None => users.push(u),
        }
    }
    new.users = users;
    let mut attrs = old.user_attributes.clone();
    for a in new.user_attributes.drain(..) {
        match attrs.iter_mut().find(|o| o.attr == a.attr) {
            Some(o) => push_unique(&mut o.signatures, a.signatures),
            None => attrs.push(a),
        }
    }
    new.user_attributes = attrs;
}

fn merge_public_subkeys(old: &[SignedPublicSubKey], new: Vec<SignedPublicSubKey>) -> Vec<SignedPublicSubKey> {
    let mut subs = old.to_vec();
    for s in new {
        match subs.iter_mut().find(|o| o.key == s.key) {
            Some(o) => push_unique(&mut o.signatures, s.signatures),
            None => subs.push(s),
        }
    }
    subs
}

/// Two copies of the same key (an update from the sender, say) put together: new user IDs, subkeys and
/// signatures are added. When they aren't the same key, `new` is kept.
pub fn merge(old: &Key, new: &Key) -> Key {
    if old.fingerprint() != new.fingerprint() {
        return new.clone();
    }
    match (&old.data, &new.data) {
        (KeyData::Secret(s), _) | (_, KeyData::Secret(s)) => {
            // Keep the secret parts; take everything public from both.
            let other = if old.is_secret() { new.public() } else { old.public() };
            let mut out = s.clone();
            merge_details(&other.details, &mut out.details);
            for sub in &mut out.secret_subkeys {
                if let Some(o) = other.public_subkeys.iter().find(|o| o.key == *sub.key.public_key()) {
                    push_unique(&mut sub.signatures, o.signatures.iter().cloned());
                }
            }
            let rest: Vec<SignedPublicSubKey> = other
                .public_subkeys
                .into_iter()
                .filter(|o| !out.secret_subkeys.iter().any(|s| *s.key.public_key() == o.key))
                .collect();
            out.public_subkeys = merge_public_subkeys(&out.public_subkeys, rest);
            Key { data: KeyData::Secret(out) }
        }
        (KeyData::Public(o), KeyData::Public(n)) => {
            let mut out = n.clone();
            merge_details(&o.details, &mut out.details);
            out.public_subkeys = merge_public_subkeys(&o.public_subkeys, out.public_subkeys);
            Key { data: KeyData::Public(out) }
        }
    }
}

// ---------------------------------------------------------------------- validity

/// One key of a certificate (the primary key or a subkey) and what its self-signatures say about it.
struct Comp {
    id: u64,
    created: i64,
    /// From the self-signature; None when it has no key flags (then the algorithm decides).
    flags: Option<KeyFlags>,
    /// Seconds since 1970.
    expires: Option<i64>,
    revoked: bool,
    alg: PublicKeyAlgorithm,
    /// None for the primary key.
    sub: Option<usize>,
    /// A signing subkey must sign the primary key back; always true for the primary key.
    back_signed: bool,
}

/// What a certificate's self-signatures say: which keys are bound, for what, and until when.
struct CertView {
    has_self_sig: bool,
    revoked: bool,
    /// Seconds since 1970.
    expires: Option<i64>,
    comps: Vec<Comp>,
}

fn has_hashed(sig: &Signature, typ: SubpacketType) -> bool {
    sig.config().map(|c| c.hashed_subpackets().any(|p| p.typ() == typ)).unwrap_or(false)
}

fn sig_time(sig: &Signature) -> i64 {
    sig.created().map(|t| t.as_secs() as i64).unwrap_or(0)
}

fn issued_by(sig: &Signature, k: &impl KeyDetails) -> bool {
    let ids = sig.issuer_key_id();
    let fps = sig.issuer_fingerprint();
    if ids.is_empty() && fps.is_empty() {
        return true;
    }
    ids.iter().any(|i| **i == k.legacy_key_id()) || fps.iter().any(|f| **f == k.fingerprint())
}

fn sig_expired(sig: &Signature, now: i64) -> bool {
    match sig.signature_expiration_time().and_then(|d| d.as_secs()) {
        Some(d) => sig_time(sig) + d as i64 <= now,
        None => false,
    }
}

fn expiry_of(sig: &Signature, created: i64) -> Option<i64> {
    sig.key_expiration_time().and_then(|d| d.as_secs()).map(|d| created + d as i64)
}

impl CertView {
    fn of(pk: &SignedPublicKey) -> CertView {
        let primary = &pk.primary_key;
        let created = primary.created_at().as_secs() as i64;
        let now = now_secs();

        // The newest valid self-certification, the primary user ID's first.
        let mut best: Option<(bool, i64, &Signature)> = None;
        for user in &pk.details.users {
            for sig in &user.signatures {
                if !sig.is_certification() || sig.typ() == Some(SignatureType::CertRevocation) {
                    continue;
                }
                if !issued_by(sig, primary) || sig_expired(sig, now) {
                    continue;
                }
                if sig.verify_certification(primary, Tag::UserId, &user.id).is_err() {
                    continue;
                }
                let rank = (sig.is_primary(), sig_time(sig));
                if best.map(|(p, t, _)| rank > (p, t)).unwrap_or(true) {
                    best = Some((rank.0, rank.1, sig));
                }
            }
        }
        let direct = pk
            .details
            .direct_signatures
            .iter()
            .filter(|s| s.typ() == Some(SignatureType::Key) && issued_by(s, primary) && s.verify_key(primary).is_ok())
            .max_by_key(|s| sig_time(s));
        let self_sig = best.map(|b| b.2);
        let revoked = pk
            .details
            .revocation_signatures
            .iter()
            .any(|s| issued_by(s, primary) && s.verify_key(primary).is_ok());
        let flags_sig = self_sig
            .filter(|s| has_hashed(s, SubpacketType::KeyFlags))
            .or(direct.filter(|s| has_hashed(s, SubpacketType::KeyFlags)));
        let expiry_sig = self_sig
            .filter(|s| has_hashed(s, SubpacketType::KeyExpirationTime))
            .or(direct.filter(|s| has_hashed(s, SubpacketType::KeyExpirationTime)));
        let expires = expiry_sig.and_then(|s| expiry_of(s, created));
        let mut comps = vec![Comp {
            id: key_id_of(primary),
            created,
            flags: flags_sig.map(|s| s.key_flags()),
            expires,
            revoked,
            alg: primary.algorithm(),
            sub: None,
            back_signed: true,
        }];
        for (i, sub) in pk.public_subkeys.iter().enumerate() {
            let sub_created = sub.key.created_at().as_secs() as i64;
            let binding = sub
                .signatures
                .iter()
                .filter(|s| {
                    s.typ() == Some(SignatureType::SubkeyBinding)
                        && issued_by(s, primary)
                        && !sig_expired(s, now)
                        && s.verify_subkey_binding(primary, &sub.key).is_ok()
                })
                .max_by_key(|s| sig_time(s));
            let Some(binding) = binding else { continue };
            let sub_revoked = sub.signatures.iter().any(|s| {
                s.typ() == Some(SignatureType::SubkeyRevocation)
                    && issued_by(s, primary)
                    && s.verify_subkey_binding(primary, &sub.key).is_ok()
            });
            let flags = has_hashed(binding, SubpacketType::KeyFlags).then(|| binding.key_flags());
            let signs = flags.as_ref().map(|f| f.sign()).unwrap_or(false);
            let back_signed = !signs
                || binding
                    .embedded_signature()
                    .map(|b| b.verify_primary_key_binding(&sub.key, primary).is_ok())
                    .unwrap_or(false);
            comps.push(Comp {
                id: key_id_of(&sub.key),
                created: sub_created,
                flags,
                expires: expiry_of(binding, sub_created),
                revoked: sub_revoked,
                alg: sub.key.algorithm(),
                sub: Some(i),
                back_signed,
            });
        }
        CertView { has_self_sig: self_sig.is_some() || direct.is_some(), revoked, expires, comps }
    }

    /// The certificate and the key are both in force at time `t`.
    fn alive(&self, c: &Comp, t: i64) -> bool {
        self.has_self_sig
            && !self.revoked
            && !c.revoked
            && c.created <= t
            && self.expires.is_none_or(|e| t < e)
            && c.expires.is_none_or(|e| t < e)
    }

    fn for_signing(c: &Comp) -> bool {
        let flagged = match &c.flags {
            Some(f) => f.sign(),
            None => c.sub.is_none(),
        };
        flagged && c.alg.can_sign() && c.back_signed
    }

    fn for_encryption(c: &Comp) -> bool {
        let flagged = match &c.flags {
            Some(f) => f.encrypt_comms() || f.encrypt_storage(),
            None => true,
        };
        flagged && c.alg.can_encrypt()
    }

    /// The newest key to encrypt to right now.
    fn encryption_comp(&self) -> Option<&Comp> {
        let now = now_secs();
        self.comps
            .iter()
            .filter(|c| Self::for_encryption(c) && self.alive(c, now))
            .max_by_key(|c| c.created)
    }

    /// Keys that can sign right now, newest first.
    fn signing_comps(&self) -> Vec<&Comp> {
        let now = now_secs();
        let mut v: Vec<&Comp> = self.comps.iter().filter(|c| Self::for_signing(c) && self.alive(c, now)).collect();
        v.sort_by_key(|c| std::cmp::Reverse(c.created));
        v
    }
}

fn algorithm_name(params: &PublicParams, alg: PublicKeyAlgorithm) -> String {
    // The first MPI of an RSA or DSA key (n or p) starts with its length in bits.
    let mpi_bits = || {
        params
            .to_bytes()
            .ok()
            .filter(|b| b.len() >= 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
            .unwrap_or(0)
    };
    match params {
        PublicParams::EdDSALegacy(_) | PublicParams::Ed25519(_) => "Ed25519".to_string(),
        PublicParams::Ed448(_) => "Ed448".to_string(),
        PublicParams::RSA(_) => format!("RSA {}", mpi_bits()),
        PublicParams::DSA(_) => format!("DSA {}", mpi_bits()),
        PublicParams::ECDSA(p) => format!("ECDSA {}", p.curve().nbits()),
        _ => format!("#{}", u8::from(alg)),
    }
}

/// What a key says about itself.
pub fn info(k: &Key) -> KeyInfo {
    let pk = k.public();
    let view = CertView::of(&pk);
    let primary = &pk.primary_key;
    let created = primary.created_at().as_secs() as i64;
    KeyInfo {
        fingerprint: hex_fp(primary),
        key_id: key_id_of(primary),
        user_ids: pk.details.users.iter().map(|u| String::from_utf8_lossy(u.id.id()).into_owned()).collect(),
        created: created * 1000,
        expires: view.expires.map(|e| e * 1000),
        revoked: view.revoked,
        can_encrypt: view.encryption_comp().is_some(),
        can_sign: !view.signing_comps().is_empty(),
        secret: k.is_secret(),
        protected: needs_passphrase(k),
        algorithm: algorithm_name(primary.public_params(), primary.algorithm()),
    }
}

/// Whether the key has a valid (not expired, not revoked) key to encrypt to right now.
pub fn encryption_key_usable(k: &Key) -> bool {
    CertView::of(&k.public()).encryption_comp().is_some()
}

/// A secret key part GnuPG keeps elsewhere (a smartcard, an offline primary key): "gnu-dummy" S2K.
fn is_stub(params: &SecretParams) -> bool {
    match params {
        SecretParams::Plain(_) => false,
        SecretParams::Encrypted(e) => match e.string_to_key_params() {
            S2kParams::Cfb { s2k, .. } | S2kParams::MalleableCfb { s2k, .. } | S2kParams::Aead { s2k, .. } => {
                matches!(s2k, StringToKey::Private { typ: 101, .. } | StringToKey::Other { typ: 101, .. })
            }
            _ => false,
        },
    }
}

/// The secret key needs a passphrase to open.
pub fn needs_passphrase(k: &Key) -> bool {
    let KeyData::Secret(s) = &k.data else { return false };
    let locked = |p: &SecretParams| p.is_encrypted() && !is_stub(p);
    locked(s.primary_key.secret_params()) || s.secret_subkeys.iter().any(|sub| locked(sub.key.secret_params()))
}

/// Opens every part of a secret key with the passphrase.
pub fn unlock(k: &Key, passphrase: &str) -> Result<UnlockedKey, PgpFailure> {
    let KeyData::Secret(s) = &k.data else { return Err(PgpFailure::NoSecretKey) };
    let mut key = s.clone();
    let pw = Password::from(passphrase);
    let mut open = HashSet::new();
    // Parts kept elsewhere (a smartcard, an offline primary key) have no secret here.
    if !is_stub(key.primary_key.secret_params()) {
        key.primary_key.remove_password(&pw).map_err(|_| PgpFailure::WrongPassphrase)?;
        open.insert(key_id_of(&key.primary_key));
    }
    for sub in &mut key.secret_subkeys {
        if is_stub(sub.key.secret_params()) {
            continue;
        }
        sub.key.remove_password(&pw).map_err(|_| PgpFailure::WrongPassphrase)?;
        open.insert(key_id_of(&sub.key));
    }
    if open.is_empty() {
        return Err(PgpFailure::NoSecretKey);
    }
    Ok(UnlockedKey { fingerprint: hex_fp(&key.primary_key), key, open })
}

/// The public part, armored ("-----BEGIN PGP PUBLIC KEY BLOCK-----"), with no "Version" or "Comment" header.
pub fn armor_public(k: &Key) -> String {
    k.public().to_armored_string(ArmorOptions::default()).unwrap_or_default()
}

/// The public part, binary (for the Autocrypt header).
pub fn public_bytes(k: &Key) -> Vec<u8> {
    k.public().to_bytes().unwrap_or_default()
}

// ---------------------------------------------------------------------- writing

/// A secret key part that can sign, as rPGP wants it.
enum SignerPart<'a> {
    Primary(&'a pgp::packet::SecretKey),
    Sub(&'a pgp::packet::SecretSubkey),
}

impl SignerPart<'_> {
    fn as_dyn(&self) -> &dyn SigningKey {
        match self {
            SignerPart::Primary(k) => *k,
            SignerPart::Sub(k) => *k,
        }
    }
}

/// The newest valid signing key whose secret is open.
fn signing_part(key: &UnlockedKey) -> Result<SignerPart<'_>, PgpFailure> {
    let pk = key.key.to_public_key();
    let view = CertView::of(&pk);
    for c in view.signing_comps() {
        if !key.open.contains(&c.id) {
            continue;
        }
        match c.sub {
            None => return Ok(SignerPart::Primary(&key.key.primary_key)),
            Some(i) => {
                let fp = pk.public_subkeys[i].key.fingerprint();
                if let Some(s) = key.key.secret_subkeys.iter().find(|s| s.key.fingerprint() == fp) {
                    return Ok(SignerPart::Sub(&s.key));
                }
            }
        }
    }
    Err(PgpFailure::NoSigningKey)
}

/// Encrypts `data` to `recipients` (AES-256 with an integrity check, compressed), signed inside with `signer`
/// when given. Armored, as PGP/MIME expects.
pub fn encrypt(data: &[u8], recipients: &[Key], signer: Option<&UnlockedKey>) -> Result<Vec<u8>, PgpFailure> {
    if recipients.is_empty() {
        return Err(PgpFailure::NoEncryptionKey);
    }
    let certs: Vec<SignedPublicKey> = recipients.iter().map(|k| k.public()).collect();
    let mut targets: Vec<(u64, &SignedPublicKey, Option<usize>)> = Vec::new();
    for pk in &certs {
        let view = CertView::of(pk);
        let c = view.encryption_comp().ok_or(PgpFailure::NoEncryptionKey)?;
        if !targets.iter().any(|t| t.0 == c.id) {
            targets.push((c.id, pk, c.sub));
        }
    }
    let signing = signer.map(signing_part).transpose()?;
    let mut rng = thread_rng();
    let mut builder =
        MessageBuilder::from_bytes("", data.to_vec()).seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    builder.compression(CompressionAlgorithm::ZLIB);
    for (_, pk, sub) in &targets {
        let r = match sub {
            None => builder.encrypt_to_key(&mut rng, &pk.primary_key),
            Some(i) => builder.encrypt_to_key(&mut rng, &pk.public_subkeys[*i].key),
        };
        r.map_err(|_| PgpFailure::NoEncryptionKey)?;
    }
    if let Some(part) = &signing {
        builder.sign(part.as_dyn(), Password::empty(), HashAlgorithm::Sha256);
    }
    builder
        .to_armored_string(&mut rng, ArmorOptions::default())
        .map(String::into_bytes)
        .map_err(|_| PgpFailure::Broken)
}

/// A separate (detached) signature over `data`, armored: the second part of a PGP/MIME signed message.
pub fn sign_detached(data: &[u8], signer: &UnlockedKey) -> Result<Vec<u8>, PgpFailure> {
    let part = signing_part(signer)?;
    let key: Box<&dyn SigningKey> = Box::new(part.as_dyn());
    let sig = DetachedSignature::sign_binary_data(&mut thread_rng(), &key, &Password::empty(), HashAlgorithm::Sha256, data)
        .map_err(|_| PgpFailure::NoSigningKey)?;
    sig.to_armored_string(ArmorOptions::default()).map(String::into_bytes).map_err(|_| PgpFailure::Broken)
}

// ---------------------------------------------------------------------- reading

fn parse_message(bin: &[u8]) -> Result<Message<'_>, PgpFailure> {
    // A packet header always has the top bit set; anything else isn't OpenPGP.
    if bin.first().is_none_or(|b| b & 0x80 == 0) {
        return Err(PgpFailure::NotPgp);
    }
    Message::from_bytes(bin).map_err(|_| PgpFailure::Broken)
}

/// The key IDs a message is encrypted to (0 for a hidden recipient), armored or binary. Empty when it isn't an
/// encrypted message.
pub fn recipients(message: &[u8]) -> Vec<u64> {
    let Ok(bin) = binary(message, &["MESSAGE"]) else { return Vec::new() };
    let Ok(Message::Encrypted { esk, .. }) = parse_message(&bin) else { return Vec::new() };
    esk.iter()
        .filter_map(|e| match e {
            Esk::PublicKeyEncryptedSessionKey(p) => Some(match p.id() {
                Ok(id) => id_u64(id),
                // Version 6: a fingerprint (its first 8 bytes are the key ID), or none for a hidden recipient.
                Err(_) => match p.fingerprint() {
                    Ok(Some(fp)) => fp.as_bytes().get(..8).map(|b| u64::from_be_bytes(b.try_into().unwrap())).unwrap_or(0),
                    _ => 0,
                },
            }),
            _ => None,
        })
        .collect()
}

/// Decrypts `message` with one of `keys`, and checks the signature inside it against `certs` (looked up by
/// the issuer's key ID). Messages without an integrity check are refused (they can be altered without anyone
/// noticing).
pub fn decrypt(
    message: &[u8],
    keys: &[UnlockedKey],
    certs: &dyn Fn(u64) -> Option<Key>,
) -> Result<Decrypted, PgpFailure> {
    let bin = binary(message, &["MESSAGE"])?;
    let msg = parse_message(&bin)?;
    let Message::Encrypted { esk, edata, is_nested } = msg else { return Err(PgpFailure::NotPgp) };

    // Named recipients first, then hidden ones (key ID 0) with every key there is.
    let mut pkesks: Vec<_> = esk
        .iter()
        .filter_map(|e| match e {
            Esk::PublicKeyEncryptedSessionKey(p) => Some(p),
            _ => None,
        })
        .collect();
    pkesks.sort_by_key(|p| p.id().map(|i| i.is_wildcard()).unwrap_or(false));
    let mut session = None;
    'outer: for p in &pkesks {
        let typ = match p.version() {
            pgp::types::PkeskVersion::V3 => EskType::V3_4,
            pgp::types::PkeskVersion::V6 => EskType::V6,
            _ => continue,
        };
        let Ok(values) = p.values() else { continue };
        for k in keys {
            let primary = &k.key.primary_key;
            if k.open.contains(&key_id_of(primary)) && p.match_identity(primary.public_key()) {
                if let Ok(Ok(sk)) = primary.decrypt(&Password::empty(), values, typ) {
                    session = Some(sk);
                    break 'outer;
                }
            }
            for sub in &k.key.secret_subkeys {
                if k.open.contains(&key_id_of(&sub.key)) && p.match_identity(sub.key.public_key()) {
                    if let Ok(Ok(sk)) = sub.key.decrypt(&Password::empty(), values, typ) {
                        session = Some(sk);
                        break 'outer;
                    }
                }
            }
        }
    }
    let session = session.ok_or(PgpFailure::NoSecretKey)?;
    if matches!(edata, pgp::composed::Edata::SymEncryptedData { .. }) {
        return Err(PgpFailure::NotProtected);
    }
    let ring = TheRing {
        session_keys: vec![session],
        // GnuPG 2.4 writes its own OCB format to keys that say they read it; that's integrity protected too.
        decrypt_options: DecryptionOptions::new().enable_gnupg_aead(),
        ..Default::default()
    };
    let (mut msg, _) = Message::Encrypted { esk, edata, is_nested }
        .decrypt_the_ring(ring, true)
        .map_err(|_| PgpFailure::Broken)?;
    // Compressed, signed, or both, in either order.
    for _ in 0..4 {
        if !msg.is_compressed() && !matches!(&msg, Message::Signed { .. }) {
            break;
        }
        msg = msg.decompress().map_err(|_| PgpFailure::Broken)?;
        if !msg.is_compressed() {
            break;
        }
    }
    if msg.is_encrypted() {
        return Err(PgpFailure::Broken);
    }
    let mut data = Vec::new();
    (&mut msg).take(MAX_PLAIN_BYTES as u64 + 1).read_to_end(&mut data).map_err(|_| PgpFailure::Broken)?;
    if data.len() > MAX_PLAIN_BYTES {
        return Err(PgpFailure::TooBig);
    }
    let signature = inner_signature(&msg, certs);
    Ok(Decrypted { data, signature })
}

/// The best result of the signatures in a fully read message.
fn inner_signature(msg: &Message<'_>, certs: &dyn Fn(u64) -> Option<Key>) -> Option<SigCheck> {
    let Message::Signed { reader, .. } = msg else { return None };
    let n = reader.num_signatures().unwrap_or(0);
    let mut results = Vec::new();
    for i in 0..n {
        let Ok(Some(sig)) = reader.signature(i) else {
            results.push(SigCheck::new(SigStatus::Bad, 0));
            continue;
        };
        results.push(check_with(sig, certs, |pk, comp| match comp {
            None => msg.verify_nested_explicit(i, &pk.primary_key).is_ok(),
            Some(s) => msg.verify_nested_explicit(i, &pk.public_subkeys[s].key).is_ok(),
        }));
    }
    best(results)
}

/// One good signature is enough; otherwise a bad one is reported before an unknown one.
fn best(results: Vec<SigCheck>) -> Option<SigCheck> {
    let pick = results
        .iter()
        .position(|r| r.status == SigStatus::Valid)
        .or_else(|| results.iter().position(|r| r.status == SigStatus::Bad))
        .or(if results.is_empty() { None } else { Some(0) })?;
    results.into_iter().nth(pick)
}

fn issuer_key_id(sig: &Signature) -> u64 {
    if let Some(id) = sig.issuer_key_id().into_iter().map(id_u64).find(|i| *i != 0) {
        return id;
    }
    // Only a fingerprint named: the key ID is its last 8 bytes (version 4), or first 8 (version 6).
    for fp in sig.issuer_fingerprint() {
        let b = fp.as_bytes();
        let part = match fp.version() {
            Some(pgp::types::KeyVersion::V6) | Some(pgp::types::KeyVersion::V5) => b.get(..8),
            _ => b.get(b.len().saturating_sub(8)..),
        };
        if let Some(p) = part.filter(|p| p.len() == 8) {
            return u64::from_be_bytes(p.try_into().unwrap());
        }
    }
    0
}

/// Looks the signer up and checks the signature with `verify` (given the certificate and which subkey, None for
/// the primary key).
fn check_with(
    sig: &Signature,
    certs: &dyn Fn(u64) -> Option<Key>,
    verify: impl Fn(&SignedPublicKey, Option<usize>) -> bool,
) -> SigCheck {
    let id = issuer_key_id(sig);
    let created = sig.created().map(|t| t.as_secs() as i64 * 1000);
    let Some(cert) = certs(id) else {
        return SigCheck { created, ..SigCheck::new(SigStatus::UnknownKey, id) };
    };
    let pk = cert.public();
    let which = if key_id_of(&pk.primary_key) == id {
        Some(None)
    } else {
        pk.public_subkeys.iter().position(|s| key_id_of(&s.key) == id).map(Some)
    };
    let ok = which.map(|w| verify(&pk, w)).unwrap_or(false);
    describe(sig, &pk, id, ok)
}

fn describe(sig: &Signature, pk: &SignedPublicKey, id: u64, ok: bool) -> SigCheck {
    let created = sig.created().map(|t| t.as_secs() as i64);
    let problem = ok && {
        let view = CertView::of(pk);
        let at = created.unwrap_or(0);
        let signing_then = view
            .comps
            .iter()
            .find(|c| c.id == id)
            .map(|c| CertView::for_signing(c) && view.alive(c, at))
            .unwrap_or(false);
        !signing_then || view.revoked || view.expires.is_some_and(|e| e <= now_secs())
    };
    SigCheck {
        status: if ok { SigStatus::Valid } else { SigStatus::Bad },
        key_id: id,
        signer_fingerprint: Some(hex_fp(&pk.primary_key)),
        signer_user_ids: pk.details.users.iter().map(|u| String::from_utf8_lossy(u.id.id()).into_owned()).collect(),
        created: created.map(|c| c * 1000),
        key_problem: problem,
    }
}

fn read_signatures(bytes: &[u8]) -> Vec<Signature> {
    let Ok(bin) = binary(bytes, &["SIGNATURE", "MESSAGE"]) else { return Vec::new() };
    let mut out = Vec::new();
    for p in PacketParser::new(&bin[..]) {
        match p {
            Ok(Packet::Signature(s)) => out.push(s),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    out
}

/// Checks a separate (detached) signature, such as a PGP/MIME signed message's, over `data`. Never fails:
/// what can't be read is a bad signature (key ID 0).
pub fn verify_detached(data: &[u8], signature: &[u8], certs: &dyn Fn(u64) -> Option<Key>) -> SigCheck {
    let results: Vec<SigCheck> = read_signatures(signature)
        .iter()
        .map(|sig| {
            check_with(sig, certs, |pk, comp| match comp {
                None => sig.verify(&pk.primary_key, data).is_ok(),
                Some(s) => sig.verify(&pk.public_subkeys[s].key, data).is_ok(),
            })
        })
        .collect();
    best(results).unwrap_or_else(|| SigCheck::new(SigStatus::Bad, 0))
}

fn split_lines_bytes(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' => {
                out.push(&b[start..i]);
                if i + 1 < b.len() && b[i + 1] == b'\n' {
                    i += 1;
                }
                start = i + 1;
            }
            b'\n' => {
                out.push(&b[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&b[start..]);
    out
}

fn is_blank(b: &[u8]) -> bool {
    b.iter().all(|c| c.is_ascii_whitespace() || *c == 0x0B)
}

fn trim_ascii_line(b: &[u8]) -> &[u8] {
    b.trim_ascii()
}

fn join_bytes(parts: &[&[u8]], sep: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, p) in parts.iter().enumerate() {
        if n > 0 {
            out.extend_from_slice(sep);
        }
        out.extend_from_slice(p);
    }
    out
}

/// Reads an inline-signed text ("-----BEGIN PGP SIGNED MESSAGE-----") as UTF-8.
pub fn parse_cleartext(text: &str) -> Option<Cleartext> {
    parse_cleartext_raw(text.as_bytes(), &|b| String::from_utf8_lossy(b).into_owned())
}

/// Reads an inline-signed text from its raw bytes, in whatever charset the mail has (the armor lines are
/// ASCII in all of them). The signed bytes are the original ones, so the signature matches the sender's;
/// `decode` turns the shown part into text.
pub fn parse_cleartext_raw(raw: &[u8], decode: &dyn Fn(&[u8]) -> String) -> Option<Cleartext> {
    let lines = split_lines_bytes(raw);
    let start = lines.iter().position(|l| trim_ascii_line(l) == b"-----BEGIN PGP SIGNED MESSAGE-----")?;
    let mut i = start + 1;
    // "Hash: SHA256" and other armor headers, up to the blank line.
    while i < lines.len() && !is_blank(lines[i]) {
        i += 1;
    }
    i += 1;
    let sig_start = (i..lines.len()).find(|&n| trim_ascii_line(lines[n]) == b"-----BEGIN PGP SIGNATURE-----")?;
    let sig_end = (sig_start..lines.len()).find(|&n| trim_ascii_line(lines[n]) == b"-----END PGP SIGNATURE-----")?;
    let body: Vec<&[u8]> =
        lines[i.min(sig_start)..sig_start].iter().map(|l| l.strip_prefix(b"- ").unwrap_or(l)).collect();
    let stripped: Vec<&[u8]> = body
        .iter()
        .map(|l| {
            let mut e = l.len();
            while e > 0 && (l[e - 1] == b' ' || l[e - 1] == b'\t') {
                e -= 1;
            }
            &l[..e]
        })
        .collect();
    let signed = join_bytes(&stripped, b"\r\n");
    let signature = join_bytes(&lines[sig_start..=sig_end], b"\n");
    let before = join_bytes(&lines[..start], b"\n");
    let middle = join_bytes(&body, b"\n");
    let after = join_bytes(&lines[sig_end + 1..], b"\n");
    let kept: Vec<&[u8]> =
        [&before[..], &middle[..], &after[..]].into_iter().filter(|s| !is_blank(s)).collect();
    let text = |mut t: Vec<u8>| {
        while t.last() == Some(&b'\n') {
            t.pop();
        }
        let lead = t.iter().take_while(|c| **c == b'\n').count();
        t.drain(..lead);
        decode(&t)
    };
    let around = (!is_blank(&before) || !is_blank(&after)).then(|| text(join_bytes(&kept, b"\n")));
    Some(Cleartext { shown: text(middle.clone()), around, signed, signature })
}

pub fn verify_cleartext(c: &Cleartext, certs: &dyn Fn(u64) -> Option<Key>) -> SigCheck {
    verify_detached(&c.signed, &c.signature, certs)
}

// ---------------------------------------------------------------------- Autocrypt

/// A parsed Autocrypt header (autocrypt.org, level 1): the address it's for, and the key.
#[allow(dead_code)]
pub struct AutocryptHeader {
    pub addr: String,
    pub prefer_encrypt: bool,
    pub key_data: Vec<u8>,
}

/// Reads an "Autocrypt:" header value. None when it's malformed or uses an attribute MailCtrl doesn't know.
pub fn autocrypt_parse(value: &str) -> Option<AutocryptHeader> {
    let unfolded: String = value.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    let mut addr: Option<String> = None;
    let mut key_data: Option<String> = None;
    let mut mutual = false;
    for piece in unfolded.split(';') {
        let Some(eq) = piece.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        let name = piece[..eq].trim().to_lowercase();
        let v = piece[eq + 1..].trim();
        match name.as_str() {
            "addr" => addr = Some(v.trim_matches(['<', '>', ' ']).to_lowercase()),
            "keydata" => key_data = Some(v.to_string()),
            "prefer-encrypt" => mutual = v.eq_ignore_ascii_case("mutual"),
            // Unknown "critical" attributes make the whole header invalid (the spec says so); "_x" ones don't.
            _ => {
                if !name.starts_with('_') {
                    return None;
                }
            }
        }
    }
    let addr = addr.filter(|a| a.contains('@'))?;
    let k: String = key_data?.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64_lenient().decode(k).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_KEY_BYTES {
        return None;
    }
    Some(AutocryptHeader { addr, prefer_encrypt: mutual, key_data: bytes })
}

/// The header value for `addr` with the public key `key_data`, folded into lines of 76 characters.
pub fn autocrypt_build(addr: &str, key_data: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(key_data);
    let mut out = format!("addr={addr}; keydata=");
    for chunk in b64.as_bytes().chunks(76) {
        out.push_str("\r\n ");
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    out
}

// ---------------------------------------------------------------------- WKD

const ZBASE32: &[u8; 32] = b"ybndrfg8ejkmcpqxot1uwisza345h769";

/// z-base-32, as WKD uses it for the hashed local part.
fn zbase32(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for &b in data {
        buffer = (buffer << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(ZBASE32[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        buffer &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(ZBASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Only ASCII letters are lower-cased (as the WKD draft says), so other scripts hash the same everywhere.
fn ascii_lower(s: &str) -> String {
    s.chars().map(|c| c.to_ascii_lowercase()).collect()
}

/// The hashed local part: z-base-32 of the SHA-1 of the lower-cased local part.
fn wkd_hash(local_part: &str) -> String {
    zbase32(&Sha1::digest(ascii_lower(local_part).as_bytes()))
}

/// Like Java's URLEncoder with "+" turned into "%20".
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b".-*_".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The Web Key Directory addresses to try for `email`, in order: the advanced method (openpgpkey. subdomain),
/// then the direct one. None when it isn't an address with a usable domain.
pub fn wkd_urls(email: &str) -> Option<Vec<String>> {
    let at = email.rfind('@')?;
    if at == 0 || at + 1 >= email.len() {
        return None;
    }
    let local = &email[..at];
    let domain = ascii_lower(email[at + 1..].trim());
    if domain.is_empty()
        || !domain.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
        || domain.starts_with('.')
        || domain.contains("..")
    {
        return None;
    }
    let h = wkd_hash(local);
    let l = url_encode(local);
    Some(vec![
        format!("https://openpgpkey.{domain}/.well-known/openpgpkey/{domain}/hu/{h}?l={l}"),
        format!("https://{domain}/.well-known/openpgpkey/hu/{h}?l={l}"),
    ])
}

/// The domain a WKD lookup contacts, for telling the user before it happens.
pub fn wkd_domain(email: &str) -> String {
    let after = match email.rfind('@') {
        Some(at) => &email[at + 1..],
        None => email,
    };
    ascii_lower(after.trim())
}

#[cfg(test)]
pub(crate) mod internal {
    //! Helpers for the tests only.
    pub fn zbase32(data: &[u8]) -> String {
        super::zbase32(data)
    }
    pub fn wkd_hash(local: &str) -> String {
        super::wkd_hash(local)
    }
    pub fn binary(bytes: &[u8]) -> Vec<u8> {
        super::binary(bytes, &[]).unwrap()
    }

    /// An old-style message without integrity protection (a SED packet), encrypted to `k`.
    pub fn sed_message(k: &super::Key, data: &[u8]) -> Vec<u8> {
        use pgp::packet::{PacketTrait, PublicKeyEncryptedSessionKey};
        let pk = k.public();
        let view = super::CertView::of(&pk);
        let sub = view.encryption_comp().unwrap().sub.unwrap();
        let mut rng = super::thread_rng();
        let alg = super::SymmetricKeyAlgorithm::AES256;
        let sk = alg.new_session_key(&mut rng);
        let pkesk =
            PublicKeyEncryptedSessionKey::from_session_key_v3(&mut rng, &sk, alg, &pk.public_subkeys[sub].key, false)
                .unwrap();
        let mut out = Vec::new();
        pkesk.to_writer_with_header(&mut out).unwrap();
        // Literal data packet: binary, no file name, date 0.
        let mut lit = vec![b'b', 0, 0, 0, 0, 0];
        lit.extend_from_slice(data);
        let mut plain = vec![0xC0 | 11];
        new_len(&mut plain, lit.len());
        plain.extend_from_slice(&lit);
        let enc = alg.encrypt(&mut rng, sk.as_ref(), &plain).unwrap();
        out.push(0xC0 | 9);
        new_len(&mut out, enc.len());
        out.extend_from_slice(&enc);
        out
    }

    fn new_len(out: &mut Vec<u8>, len: usize) {
        out.push(0xFF);
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
}

#[cfg(test)]
#[path = "pgp_engine_tests.rs"]
mod tests;
