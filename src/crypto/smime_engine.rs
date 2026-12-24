//! S/MIME (RFC 8551) with CMS (RFC 5652): reading .p12/.pfx files and certificates, signing, checking
//! signatures, encrypting and decrypting. Port of the Android app's Bouncy Castle `SmimeEngine`/`Pkcs12`.
//!
//! The CMS structures are read and written here with a small DER/BER reader and writer; OpenSSL (through the
//! `openssl` crate's safe API) does the cryptography, the .p12 files, the certificates and the trust check.
//!
//! Sends: signatures with SHA-256 (RSA PKCS #1 v1.5 or ECDSA), encryption with AES-256-CBC and the key wrapped
//! for each RSA certificate with PKCS #1 v1.5 (what Thunderbird, Outlook and Apple Mail all read), for each
//! elliptic-curve one by key agreement (RFC 5753: ephemeral-static ECDH, X9.63 with SHA-2, AES-256 key wrap).
//! Reads: signatures with SHA-1/SHA-2 and RSA, RSA-PSS or ECDSA; encryption with AES-CBC, AES-GCM
//! (AuthEnvelopedData, RFC 5083/5084) or Triple DES, the key wrapped with RSA PKCS #1 v1.5, RSA-OAEP or ECDH.

use std::fmt;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use openssl::bn::BigNumContext;
use openssl::derive::Deriver;
use openssl::ec::{EcKey, EcPoint, PointConversionForm};
use openssl::hash::MessageDigest;
use openssl::md::Md;
use openssl::nid::Nid;
use openssl::pkcs12::Pkcs12;
use openssl::pkey::{Id, PKey, Private, Public};
use openssl::pkey_ctx::PkeyCtx;
use openssl::provider::Provider;
use openssl::rsa::Padding;
use openssl::sign::{RsaPssSaltlen, Signer, Verifier};
use openssl::stack::Stack;
use openssl::symm::{Cipher, Crypter, Mode};
use openssl::x509::store::{X509Lookup, X509Store, X509StoreBuilder, X509StoreRef};
use openssl::x509::{X509, X509NameRef, X509PurposeId, X509StoreContext};

/// The largest message (or signature, or certificate file) read.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;

/// The largest .p12/.pfx file read.
const MAX_P12_BYTES: usize = 1024 * 1024;

/// How deep BER nesting is followed (constructed strings, indefinite lengths).
const MAX_DEPTH: usize = 48;

// ---------------------------------------------------------------------------------------------- public types

/// Why an S/MIME step didn't work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmimeFailure {
    /// Not S/MIME data (or not the kind that was expected).
    NotSmime,
    /// A .p12/.pfx file whose password is wrong.
    BadPassword,
    /// A .p12/.pfx file without a private key and its certificate.
    NoKeyInFile,
    /// Encrypted, but to none of your certificates.
    NotForYou,
    /// Uses an algorithm MailCtrl doesn't do.
    Unsupported,
    /// Damaged, or decrypting gave nonsense.
    Broken,
    /// Larger than MailCtrl reads.
    TooBig,
    /// A recipient's certificate can't be encrypted to (neither RSA nor elliptic-curve).
    CantEncryptTo,
}

impl fmt::Display for SmimeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SmimeFailure::NotSmime => "not S/MIME data",
            SmimeFailure::BadPassword => "wrong password",
            SmimeFailure::NoKeyInFile => "no private key with its certificate in the file",
            SmimeFailure::NotForYou => "not encrypted to any of your certificates",
            SmimeFailure::Unsupported => "unsupported algorithm",
            SmimeFailure::Broken => "damaged S/MIME data",
            SmimeFailure::TooBig => "too big",
            SmimeFailure::CantEncryptTo => "can't encrypt to this certificate",
        })
    }
}

impl std::error::Error for SmimeFailure {}

/// What MailCtrl shows and checks about a certificate.
#[derive(Clone, Debug)]
pub struct CertInfo {
    /// SHA-256 of the certificate (DER), upper-case hex without colons: how MailCtrl names it.
    pub fingerprint: String,
    /// Its name (CN), or the whole subject when there's none.
    pub name: String,
    /// Its e-mail addresses, lower case (subject alternative names, then the subject's emailAddress).
    pub emails: Vec<String>,
    /// Who issued it (CN, or the whole issuer).
    pub issuer: String,
    /// Start of validity, epoch milliseconds.
    pub not_before: i64,
    /// End of validity, epoch milliseconds.
    pub not_after: i64,
    pub can_sign: bool,
    pub can_encrypt: bool,
    pub self_signed: bool,
    /// "RSA 2048", "ECDSA P-256".
    pub algorithm: String,
}

impl CertInfo {
    /// Whether it isn't valid at [now_ms] (epoch milliseconds): expired, or not valid yet.
    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms > self.not_after || now_ms < self.not_before
    }
}

/// Your certificate with its private key, as read from a .p12/.pfx file.
#[derive(Clone)]
pub struct Identity {
    /// The private key, PKCS #8 DER, unencrypted.
    pub key_der: Vec<u8>,
    /// DER certificates: your own first, then its issuers as far as they're known.
    pub chain: Vec<Vec<u8>>,
}

impl Identity {
    /// Your certificate (DER); empty when the chain is.
    pub fn cert(&self) -> &[u8] {
        self.chain.first().map(Vec::as_slice).unwrap_or(&[])
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity").field("key_der", &"<private>").field("chain", &self.chain.len()).finish()
    }
}

/// How a signature checked out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigStatus {
    /// The signature matches the message and the certificate in it (whether to trust that certificate is
    /// another question: see [`trusted`]).
    Valid,
    /// The signature doesn't match: the message was changed, the signature is forged, or it's damaged.
    Bad,
    /// Signed with an algorithm MailCtrl can't check.
    Unsupported,
    /// The signer's certificate isn't in the message, so it can't be checked.
    NoCert,
}

/// What checking an S/MIME signature found. Who it is and whether to believe it is decided by the caller.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Verified {
    pub status: SigStatus,
    /// The signer's certificate (DER), when it was in the message.
    pub signer: Option<Vec<u8>>,
    /// Every certificate in the signature (the signer's chain, as the sender included it).
    pub certs: Vec<Vec<u8>>,
    /// The signing time the signer claims, epoch milliseconds.
    pub signing_time: Option<i64>,
    /// For a signature that carries the message inside it (opaque signed): the message.
    pub content: Option<Vec<u8>>,
}

/// What a CMS blob holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmsKind {
    SignedData,
    EnvelopedData,
    AuthEnvelopedData,
    /// Anything else, or not CMS at all.
    Other,
}

// ---------------------------------------------------------------------------------------------- OIDs

const OID_DATA: &str = "1.2.840.113549.1.7.1";
const OID_SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
const OID_ENVELOPED_DATA: &str = "1.2.840.113549.1.7.3";
const OID_AUTH_ENVELOPED_DATA: &str = "1.2.840.113549.1.9.16.1.23";

const OID_CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
const OID_MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
const OID_SIGNING_TIME: &str = "1.2.840.113549.1.9.5";
const OID_SMIME_CAPABILITIES: &str = "1.2.840.113549.1.9.15";

const OID_RSA: &str = "1.2.840.113549.1.1.1";
const OID_RSAES_OAEP: &str = "1.2.840.113549.1.1.7";
const OID_MGF1: &str = "1.2.840.113549.1.1.8";
const OID_RSASSA_PSS: &str = "1.2.840.113549.1.1.10";
const OID_EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";

const OID_SHA1: &str = "1.3.14.3.2.26";
const OID_SHA224: &str = "2.16.840.1.101.3.4.2.4";
const OID_SHA256: &str = "2.16.840.1.101.3.4.2.1";
const OID_SHA384: &str = "2.16.840.1.101.3.4.2.2";
const OID_SHA512: &str = "2.16.840.1.101.3.4.2.3";

const OID_ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";

/// Key agreement (RFC 5753), with the X9.63 key derivation: (OID, digest OID). The curves' cofactor is 1, so the
/// cofactor schemes (the second five) come to the same.
const ECDH_KDF: &[(&str, &str)] = &[
    ("1.3.133.16.840.63.0.2", OID_SHA1),
    ("1.3.132.1.11.0", OID_SHA224),
    ("1.3.132.1.11.1", OID_SHA256),
    ("1.3.132.1.11.2", OID_SHA384),
    ("1.3.132.1.11.3", OID_SHA512),
    ("1.3.133.16.840.63.0.3", OID_SHA1),
    ("1.3.132.1.14.0", OID_SHA224),
    ("1.3.132.1.14.1", OID_SHA256),
    ("1.3.132.1.14.2", OID_SHA384),
    ("1.3.132.1.14.3", OID_SHA512),
];
const OID_AES256_WRAP: &str = "2.16.840.1.101.3.4.1.45";
/// AES key wrap (RFC 3394): (OID, key bytes).
const AES_WRAP: &[(&str, usize)] = &[("2.16.840.1.101.3.4.1.5", 16), ("2.16.840.1.101.3.4.1.25", 24), (OID_AES256_WRAP, 32)];

const OID_AES128_GCM: &str = "2.16.840.1.101.3.4.1.6";
const OID_AES192_GCM: &str = "2.16.840.1.101.3.4.1.26";
const OID_AES256_GCM: &str = "2.16.840.1.101.3.4.1.46";

const OID_AES128_CBC: &str = "2.16.840.1.101.3.4.1.2";
const OID_AES192_CBC: &str = "2.16.840.1.101.3.4.1.22";
const OID_AES256_CBC: &str = "2.16.840.1.101.3.4.1.42";
const OID_DES_EDE3_CBC: &str = "1.2.840.113549.3.7";

const OID_KEY_USAGE: &str = "2.5.29.15";
const OID_EXT_KEY_USAGE: &str = "2.5.29.37";
const OID_ANY_EKU: &str = "2.5.29.37.0";
const OID_EMAIL_PROTECTION: &str = "1.3.6.1.5.5.7.3.4";

/// Signature algorithms that name their digest: (signature OID, digest OID).
const RSA_WITH: &[(&str, &str)] = &[
    ("1.2.840.113549.1.1.5", OID_SHA1),
    ("1.2.840.113549.1.1.14", OID_SHA224),
    ("1.2.840.113549.1.1.11", OID_SHA256),
    ("1.2.840.113549.1.1.12", OID_SHA384),
    ("1.2.840.113549.1.1.13", OID_SHA512),
];
const ECDSA_WITH: &[(&str, &str)] = &[
    ("1.2.840.10045.4.1", OID_SHA1),
    ("1.2.840.10045.4.3.1", OID_SHA224),
    (OID_ECDSA_SHA256, OID_SHA256),
    ("1.2.840.10045.4.3.3", OID_SHA384),
    ("1.2.840.10045.4.3.4", OID_SHA512),
];

// ---------------------------------------------------------------------------------------------- .p12 files

/// Reads a .p12/.pfx file with its password: the private key, its certificate and the chain that came with it
/// (leaf first, then its issuers in order, then anything else in the file).
///
/// Reads the files OpenSSL 3, Windows, macOS and Firefox write (PBES2/PBKDF2 with AES or Triple DES) and the
/// older ones (PKCS #12 PBE with Triple DES or RC2-40); for RC2 OpenSSL's "legacy" provider is loaded the first
/// time it's needed, when it's installed.
pub fn read_pkcs12(bytes: &[u8], password: &str) -> Result<Identity, SmimeFailure> {
    if bytes.len() > MAX_P12_BYTES {
        return Err(SmimeFailure::TooBig);
    }
    let p12 = Pkcs12::from_der(bytes).map_err(|_| SmimeFailure::NotSmime)?;
    if password.contains('\0') {
        // The openssl crate would panic on it; no real file has such a password.
        return Err(SmimeFailure::BadPassword);
    }
    let parsed = match p12.parse2(password) {
        Ok(p) => p,
        Err(e) if is_mac_failure(&e) => return Err(SmimeFailure::BadPassword),
        Err(_) => {
            // Maybe RC2 (or another legacy cipher) without the legacy provider: load it and try again.
            let have_legacy = legacy_provider();
            match p12.parse2(password) {
                Ok(p) => p,
                Err(e) if is_mac_failure(&e) => return Err(SmimeFailure::BadPassword),
                Err(e) if !have_legacy || is_unsupported(&e) => return Err(SmimeFailure::Unsupported),
                Err(_) => return Err(SmimeFailure::BadPassword),
            }
        }
    };
    let key = parsed.pkey.ok_or(SmimeFailure::NoKeyInFile)?;
    let mut certs: Vec<X509> = Vec::new();
    if let Some(c) = parsed.cert {
        certs.push(c);
    }
    if let Some(ca) = parsed.ca {
        certs.extend(ca);
    }
    let leaf_idx = certs
        .iter()
        .position(|c| c.public_key().map(|p| p.public_eq(&key)).unwrap_or(false))
        .ok_or(SmimeFailure::NoKeyInFile)?;
    let ders: Vec<Vec<u8>> = certs.iter().filter_map(|c| c.to_der().ok()).collect();
    if ders.len() != certs.len() {
        return Err(SmimeFailure::Broken);
    }
    let leaf = ders[leaf_idx].clone();
    let leaf_fp = fingerprint(&leaf);
    let mut rest: Vec<Vec<u8>> = Vec::new();
    for d in ders {
        let fp = fingerprint(&d);
        if fp != leaf_fp && !rest.iter().any(|r| fingerprint(r) == fp) {
            rest.push(d);
        }
    }
    let key_der = key.private_key_to_pkcs8().map_err(|_| SmimeFailure::Unsupported)?;
    let mut chain = vec![leaf.clone()];
    chain.extend(order_chain(&leaf, rest));
    Ok(Identity { key_der, chain })
}

/// The issuers of [leaf] in order (as far as they're in [rest]), then anything else.
fn order_chain(leaf: &[u8], rest: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut left = rest;
    let mut cur = leaf.to_vec();
    loop {
        let Some(c) = CertParts::parse(&cur) else { break };
        if c.subject == c.issuer {
            break;
        }
        let issuer = c.issuer.to_vec();
        let Some(i) = left.iter().position(|o| CertParts::parse(o).is_some_and(|p| p.subject == issuer.as_slice())) else {
            break;
        };
        let next = left.remove(i);
        out.push(next.clone());
        cur = next;
    }
    out.extend(left);
    out
}

fn is_mac_failure(e: &openssl::error::ErrorStack) -> bool {
    e.errors().iter().any(|e| {
        // ERR_LIB_PKCS12 = 35, PKCS12_R_MAC_VERIFY_FAILURE = 113 (and the reason text, should those change).
        (e.library_code() == 35 && e.reason_code() == 113)
            || e.reason().is_some_and(|r| r.to_ascii_lowercase().contains("mac verify failure"))
    })
}

fn is_unsupported(e: &openssl::error::ErrorStack) -> bool {
    e.errors().iter().any(|e| {
        e.reason().is_some_and(|r| {
            let r = r.to_ascii_lowercase();
            r.contains("unsupported") || r.contains("fetch failed") || r.contains("unknown")
        })
    })
}

/// Loads OpenSSL's legacy provider (RC2, for older .p12 files) once, keeping the default one; whether it's there.
fn legacy_provider() -> bool {
    static LEGACY: OnceLock<Option<Provider>> = OnceLock::new();
    LEGACY
        .get_or_init(|| {
            let p = Provider::try_load(None, "legacy", true).ok();
            // Don't leave a failed load's errors behind for whoever looks next.
            let _ = openssl::error::ErrorStack::get();
            p
        })
        .is_some()
}

// ---------------------------------------------------------------------------------------------- certificates

/// Certificates in a .cer/.crt/.pem file: DER, or one or more PEM CERTIFICATE blocks. DER out.
pub fn read_certs(bytes: &[u8]) -> Result<Vec<Vec<u8>>, SmimeFailure> {
    if bytes.len() > MAX_BYTES {
        return Err(SmimeFailure::TooBig);
    }
    const BEGIN: &[u8] = b"-----BEGIN CERTIFICATE-----";
    const END: &[u8] = b"-----END CERTIFICATE-----";
    if find(bytes, BEGIN).is_some() {
        let mut out = Vec::new();
        let mut rest = bytes;
        while let Some(b) = find(rest, BEGIN) {
            let body = &rest[b + BEGIN.len()..];
            let Some(e) = find(body, END) else { break };
            let b64: Vec<u8> = body[..e].iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
            let text = std::str::from_utf8(&b64).map_err(|_| SmimeFailure::NotSmime)?;
            let der = openssl::base64::decode_block(text).map_err(|_| SmimeFailure::NotSmime)?;
            out.push(read_cert(&der)?);
            rest = &body[e + END.len()..];
        }
        if out.is_empty() {
            return Err(SmimeFailure::NotSmime);
        }
        return Ok(out);
    }
    Ok(vec![read_cert(bytes)?])
}

fn read_cert(der: &[u8]) -> Result<Vec<u8>, SmimeFailure> {
    let x = X509::from_der(der).map_err(|_| SmimeFailure::NotSmime)?;
    CertParts::parse(der).ok_or(SmimeFailure::NotSmime)?;
    x.to_der().map_err(|_| SmimeFailure::NotSmime)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A certificate as PEM text (64-character lines, `\n` line ends).
pub fn pem(cert_der: &[u8]) -> String {
    let b64 = openssl::base64::encode_block(cert_der);
    let mut s = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        s.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        s.push('\n');
    }
    s.push_str("-----END CERTIFICATE-----\n");
    s
}

/// SHA-256 of [cert_der], upper-case hex without colons.
pub fn fingerprint(cert_der: &[u8]) -> String {
    openssl::sha::sha256(cert_der).iter().map(|b| format!("{b:02X}")).collect()
}

/// What MailCtrl shows and checks about a certificate.
pub fn info(cert_der: &[u8]) -> Result<CertInfo, SmimeFailure> {
    if cert_der.len() > MAX_BYTES {
        return Err(SmimeFailure::TooBig);
    }
    let parts = CertParts::parse(cert_der).ok_or(SmimeFailure::NotSmime)?;
    let x = X509::from_der(cert_der).map_err(|_| SmimeFailure::NotSmime)?;

    let mut emails: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        let e = s.trim().to_lowercase();
        if !e.is_empty() && !emails.contains(&e) {
            emails.push(e);
        }
    };
    if let Some(sans) = x.subject_alt_names() {
        for gn in sans.iter() {
            if let Some(e) = gn.email() {
                add(e);
            }
        }
    }
    for entry in x.subject_name().entries_by_nid(Nid::PKCS9_EMAILADDRESS) {
        if let Ok(s) = entry.data().to_string() {
            add(&s);
        }
    }

    // Key usage and extended key usage; one that can't be read counts as absent (as in the Android app).
    let ku = parts.key_usage;
    let eku = parts.ext_key_usage.as_ref();
    let for_mail = eku.is_none_or(|e| e.iter().any(|o| oid_is(o, OID_EMAIL_PROTECTION) || oid_is(o, OID_ANY_EKU)));
    let rsa = oid_is(parts.spki_alg, OID_RSA);
    let ec = oid_is(parts.spki_alg, OID_EC_PUBLIC_KEY);
    // Bits: digitalSignature 0, nonRepudiation 1, keyEncipherment 2, keyAgreement 4 (in the first byte of the BIT STRING).
    let has_bit = |bit: u8| ku.is_none_or(|k| k & (0x8000u16 >> bit) != 0);

    let algorithm = (|| -> Option<String> {
        let pk = x.public_key().ok()?;
        if rsa {
            return Some(format!("RSA {}", pk.rsa().ok()?.n().num_bits()));
        }
        if ec {
            let nid = pk.ec_key().ok()?.group().curve_name()?;
            let curve = match nid {
                Nid::X9_62_PRIME256V1 => "P-256".to_string(),
                Nid::SECP384R1 => "P-384".to_string(),
                Nid::SECP521R1 => "P-521".to_string(),
                n => n.short_name().ok()?.to_string(),
            };
            return Some(format!("ECDSA {curve}"));
        }
        None
    })()
    .unwrap_or_else(|| oid_to_string(parts.spki_alg).unwrap_or_default());

    Ok(CertInfo {
        fingerprint: fingerprint(cert_der),
        name: name_of(x.subject_name()),
        emails,
        issuer: name_of(x.issuer_name()),
        not_before: parts.not_before,
        not_after: parts.not_after,
        can_sign: for_mail && (rsa || ec) && (has_bit(0) || has_bit(1)),
        can_encrypt: for_mail && (rsa && has_bit(2) || ec && has_bit(4)),
        self_signed: parts.subject == parts.issuer,
        algorithm: algorithm.trim().to_string(),
    })
}

/// A name's CN, or the whole name ("C=DE,O=Example,OU=Mail") when it has none.
fn name_of(name: &X509NameRef) -> String {
    if let Some(cn) = name.entries_by_nid(Nid::COMMONNAME).next() {
        if let Ok(s) = cn.data().to_string() {
            return s;
        }
    }
    name.entries()
        .map(|e| {
            let key = e.object().nid().short_name().map(str::to_string).unwrap_or_else(|_| e.object().to_string());
            let value = e.data().to_string().unwrap_or_default();
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// What's read from a certificate's DER directly.
struct CertParts<'a> {
    /// The issuer Name, whole TLV.
    issuer: &'a [u8],
    /// The serial number INTEGER, whole TLV.
    serial: &'a [u8],
    /// The subject Name, whole TLV.
    subject: &'a [u8],
    not_before: i64,
    not_after: i64,
    /// The public key algorithm OID (content bytes).
    spki_alg: &'a [u8],
    /// Key usage bits: first byte of the BIT STRING in the high 8 bits, second in the low 8.
    key_usage: Option<u16>,
    /// Extended key usage OIDs (content bytes).
    ext_key_usage: Option<Vec<&'a [u8]>>,
    subject_key_id: Option<Vec<u8>>,
}

impl<'a> CertParts<'a> {
    fn parse(der: &'a [u8]) -> Option<Self> {
        let (cert, _) = Tlv::read(der, 0)?;
        let mut c = cert.seq()?;
        let tbs = c.next()?;
        let mut t = tbs.seq()?;
        let mut first = t.next()?;
        if first.is(0xA0) {
            first = t.next()?; // version
        }
        if !first.is(0x02) {
            return None;
        }
        let serial = first.raw;
        let _sig_alg = t.next()?;
        let issuer = t.next()?;
        let validity = t.next()?;
        let subject = t.next()?;
        let spki = t.next()?;
        if !issuer.is(0x30) || !subject.is(0x30) {
            return None;
        }
        let mut v = validity.seq()?;
        let not_before = parse_time(&v.next()?)?;
        let not_after = parse_time(&v.next()?)?;
        let spki_alg = spki.seq()?.next()?.seq()?.next()?;
        if !spki_alg.is(0x06) {
            return None;
        }
        let mut parts = CertParts {
            issuer: issuer.raw,
            serial,
            subject: subject.raw,
            not_before,
            not_after,
            spki_alg: spki_alg.content,
            key_usage: None,
            ext_key_usage: None,
            subject_key_id: None,
        };
        while let Some(e) = t.next() {
            if !e.is(0xA3) {
                continue;
            }
            let Some(exts) = e.seq().and_then(|mut s| s.next()) else { continue };
            let Some(mut exts) = exts.seq() else { continue };
            while let Some(ext) = exts.next() {
                let Some(mut x) = ext.seq() else { continue };
                let Some(id) = x.next() else { continue };
                let mut val = x.next();
                if val.as_ref().is_some_and(|v| v.is(0x01)) {
                    val = x.next();
                }
                let Some(val) = val.filter(|v| v.is(0x04)) else { continue };
                let Some((inner, _)) = Tlv::read(val.content, 0) else { continue };
                if oid_is(id.content, OID_KEY_USAGE) {
                    if inner.is(0x03) && !inner.content.is_empty() {
                        let b1 = inner.content.get(1).copied().unwrap_or(0) as u16;
                        let b2 = inner.content.get(2).copied().unwrap_or(0) as u16;
                        parts.key_usage = Some((b1 << 8) | b2);
                    }
                } else if oid_is(id.content, OID_EXT_KEY_USAGE) {
                    if let Some(mut s) = inner.seq() {
                        let mut v = Vec::new();
                        while let Some(o) = s.next() {
                            if o.is(0x06) {
                                v.push(o.content);
                            }
                        }
                        parts.ext_key_usage = Some(v);
                    }
                } else if oid_is(id.content, "2.5.29.14") && inner.is(0x04) {
                    parts.subject_key_id = Some(inner.content.to_vec());
                }
            }
        }
        Some(parts)
    }
}

/// Whether a SignerIdentifier / RecipientIdentifier (IssuerAndSerialNumber, or [0] subject key ID) names [cert].
fn names(id: &Tlv, cert: &CertParts) -> bool {
    if id.class() == 0x80 && id.number == 0 {
        let Some(ski) = cert.subject_key_id.as_ref() else { return false };
        return octets(id, 0).is_some_and(|o| &o == ski);
    }
    let Some(mut s) = id.seq() else { return false };
    let (Some(issuer), Some(serial)) = (s.next(), s.next()) else { return false };
    if !serial.is(0x02) {
        return false;
    }
    let Some((cert_serial, _)) = Tlv::read(cert.serial, 0) else { return false };
    if strip_zeros(serial.content) != strip_zeros(cert_serial.content) {
        return false;
    }
    if issuer.raw == cert.issuer {
        return true;
    }
    // Same name, encoded differently: let OpenSSL compare them canonically.
    match (openssl::x509::X509Name::from_der(issuer.raw), openssl::x509::X509Name::from_der(cert.issuer)) {
        (Ok(a), Ok(b)) => a.try_cmp(&b).is_ok_and(|o| o == std::cmp::Ordering::Equal),
        _ => false,
    }
}

fn strip_zeros(b: &[u8]) -> &[u8] {
    let n = b.iter().take_while(|&&x| x == 0).count();
    &b[n.min(b.len().saturating_sub(1))..]
}

// ---------------------------------------------------------------------------------------------- kinds

/// What [data] holds (DER/BER ContentInfo), without failing: [`CmsKind::Other`] when it isn't CMS.
pub fn kind_of(data: &[u8]) -> CmsKind {
    let Some(oid) = content_info(data).map(|(oid, _)| oid) else { return CmsKind::Other };
    if oid_is(oid, OID_SIGNED_DATA) {
        CmsKind::SignedData
    } else if oid_is(oid, OID_ENVELOPED_DATA) {
        CmsKind::EnvelopedData
    } else if oid_is(oid, OID_AUTH_ENVELOPED_DATA) {
        CmsKind::AuthEnvelopedData
    } else {
        CmsKind::Other
    }
}

/// A ContentInfo's content type (OID content bytes) and its [0] EXPLICIT content.
fn content_info(data: &[u8]) -> Option<(&[u8], Option<Tlv<'_>>)> {
    if data.len() > MAX_BYTES {
        return None;
    }
    let (ci, _) = Tlv::read(data, 0)?;
    let mut s = ci.seq()?;
    let oid = s.next()?;
    if !oid.is(0x06) {
        return None;
    }
    let content = s.next().filter(|c| c.is(0xA0)).and_then(|c| c.seq());
    let content = match content {
        Some(mut c) => Some(c.next()?),
        None => None,
    };
    Some((oid.content, content))
}

// ---------------------------------------------------------------------------------------------- signing

/// A detached signature (DER ContentInfo with SignedData, no content) over [content], the MIME part exactly as
/// it is sent (CRLF line ends). SHA-256, RSA PKCS #1 v1.5 or ECDSA; signed attributes contentType, signingTime,
/// messageDigest and SMIMECapabilities; carries your certificate chain, so the other side can check it and
/// encrypt to you.
pub fn sign(content: &[u8], id: &Identity) -> Result<Vec<u8>, SmimeFailure> {
    signed_data(content, id, false)
}

/// A signature with the message inside it, as some programs send it (MailCtrl only reads these).
#[cfg(test)]
pub fn sign_opaque(content: &[u8], id: &Identity) -> Vec<u8> {
    signed_data(content, id, true).unwrap()
}

fn signed_data(content: &[u8], id: &Identity, inside: bool) -> Result<Vec<u8>, SmimeFailure> {
    if content.len() > MAX_BYTES {
        return Err(SmimeFailure::TooBig);
    }
    let key = private_key(&id.key_der).ok_or(SmimeFailure::Broken)?;
    let cert = CertParts::parse(id.cert()).ok_or(SmimeFailure::Broken)?;
    let hash = openssl::sha::sha256(content);

    let caps = seq(&[&seq(&[&oid_tlv(OID_AES256_CBC)]), &seq(&[&oid_tlv(OID_AES128_CBC)])]);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let attrs = [
        attribute(OID_CONTENT_TYPE, &oid_tlv(OID_DATA)),
        attribute(OID_SIGNING_TIME, &encode_time(now)),
        attribute(OID_MESSAGE_DIGEST, &tlv(0x04, &hash)),
        attribute(OID_SMIME_CAPABILITIES, &caps),
    ];
    let signed_set = set(&attrs.iter().map(Vec::as_slice).collect::<Vec<_>>());

    let (md_ok, sig_alg) = match key.id() {
        Id::RSA => (true, seq(&[&oid_tlv(OID_RSA), &[0x05, 0x00]])),
        Id::EC => (true, seq(&[&oid_tlv(OID_ECDSA_SHA256)])),
        _ => (false, Vec::new()),
    };
    if !md_ok {
        return Err(SmimeFailure::Unsupported);
    }
    let signature = (|| -> Result<Vec<u8>, openssl::error::ErrorStack> {
        let mut s = Signer::new(MessageDigest::sha256(), &key)?;
        if key.id() == Id::RSA {
            s.set_rsa_padding(Padding::PKCS1)?;
        }
        s.update(&signed_set)?;
        s.sign_to_vec()
    })()
    .map_err(|_| SmimeFailure::Broken)?;

    let digest_alg = seq(&[&oid_tlv(OID_SHA256)]);
    // The signed attributes again, as [0] IMPLICIT.
    let signed_attrs = {
        let mut v = signed_set.clone();
        v[0] = 0xA0;
        v
    };
    let signer_info = seq(&[
        &[0x02, 0x01, 0x01],
        &seq(&[cert.issuer, cert.serial]),
        &digest_alg,
        &signed_attrs,
        &sig_alg,
        &tlv(0x04, &signature),
    ]);
    let mut chain: Vec<&[u8]> = id.chain.iter().map(Vec::as_slice).collect();
    chain.sort();
    chain.dedup();
    let certs = tlv(0xA0, &chain.concat());
    let signed_data = seq(&[
        &[0x02, 0x01, 0x01],
        &set(&[&digest_alg]),
        &seq(&[&oid_tlv(OID_DATA), &if inside { tlv(0xA0, &tlv(0x04, content)) } else { vec![] }]),
        &certs,
        &set(&[&signer_info]),
    ]);
    Ok(seq(&[&oid_tlv(OID_SIGNED_DATA), &tlv(0xA0, &signed_data)]))
}

fn attribute(oid: &str, value: &[u8]) -> Vec<u8> {
    seq(&[&oid_tlv(oid), &set(&[value])])
}

fn private_key(der: &[u8]) -> Option<PKey<Private>> {
    PKey::private_key_from_pkcs8(der).or_else(|_| PKey::private_key_from_der(der)).ok()
}

// ---------------------------------------------------------------------------------------------- checking signatures

/// Checks an S/MIME signature: detached over [content] (the first part of multipart/signed, exactly as
/// received), or, with [content] None, an opaque one that carries the message itself (returned in
/// [`Verified::content`]). Only the mathematics: whether to trust the signer is [`trusted`]'s question.
/// Never fails: anything that isn't a readable signature is [`SigStatus::Bad`].
pub fn verify(content: Option<&[u8]>, der: &[u8]) -> Verified {
    let bad = Verified { status: SigStatus::Bad, signer: None, certs: Vec::new(), signing_time: None, content: None };
    std::panic::catch_unwind(|| verify_inner(content, der)).ok().flatten().unwrap_or(bad)
}

fn verify_inner(content: Option<&[u8]>, der: &[u8]) -> Option<Verified> {
    if content.is_some_and(|c| c.len() > MAX_BYTES) {
        return None;
    }
    let (oid, sd) = content_info(der)?;
    if !oid_is(oid, OID_SIGNED_DATA) {
        return None;
    }
    let mut sd = sd?.seq()?;
    let _version = sd.next().filter(|v| v.is(0x02))?;
    let _digest_algs = sd.next().filter(|v| v.is(0x31))?;
    let mut encap = sd.next()?.seq()?;
    let _type = encap.next().filter(|v| v.is(0x06))?;
    let inside = match encap.next() {
        Some(e) if e.is(0xA0) => Some(octets(&e.seq()?.next()?, 0)?),
        _ => None,
    };
    let data: &[u8] = match (content, inside.as_ref()) {
        (Some(c), _) => c,
        (None, Some(i)) => i,
        (None, None) => return None,
    };
    let mut next = sd.next()?;
    let mut certs: Vec<Vec<u8>> = Vec::new();
    if next.class() == 0x80 && next.number == 0 && next.constructed() {
        let mut s = next.seq()?;
        while let Some(c) = s.next() {
            if c.is(0x30) && CertParts::parse(c.raw).is_some() {
                certs.push(c.raw.to_vec());
            }
        }
        next = sd.next()?;
    }
    if next.class() == 0x80 && next.number == 1 {
        next = sd.next()?; // CRLs
    }
    if !next.is(0x31) {
        return None;
    }
    let mut infos = next.seq()?;
    let mut best: Option<Verified> = None;
    let opaque = if content.is_none() { inside.clone() } else { None };
    let mut any = false;
    while let Some(si) = infos.next() {
        any = true;
        let (status, signer, time) = verify_one(&si, data, &certs);
        let r = Verified { status, signer, certs: certs.clone(), signing_time: time, content: opaque.clone() };
        if status == SigStatus::Valid {
            return Some(r);
        }
        if best.as_ref().is_none_or(|b| rank(r.status) < rank(b.status)) {
            best = Some(r);
        }
    }
    if !any {
        return None;
    }
    best
}

/// Which result to report when no signer checks out: a bad signature first, it's the one that matters.
fn rank(s: SigStatus) -> u8 {
    match s {
        SigStatus::Valid => 0,
        SigStatus::Bad => 1,
        SigStatus::NoCert => 2,
        SigStatus::Unsupported => 3,
    }
}

fn verify_one(si: &Tlv, data: &[u8], certs: &[Vec<u8>]) -> (SigStatus, Option<Vec<u8>>, Option<i64>) {
    let Some(mut s) = si.seq() else { return (SigStatus::Bad, None, None) };
    let parsed = (|| {
        let _version = s.next()?;
        let sid = s.next()?;
        let digest_alg = s.next()?;
        let mut n = s.next()?;
        let signed_attrs = if n.class() == 0x80 && n.number == 0 {
            let a = n;
            n = s.next()?;
            Some(a)
        } else {
            None
        };
        let sig_alg = n;
        let sig = s.next().filter(|t| t.is(0x04))?;
        Some((sid, digest_alg, signed_attrs, sig_alg, sig))
    })();
    let Some((sid, digest_alg, signed_attrs, sig_alg, sig)) = parsed else { return (SigStatus::Bad, None, None) };

    let signer = certs.iter().find(|c| CertParts::parse(c).is_some_and(|p| names(&sid, &p))).cloned();
    let time = signed_attrs
        .as_ref()
        .and_then(|a| attr_value(a, OID_SIGNING_TIME))
        .and_then(|t| parse_time(&t));
    let result = |s: SigStatus| (s, signer.clone(), time);
    let Some(signer_der) = signer.as_ref() else { return result(SigStatus::NoCert) };

    let Some(digest_oid) = alg_oid(&digest_alg) else { return result(SigStatus::Bad) };
    let Some(md) = digest_for(digest_oid) else { return result(SigStatus::Unsupported) };
    let Ok(hash) = openssl::hash::hash(md, data) else { return result(SigStatus::Unsupported) };

    let to_verify: Vec<u8>;
    let to_verify_ref: &[u8] = match signed_attrs.as_ref() {
        Some(a) => {
            let Some(md_attr) = attr_value(a, OID_MESSAGE_DIGEST).filter(|t| t.is(0x04)) else {
                return result(SigStatus::Bad);
            };
            let Some(want) = octets(&md_attr, 0) else { return result(SigStatus::Bad) };
            if want.len() != hash.len() || !openssl::memcmp::eq(&want, &hash) {
                return result(SigStatus::Bad);
            }
            // The signed attributes are signed as an explicit SET OF.
            to_verify = tlv(0x31, a.content);
            &to_verify
        }
        None => data,
    };

    let Ok(x) = X509::from_der(signer_der) else { return result(SigStatus::Unsupported) };
    let Ok(pub_key) = x.public_key() else { return result(SigStatus::Unsupported) };
    let Some(sig_bytes) = octets(&sig, 0) else { return result(SigStatus::Bad) };
    match check_signature(&sig_alg, digest_oid, &pub_key, to_verify_ref, &sig_bytes) {
        None => result(SigStatus::Unsupported),
        Some(true) => result(SigStatus::Valid),
        Some(false) => result(SigStatus::Bad),
    }
}

/// Whether [sig] is good: None when the algorithm isn't one MailCtrl checks.
fn check_signature(sig_alg: &Tlv, digest_oid: &[u8], key: &PKey<Public>, data: &[u8], sig: &[u8]) -> Option<bool> {
    let mut a = sig_alg.seq()?;
    let oid_t = a.next().filter(|t| t.is(0x06))?;
    let oid = oid_t.content;
    let params = a.next();
    let is_rsa = key.id() == Id::RSA || key.id() == Id::RSA_PSS;
    let is_ec = key.id() == Id::EC;
    let lookup = |table: &[(&'static str, &'static str)]| -> Option<&'static str> {
        table.iter().find(|(s, _)| oid_is(oid, s)).map(|(_, d)| *d)
    };

    enum Kind {
        Pkcs1(MessageDigest),
        Pss(MessageDigest, MessageDigest, i32),
        Ecdsa(MessageDigest),
    }
    let kind = if oid_is(oid, OID_RSASSA_PSS) && is_rsa {
        let (hash, mgf, salt) = pss_params(params.as_ref())?;
        Kind::Pss(hash, mgf, salt)
    } else if is_rsa && key.id() == Id::RSA && (oid_is(oid, OID_RSA) || lookup(RSA_WITH).is_some()) {
        let d = lookup(RSA_WITH).map(oid_bytes).unwrap_or_else(|| digest_oid.to_vec());
        Kind::Pkcs1(digest_for(&d)?)
    } else if is_ec && (oid_is(oid, OID_EC_PUBLIC_KEY) || lookup(ECDSA_WITH).is_some()) {
        let d = lookup(ECDSA_WITH).map(oid_bytes).unwrap_or_else(|| digest_oid.to_vec());
        Kind::Ecdsa(digest_for(&d)?)
    } else {
        return None;
    };
    let ok = (|| -> Result<bool, openssl::error::ErrorStack> {
        let md = match kind {
            Kind::Pkcs1(m) | Kind::Ecdsa(m) | Kind::Pss(m, _, _) => m,
        };
        let mut v = Verifier::new(md, key)?;
        match kind {
            Kind::Pkcs1(_) => v.set_rsa_padding(Padding::PKCS1)?,
            Kind::Pss(_, mgf, salt) => {
                v.set_rsa_padding(Padding::PKCS1_PSS)?;
                v.set_rsa_pss_saltlen(RsaPssSaltlen::custom(salt))?;
                v.set_rsa_mgf1_md(mgf)?;
            }
            Kind::Ecdsa(_) => {}
        }
        v.update(data)?;
        v.verify(sig)
    })()
    .unwrap_or(false);
    let _ = openssl::error::ErrorStack::get();
    Some(ok)
}

/// RSASSA-PSS-params: hash, MGF1 hash, salt length (with the RFC 4055 defaults SHA-1, MGF1-SHA-1, 20).
fn pss_params(params: Option<&Tlv>) -> Option<(MessageDigest, MessageDigest, i32)> {
    let mut hash = oid_bytes(OID_SHA1);
    let mut mgf = oid_bytes(OID_SHA1);
    let mut salt: i32 = 20;
    if let Some(p) = params.filter(|p| p.is(0x30)) {
        let mut s = p.seq()?;
        while let Some(f) = s.next() {
            if f.class() != 0x80 {
                return None;
            }
            let inner = f.seq()?.next()?;
            match f.number {
                0 => hash = alg_oid(&inner)?.to_vec(),
                1 => {
                    let mut m = inner.seq()?;
                    if !oid_is(m.next()?.content, OID_MGF1) {
                        return None;
                    }
                    mgf = alg_oid(&m.next()?)?.to_vec();
                }
                2 => salt = small_int(&inner)?,
                _ => {}
            }
        }
    }
    Some((digest_for(&hash)?, digest_for(&mgf)?, salt))
}

fn digest_for(oid: &[u8]) -> Option<MessageDigest> {
    if oid_is(oid, OID_SHA1) {
        Some(MessageDigest::sha1())
    } else if oid_is(oid, OID_SHA224) {
        Some(MessageDigest::sha224())
    } else if oid_is(oid, OID_SHA256) {
        Some(MessageDigest::sha256())
    } else if oid_is(oid, OID_SHA384) {
        Some(MessageDigest::sha384())
    } else if oid_is(oid, OID_SHA512) {
        Some(MessageDigest::sha512())
    } else {
        None
    }
}

fn md_for(oid: &[u8]) -> Option<&'static openssl::md::MdRef> {
    if oid_is(oid, OID_SHA1) {
        Some(Md::sha1())
    } else if oid_is(oid, OID_SHA224) {
        Some(Md::sha224())
    } else if oid_is(oid, OID_SHA256) {
        Some(Md::sha256())
    } else if oid_is(oid, OID_SHA384) {
        Some(Md::sha384())
    } else if oid_is(oid, OID_SHA512) {
        Some(Md::sha512())
    } else {
        None
    }
}

/// The first value of the attribute [oid] in a SET OF Attribute.
fn attr_value<'a>(attrs: &Tlv<'a>, oid: &str) -> Option<Tlv<'a>> {
    let mut s = attrs.seq()?;
    while let Some(a) = s.next() {
        let Some(mut a) = a.seq() else { continue };
        let Some(t) = a.next() else { continue };
        if t.is(0x06) && oid_is(t.content, oid) {
            return a.next()?.seq()?.next();
        }
    }
    None
}

/// An AlgorithmIdentifier's OID.
fn alg_oid<'a>(alg: &Tlv<'a>) -> Option<&'a [u8]> {
    alg.seq()?.next().filter(|t| t.is(0x06)).map(|t| t.content)
}

// ---------------------------------------------------------------------------------------------- encrypting

/// Encrypts [content] (a whole MIME part) to [recipients] (include your own certificate, so you can read it in
/// Sent): DER ContentInfo with EnvelopedData, AES-256-CBC, the key wrapped for each with RSA PKCS #1 v1.5 and
/// named by issuer and serial number, or by key agreement for an elliptic-curve certificate.
/// [`SmimeFailure::CantEncryptTo`] for a certificate with another kind of key.
pub fn encrypt(content: &[u8], recipients: &[Vec<u8>]) -> Result<Vec<u8>, SmimeFailure> {
    if content.len() > MAX_BYTES {
        return Err(SmimeFailure::TooBig);
    }
    if recipients.is_empty() {
        return Err(SmimeFailure::CantEncryptTo);
    }
    let mut cek = [0u8; 32];
    let mut iv = [0u8; 16];
    openssl::rand::rand_bytes(&mut cek).map_err(|_| SmimeFailure::Broken)?;
    openssl::rand::rand_bytes(&mut iv).map_err(|_| SmimeFailure::Broken)?;
    let result = (|| {
        let encrypted =
            openssl::symm::encrypt(Cipher::aes_256_cbc(), &cek, Some(&iv), content).map_err(|_| SmimeFailure::Broken)?;
        let mut infos: Vec<Vec<u8>> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for cert in recipients {
            let fp = fingerprint(cert);
            if seen.contains(&fp) {
                continue;
            }
            seen.push(fp);
            let parts = CertParts::parse(cert).ok_or(SmimeFailure::CantEncryptTo)?;
            let key = X509::from_der(cert).and_then(|x| x.public_key()).map_err(|_| SmimeFailure::CantEncryptTo)?;
            if key.id() == Id::EC {
                infos.push(agree_and_wrap(&cek, &key, &parts).ok_or(SmimeFailure::CantEncryptTo)?);
                continue;
            }
            if key.id() != Id::RSA {
                return Err(SmimeFailure::CantEncryptTo);
            }
            let ek = (|| -> Result<Vec<u8>, openssl::error::ErrorStack> {
                let mut ctx = PkeyCtx::new(&key)?;
                ctx.encrypt_init()?;
                ctx.set_rsa_padding(Padding::PKCS1)?;
                let mut out = Vec::new();
                ctx.encrypt_to_vec(&cek, &mut out)?;
                Ok(out)
            })()
            .map_err(|_| SmimeFailure::CantEncryptTo)?;
            infos.push(seq(&[
                &[0x02, 0x01, 0x00],
                &seq(&[parts.issuer, parts.serial]),
                &seq(&[&oid_tlv(OID_RSA), &[0x05, 0x00]]),
                &tlv(0x04, &ek),
            ]));
        }
        let eci = seq(&[
            &oid_tlv(OID_DATA),
            &seq(&[&oid_tlv(OID_AES256_CBC), &tlv(0x04, &iv)]),
            &tlv(0x80, &encrypted),
        ]);
        // Version 2 as soon as one of them is by key agreement.
        let version = if infos.iter().any(|i| i[0] == 0xA1) { 2 } else { 0 };
        let ed = seq(&[&[0x02, 0x01, version], &set(&infos.iter().map(Vec::as_slice).collect::<Vec<_>>()), &eci]);
        Ok(seq(&[&oid_tlv(OID_ENVELOPED_DATA), &tlv(0xA0, &ed)]))
    })();
    cek.fill(0);
    result
}

/// A KeyAgreeRecipientInfo for the elliptic-curve certificate [cert] with the public key [theirs]: a key made for
/// this one message agrees with theirs on a key that wraps [cek].
fn agree_and_wrap(cek: &[u8], theirs: &PKey<Public>, cert: &CertParts) -> Option<Vec<u8>> {
    let ec = theirs.ec_key().ok()?;
    let group = ec.group();
    let once = PKey::from_ec_key(EcKey::generate(group).ok()?).ok()?;
    let mut ctx = BigNumContext::new().ok()?;
    let point = once.ec_key().ok()?.public_key().to_bytes(group, PointConversionForm::UNCOMPRESSED, &mut ctx).ok()?;
    // As strong as the curve.
    let (scheme, digest) = match group.degree() {
        0..=256 => ("1.3.132.1.11.1", OID_SHA256),
        257..=384 => ("1.3.132.1.11.2", OID_SHA384),
        _ => ("1.3.132.1.11.3", OID_SHA512),
    };
    let wrap_alg = seq(&[&oid_tlv(OID_AES256_WRAP)]);
    let mut z = agreed(&once, theirs)?;
    let mut kek = x963(&z, digest_for(&oid_bytes(digest))?, &wrap_alg, None, 32)?;
    z.fill(0);
    let wrapped = wrap(&kek, cek);
    kek.fill(0);
    let mut bits = vec![0u8];
    bits.extend(&point);
    let originator = tlv(0xA0, &tlv(0xA1, &[seq(&[&oid_tlv(OID_EC_PUBLIC_KEY)]), tlv(0x03, &bits)].concat()));
    let to = seq(&[&seq(&[&seq(&[cert.issuer, cert.serial]), &tlv(0x04, &wrapped?)])]);
    Some(tlv(0xA1, &[&[0x02, 0x01, 0x03][..], &originator, &seq(&[&oid_tlv(scheme), &wrap_alg]), &to].concat()))
}

/// The secret [mine] and [theirs] agree on (ECDH).
fn agreed(mine: &PKey<Private>, theirs: &PKey<Public>) -> Option<Vec<u8>> {
    let mut d = Deriver::new(mine).ok()?;
    d.set_peer(theirs).ok()?;
    d.derive_to_vec().ok()
}

/// The X9.63 key derivation with ECC-CMS-SharedInfo (RFC 5753): [len] bytes. [wrap_alg]: the key wrap's
/// AlgorithmIdentifier exactly as in the message; [ukm]: the sender's extra bytes, when there are any.
fn x963(z: &[u8], md: MessageDigest, wrap_alg: &[u8], ukm: Option<&[u8]>, len: usize) -> Option<Vec<u8>> {
    let extra = ukm.map(|u| tlv(0xA0, &tlv(0x04, u))).unwrap_or_default();
    let shared = seq(&[wrap_alg, &extra, &tlv(0xA2, &tlv(0x04, &(len as u32 * 8).to_be_bytes()))]);
    let mut out = Vec::new();
    for n in 1u32.. {
        let mut h = openssl::hash::Hasher::new(md).ok()?;
        h.update(z).ok()?;
        h.update(&n.to_be_bytes()).ok()?;
        h.update(&shared).ok()?;
        out.extend_from_slice(&h.finish().ok()?);
        if out.len() >= len {
            break;
        }
    }
    out.truncate(len);
    Some(out)
}

/// One AES block, encrypted or decrypted.
fn aes_block(kek: &[u8], mode: Mode, block: &[u8; 16]) -> Option<[u8; 16]> {
    let c = match kek.len() {
        16 => Cipher::aes_128_ecb(),
        24 => Cipher::aes_192_ecb(),
        32 => Cipher::aes_256_ecb(),
        _ => return None,
    };
    let mut x = Crypter::new(c, mode, kek, None).ok()?;
    x.pad(false);
    let mut out = [0u8; 32];
    let n = x.update(block, &mut out).ok()?;
    let n = n + x.finalize(&mut out[n..]).ok()?;
    (n == 16).then(|| out[..16].try_into().unwrap())
}

const WRAP_CHECK: [u8; 8] = [0xA6; 8];

/// AES key wrap (RFC 3394).
fn wrap(kek: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    if key.len() < 16 || key.len() % 8 != 0 {
        return None;
    }
    let mut a = WRAP_CHECK;
    let mut r: Vec<[u8; 8]> = key.chunks(8).map(|c| c.try_into().unwrap()).collect();
    let n = r.len() as u64;
    for j in 0..6u64 {
        for (i, half) in r.iter_mut().enumerate() {
            let b = aes_block(kek, Mode::Encrypt, &[a, *half].concat().try_into().ok()?)?;
            a = (u64::from_be_bytes(b[..8].try_into().unwrap()) ^ (n * j + i as u64 + 1)).to_be_bytes();
            half.copy_from_slice(&b[8..]);
        }
    }
    Some([&a[..], &r.concat()].concat())
}

/// The key in [wrapped] (RFC 3394); None when it's damaged or the key isn't the right one.
fn unwrap(kek: &[u8], wrapped: &[u8]) -> Option<Vec<u8>> {
    if wrapped.len() < 24 || wrapped.len() % 8 != 0 || wrapped.len() > 72 {
        return None;
    }
    let mut a: [u8; 8] = wrapped[..8].try_into().unwrap();
    let mut r: Vec<[u8; 8]> = wrapped[8..].chunks(8).map(|c| c.try_into().unwrap()).collect();
    let n = r.len() as u64;
    for j in (0..6u64).rev() {
        for (i, half) in r.iter_mut().enumerate().rev() {
            let t = (u64::from_be_bytes(a) ^ (n * j + i as u64 + 1)).to_be_bytes();
            let b = aes_block(kek, Mode::Decrypt, &[t, *half].concat().try_into().ok()?)?;
            a = b[..8].try_into().unwrap();
            half.copy_from_slice(&b[8..]);
        }
    }
    openssl::memcmp::eq(&a, &WRAP_CHECK).then(|| r.concat())
}

// ---------------------------------------------------------------------------------------------- decrypting

/// Decrypts an S/MIME encrypted message (EnvelopedData) with whichever of [ids] it's encrypted to: the inner
/// MIME part. AES-CBC or AES-GCM (128/192/256) or Triple DES; the key wrapped with RSA PKCS #1 v1.5 or RSA-OAEP,
/// or by key agreement for an elliptic-curve certificate. [`SmimeFailure::NotForYou`] when it's to none of them;
/// [`SmimeFailure::Unsupported`] for messages only to recipients of other kinds (a password, say).
pub fn decrypt(data: &[u8], ids: &[Identity]) -> Result<Vec<u8>, SmimeFailure> {
    if data.len() > MAX_BYTES {
        return Err(SmimeFailure::TooBig);
    }
    let (oid, ed) = content_info(data).ok_or(SmimeFailure::NotSmime)?;
    let auth = oid_is(oid, OID_AUTH_ENVELOPED_DATA);
    if !auth && !oid_is(oid, OID_ENVELOPED_DATA) {
        return Err(SmimeFailure::NotSmime);
    }
    let (infos, eci, seal) = (|| {
        let mut ed = ed?.seq()?;
        let _version = ed.next().filter(|t| t.is(0x02))?;
        let mut n = ed.next()?;
        if n.class() == 0x80 && n.number == 0 {
            n = ed.next()?; // originatorInfo
        }
        if !n.is(0x31) {
            return None;
        }
        let eci = ed.next().filter(|t| t.is(0x30))?;
        if !auth {
            return Some((n, eci, None));
        }
        // What AES-GCM checks along with the content: its signed-along attributes (as a SET), and the check value.
        let mut m = ed.next()?;
        let mut aad = vec![];
        if m.is(0xA1) {
            aad = tlv(0x31, m.content);
            m = ed.next()?;
        }
        Some((n, eci, Some((aad, octets(&m, 0)?))))
    })()
    .ok_or(SmimeFailure::Broken)?;

    let keys: Vec<(PKey<Private>, CertParts)> =
        ids.iter().filter_map(|id| Some((private_key(&id.key_der)?, CertParts::parse(id.cert())?))).collect();
    let mut saw_mine = false;
    let mut saw_other = false;
    let mut ris = infos.seq().ok_or(SmimeFailure::Broken)?;
    while let Some(ri) = ris.next() {
        if ri.is(0xA1) {
            for (key, cert) in &keys {
                match agreed_key(&ri, key, cert) {
                    Agreed::NotTo => {}
                    Agreed::Other => saw_other = true,
                    Agreed::Damaged => saw_mine = true,
                    Agreed::Key(mut cek) => {
                        saw_mine = true;
                        let r = decrypt_content(&eci, &cek, seal.as_ref());
                        cek.fill(0);
                        match r {
                            Ok(plain) => return Ok(plain),
                            Err(SmimeFailure::Unsupported) => return Err(SmimeFailure::Unsupported),
                            Err(_) => {}
                        }
                    }
                }
            }
            continue;
        }
        if !ri.is(0x30) {
            saw_other = true; // [2] KEK, [3] password, [4] other
            continue;
        }
        let Some((rid, alg, ek)) = (|| {
            let mut k = ri.seq()?;
            let _version = k.next()?;
            let rid = k.next()?;
            let alg = k.next().filter(|t| t.is(0x30))?;
            let ek = octets(&k.next().filter(|t| t.tag_byte() == 0x04 || t.tag_byte() == 0x24)?, 0)?;
            Some((rid, alg, ek))
        })() else {
            continue;
        };
        for (key, cert) in &keys {
            if !names(&rid, cert) {
                continue;
            }
            saw_mine = true;
            let Some(mut cek) = unwrap_key(&alg, &ek, key)? else { continue };
            let r = decrypt_content(&eci, &cek, seal.as_ref());
            cek.fill(0);
            match r {
                Ok(plain) => return Ok(plain),
                Err(SmimeFailure::Unsupported) => return Err(SmimeFailure::Unsupported),
                Err(_) => {}
            }
        }
    }
    Err(if saw_mine {
        SmimeFailure::Broken
    } else if saw_other {
        SmimeFailure::Unsupported
    } else {
        SmimeFailure::NotForYou
    })
}

/// What a KeyAgreeRecipientInfo holds for one of your certificates.
enum Agreed {
    NotTo,
    /// For it, but in a way MailCtrl doesn't do.
    Other,
    Damaged,
    Key(Vec<u8>),
}

fn agreed_key(ri: &Tlv, key: &PKey<Private>, cert: &CertParts) -> Agreed {
    let parts = (|| {
        let mut k = ri.seq()?;
        let _version = k.next().filter(|t| t.is(0x02))?;
        let originator = k.next().filter(|t| t.is(0xA0))?;
        let mut n = k.next()?;
        let mut ukm = None;
        if n.is(0xA1) {
            ukm = Some(octets(&n.seq()?.next()?, 0)?);
            n = k.next()?;
        }
        let alg = Some(n).filter(|t| t.is(0x30))?;
        Some((originator, ukm, alg, k.next().filter(|t| t.is(0x30))?))
    })();
    let Some((originator, ukm, alg, tos)) = parts else { return Agreed::NotTo };
    let mut wrapped = None;
    let Some(mut tos) = tos.seq() else { return Agreed::NotTo };
    while let Some(to) = tos.next() {
        let Some(mut t) = to.seq() else { continue };
        let (Some(rid), Some(ek)) = (t.next(), t.next()) else { continue };
        // Named by issuer and number, or [0] by its key ID (first in a sequence here).
        let mine = if rid.is(0xA0) {
            rid.seq().and_then(|mut c| octets(&c.next()?, 0)).is_some_and(|id| Some(&id) == cert.subject_key_id.as_ref())
        } else {
            names(&rid, cert)
        };
        if mine {
            wrapped = octets(&ek, 0);
        }
    }
    let Some(wrapped) = wrapped else { return Agreed::NotTo };
    let known = (|| {
        let mut a = alg.seq()?;
        let scheme = a.next()?.content;
        let wrap_alg = a.next()?;
        let digest = ECDH_KDF.iter().find(|(o, _)| oid_is(scheme, o))?.1;
        let wrap_oid = alg_oid(&wrap_alg)?;
        let len = AES_WRAP.iter().find(|(o, _)| oid_is(wrap_oid, o))?.1;
        // The sender's key made for this message ([1]), a point on your own key's curve.
        let their = originator.seq()?.next().filter(|t| t.is(0xA1))?;
        let mut o = their.seq()?;
        let _alg = o.next()?;
        let bits = o.next().filter(|t| t.is(0x03))?.content;
        (key.id() == Id::EC).then_some((digest, wrap_alg.raw, len, bits))
    })();
    let Some((digest, wrap_alg, len, bits)) = known else { return Agreed::Other };
    let r = (|| {
        let ec = key.ec_key().ok()?;
        let mut ctx = BigNumContext::new().ok()?;
        // Refuses a point that isn't on the curve.
        let point = EcPoint::from_bytes(ec.group(), bits.strip_prefix(&[0])?, &mut ctx).ok()?;
        let theirs = EcKey::from_public_key(ec.group(), &point).ok()?;
        theirs.check_key().ok()?;
        let mut z = agreed(key, &PKey::from_ec_key(theirs).ok()?)?;
        let mut kek = x963(&z, digest_for(&oid_bytes(digest))?, wrap_alg, ukm.as_deref(), len)?;
        z.fill(0);
        let cek = unwrap(&kek, &wrapped);
        kek.fill(0);
        cek
    })();
    let _ = openssl::error::ErrorStack::get();
    r.map_or(Agreed::Damaged, Agreed::Key)
}

/// The content-encryption key, unwrapped with [key]; Ok(None) when that doesn't work (wrong key, damaged).
fn unwrap_key(alg: &Tlv, ek: &[u8], key: &PKey<Private>) -> Result<Option<Vec<u8>>, SmimeFailure> {
    if key.id() != Id::RSA {
        return Ok(None);
    }
    let mut a = alg.seq().ok_or(SmimeFailure::Broken)?;
    let oid = a.next().filter(|t| t.is(0x06)).ok_or(SmimeFailure::Broken)?;
    let params = a.next();
    enum Wrap {
        Pkcs1,
        Oaep(&'static openssl::md::MdRef, &'static openssl::md::MdRef, Option<Vec<u8>>),
    }
    let wrap = if oid_is(oid.content, OID_RSA) {
        Wrap::Pkcs1
    } else if oid_is(oid.content, OID_RSAES_OAEP) {
        let (h, m, l) = oaep_params(params.as_ref()).ok_or(SmimeFailure::Unsupported)?;
        Wrap::Oaep(h, m, l)
    } else {
        return Err(SmimeFailure::Unsupported);
    };
    let r = (|| -> Result<Vec<u8>, openssl::error::ErrorStack> {
        let mut ctx = PkeyCtx::new(key)?;
        ctx.decrypt_init()?;
        match &wrap {
            Wrap::Pkcs1 => ctx.set_rsa_padding(Padding::PKCS1)?,
            Wrap::Oaep(h, m, l) => {
                ctx.set_rsa_padding(Padding::PKCS1_OAEP)?;
                ctx.set_rsa_oaep_md(h)?;
                ctx.set_rsa_mgf1_md(m)?;
                if let Some(l) = l.as_ref().filter(|l| !l.is_empty()) {
                    ctx.set_rsa_oaep_label(l)?;
                }
            }
        }
        let mut out = Vec::new();
        ctx.decrypt_to_vec(ek, &mut out)?;
        Ok(out)
    })();
    let _ = openssl::error::ErrorStack::get();
    Ok(r.ok())
}

/// RSAES-OAEP-params: hash, MGF1 hash, label (with the RFC 4055 defaults SHA-1, MGF1-SHA-1, empty).
fn oaep_params(
    params: Option<&Tlv>,
) -> Option<(&'static openssl::md::MdRef, &'static openssl::md::MdRef, Option<Vec<u8>>)> {
    let mut hash = oid_bytes(OID_SHA1);
    let mut mgf = oid_bytes(OID_SHA1);
    let mut label = None;
    if let Some(p) = params.filter(|p| p.is(0x30)) {
        let mut s = p.seq()?;
        while let Some(f) = s.next() {
            if f.class() != 0x80 {
                return None;
            }
            let inner = f.seq()?.next()?;
            match f.number {
                0 => hash = alg_oid(&inner)?.to_vec(),
                1 => {
                    let mut m = inner.seq()?;
                    if !oid_is(m.next()?.content, OID_MGF1) {
                        return None;
                    }
                    mgf = alg_oid(&m.next()?)?.to_vec();
                }
                2 => {
                    let mut ps = inner.seq()?;
                    let _p_specified = ps.next()?;
                    label = ps.next().and_then(|l| octets(&l, 0));
                }
                _ => {}
            }
        }
    }
    Some((md_for(&hash)?, md_for(&mgf)?, label))
}

/// [seal]: for AuthEnvelopedData, what's checked along with the content, and the check value.
fn decrypt_content(eci: &Tlv, cek: &[u8], seal: Option<&(Vec<u8>, Vec<u8>)>) -> Result<Vec<u8>, SmimeFailure> {
    let mut s = eci.seq().ok_or(SmimeFailure::Broken)?;
    let _type = s.next().ok_or(SmimeFailure::Broken)?;
    let alg = s.next().ok_or(SmimeFailure::Broken)?;
    let encrypted = s
        .next()
        .filter(|t| t.class() == 0x80 && t.number == 0)
        .and_then(|t| octets(&t, 0))
        .ok_or(SmimeFailure::Broken)?;
    let mut a = alg.seq().ok_or(SmimeFailure::Broken)?;
    let oid = a.next().filter(|t| t.is(0x06)).ok_or(SmimeFailure::Broken)?.content;
    if let Some((aad, mac)) = seal {
        let (cipher, key_len) = if oid_is(oid, OID_AES128_GCM) {
            (Cipher::aes_128_gcm(), 16)
        } else if oid_is(oid, OID_AES192_GCM) {
            (Cipher::aes_192_gcm(), 24)
        } else if oid_is(oid, OID_AES256_GCM) {
            (Cipher::aes_256_gcm(), 32)
        } else {
            return Err(SmimeFailure::Unsupported);
        };
        let mut p = a.next().and_then(|t| t.seq()).ok_or(SmimeFailure::Broken)?;
        let nonce = p.next().filter(|t| t.is(0x04)).map(|t| t.content).ok_or(SmimeFailure::Broken)?;
        let mac_len = p.next().as_ref().and_then(small_int).unwrap_or(12);
        // Not shorter than RFC 5084 allows: a short check value could be guessed.
        if cek.len() != key_len || nonce.is_empty() || !(12..=16).contains(&mac_len) || mac.len() != mac_len as usize {
            return Err(SmimeFailure::Broken);
        }
        let r = openssl::symm::decrypt_aead(cipher, cek, Some(nonce), aad, &encrypted, mac).map_err(|_| SmimeFailure::Broken);
        let _ = openssl::error::ErrorStack::get();
        return r;
    }
    let (cipher, key_len, iv_len) = if oid_is(oid, OID_AES128_CBC) {
        (Cipher::aes_128_cbc(), 16, 16)
    } else if oid_is(oid, OID_AES192_CBC) {
        (Cipher::aes_192_cbc(), 24, 16)
    } else if oid_is(oid, OID_AES256_CBC) {
        (Cipher::aes_256_cbc(), 32, 16)
    } else if oid_is(oid, OID_DES_EDE3_CBC) {
        (Cipher::des_ede3_cbc(), 24, 8)
    } else {
        return Err(SmimeFailure::Unsupported);
    };
    let iv = a.next().filter(|t| t.is(0x04)).map(|t| t.content).ok_or(SmimeFailure::Broken)?;
    if iv.len() != iv_len || cek.len() != key_len {
        return Err(SmimeFailure::Broken);
    }
    let r = openssl::symm::decrypt(cipher, cek, Some(iv), &encrypted).map_err(|_| SmimeFailure::Broken);
    let _ = openssl::error::ErrorStack::get();
    r
}

// ---------------------------------------------------------------------------------------------- trust

/// Whether [signer_der] leads, through the certificates in the message ([others]), to a certificate authority
/// this system trusts (OpenSSL's default verify paths, /etc/ssl/certs): valid now, for S/MIME signing. No
/// revocation checks, never the network.
pub fn trusted(signer_der: &[u8], others: &[Vec<u8>]) -> bool {
    match system_store() {
        Some(store) => trusted_with(store, signer_der, others),
        None => false,
    }
}

/// The system's trusted certificate authorities, read once.
fn system_store() -> Option<&'static X509Store> {
    static STORE: OnceLock<Option<X509Store>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let mut b = store_builder()?;
            let _ = b.set_default_paths();
            if let Ok(l) = b.add_lookup(X509Lookup::hash_dir()) {
                let _ = l.add_dir("/etc/ssl/certs", openssl::ssl::SslFiletype::PEM);
            }
            let _ = openssl::error::ErrorStack::get();
            Some(b.build())
        })
        .as_ref()
}

/// An empty trust store set up as [`trusted`] uses it (S/MIME signing purpose).
fn store_builder() -> Option<X509StoreBuilder> {
    let mut b = X509StoreBuilder::new().ok()?;
    b.set_purpose(X509PurposeId::SMIME_SIGN).ok()?;
    Some(b)
}

/// [`trusted`] with the certificate authorities in [store].
fn trusted_with(store: &X509StoreRef, signer_der: &[u8], others: &[Vec<u8>]) -> bool {
    let r = (|| -> Option<bool> {
        let leaf = X509::from_der(signer_der).ok()?;
        let mut chain = Stack::<X509>::new().ok()?;
        for o in others.iter().take(16) {
            if let Ok(c) = X509::from_der(o) {
                chain.push(c).ok()?;
            }
        }
        let mut ctx = X509StoreContext::new().ok()?;
        ctx.init(store, &leaf, &chain, |c| c.verify_cert()).ok()
    })()
    .unwrap_or(false);
    let _ = openssl::error::ErrorStack::get();
    r
}

// ---------------------------------------------------------------------------------------------- times

/// UTCTime or GeneralizedTime, epoch milliseconds.
fn parse_time(t: &Tlv) -> Option<i64> {
    let s = std::str::from_utf8(t.content).ok()?;
    let (year, rest) = match t.tag_byte() {
        0x17 => {
            let yy: i64 = s.get(0..2)?.parse().ok()?;
            (if yy < 50 { 2000 + yy } else { 1900 + yy }, s.get(2..)?)
        }
        0x18 => (s.get(0..4)?.parse().ok()?, s.get(4..)?),
        _ => return None,
    };
    let num = |r: &str, i: usize| -> Option<i64> {
        let d = r.get(i..i + 2)?;
        if !d.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        d.parse().ok()
    };
    let (month, day, hour, minute) = (num(rest, 0)?, num(rest, 2)?, num(rest, 4)?, num(rest, 6)?);
    let mut i = 8;
    let mut second = 0;
    if let Some(sec) = num(rest, 8) {
        second = sec;
        i = 10;
    }
    let mut millis = 0i64;
    if rest.as_bytes().get(i) == Some(&b'.') || rest.as_bytes().get(i) == Some(&b',') {
        i += 1;
        let frac: String = rest[i..].chars().take_while(char::is_ascii_digit).collect();
        i += frac.len();
        let mut f = frac.chars().take(3).collect::<String>();
        while f.len() < 3 {
            f.push('0');
        }
        millis = f.parse().unwrap_or(0);
    }
    let offset_min = match rest.as_bytes().get(i) {
        Some(b'Z') | None => 0,
        Some(&c @ (b'+' | b'-')) => {
            let h = num(rest, i + 1)?;
            let m = num(rest, i + 3)?;
            let o = h * 60 + m;
            if c == b'+' { o } else { -o }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86400 + hour * 3600 + minute * 60 + second - offset_min * 60;
    Some(secs * 1000 + millis)
}

/// Epoch seconds as UTCTime (to 2049) or GeneralizedTime (from 2050), as RFC 5652 says for signingTime.
fn encode_time(secs: i64) -> Vec<u8> {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss) = (rem / 3600, rem % 3600 / 60, rem % 60);
    if (1950..2050).contains(&y) {
        tlv(0x17, format!("{:02}{m:02}{d:02}{hh:02}{mm:02}{ss:02}Z", y % 100).as_bytes())
    } else {
        tlv(0x18, format!("{y:04}{m:02}{d:02}{hh:02}{mm:02}{ss:02}Z").as_bytes())
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------------------------------- DER/BER

/// One BER element. For an indefinite-length element, [content] is everything between the header and the
/// end-of-contents octets.
#[derive(Clone, Copy, Debug)]
struct Tlv<'a> {
    /// The first identifier octet (class, constructed bit, and the tag number when it's below 31).
    first: u8,
    /// The tag number.
    number: u32,
    content: &'a [u8],
    /// The whole element, header included.
    raw: &'a [u8],
}

impl<'a> Tlv<'a> {
    /// Reads one element from the start of [input]: it and what follows it.
    fn read(input: &'a [u8], depth: usize) -> Option<(Tlv<'a>, &'a [u8])> {
        if depth > MAX_DEPTH {
            return None;
        }
        let first = *input.first()?;
        let mut i = 1;
        let mut number = (first & 0x1F) as u32;
        if number == 0x1F {
            number = 0;
            loop {
                let b = *input.get(i)?;
                i += 1;
                if number > (u32::MAX >> 7) {
                    return None;
                }
                number = (number << 7) | (b & 0x7F) as u32;
                if b & 0x80 == 0 {
                    break;
                }
            }
        }
        let l = *input.get(i)?;
        i += 1;
        if l == 0x80 {
            // Indefinite length: constructed only; children up to the end-of-contents octets.
            if first & 0x20 == 0 {
                return None;
            }
            let start = i;
            let mut rest = input.get(i..)?;
            loop {
                if rest.len() >= 2 && rest[0] == 0 && rest[1] == 0 {
                    let end = input.len() - rest.len();
                    let content = input.get(start..end)?;
                    let raw = input.get(..end + 2)?;
                    let tail = input.get(end + 2..)?;
                    return Some((Tlv { first, number, content, raw }, tail));
                }
                let (_, r) = Tlv::read(rest, depth + 1)?;
                rest = r;
            }
        }
        let len = if l & 0x80 == 0 {
            l as usize
        } else {
            let n = (l & 0x7F) as usize;
            if n == 0 || n > 4 {
                return None;
            }
            let mut len = 0usize;
            for k in 0..n {
                len = (len << 8) | *input.get(i + k)? as usize;
            }
            i += n;
            len
        };
        let end = i.checked_add(len)?;
        let content = input.get(i..end)?;
        Some((Tlv { first, number, content, raw: input.get(..end)? }, input.get(end..)?))
    }

    fn class(&self) -> u8 {
        self.first & 0xC0
    }

    fn constructed(&self) -> bool {
        self.first & 0x20 != 0
    }

    fn tag_byte(&self) -> u8 {
        self.first
    }

    /// Whether this is the low-numbered tag whose identifier octet is [b].
    fn is(&self, b: u8) -> bool {
        self.first == b && b & 0x1F != 0x1F
    }

    /// The children of a constructed element.
    fn seq(&self) -> Option<Children<'a>> {
        if !self.constructed() {
            return None;
        }
        Some(Children { rest: self.content })
    }
}

/// The children of a constructed element, one by one; stops (None) at the end or at anything unreadable.
struct Children<'a> {
    rest: &'a [u8],
}

impl<'a> Children<'a> {
    fn next(&mut self) -> Option<Tlv<'a>> {
        if self.rest.is_empty() {
            return None;
        }
        let (t, r) = Tlv::read(self.rest, 1)?;
        self.rest = r;
        Some(t)
    }
}

/// The bytes of an OCTET STRING (or an implicitly tagged one), joining the pieces of a constructed one.
fn octets(t: &Tlv, depth: usize) -> Option<Vec<u8>> {
    if depth > MAX_DEPTH {
        return None;
    }
    if !t.constructed() {
        return Some(t.content.to_vec());
    }
    let mut out = Vec::new();
    let mut s = t.seq()?;
    let mut rest_len = s.rest.len();
    while let Some(c) = s.next() {
        out.extend(octets(&c, depth + 1)?);
        rest_len = s.rest.len();
    }
    if rest_len != 0 {
        return None;
    }
    Some(out)
}

fn small_int(t: &Tlv) -> Option<i32> {
    if !t.is(0x02) || t.content.is_empty() || t.content.len() > 3 {
        return None;
    }
    let mut v: i32 = if t.content[0] & 0x80 != 0 { -1 } else { 0 };
    for &b in t.content {
        v = (v << 8) | b as i32;
    }
    (v >= 0).then_some(v)
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(content.len() + 6);
    v.push(tag);
    let n = content.len();
    if n < 0x80 {
        v.push(n as u8);
    } else {
        let bytes = (n as u64).to_be_bytes();
        let skip = bytes.iter().take_while(|&&b| b == 0).count();
        v.push(0x80 | (8 - skip) as u8);
        v.extend_from_slice(&bytes[skip..]);
    }
    v.extend_from_slice(content);
    v
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

/// A DER SET OF: the elements sorted by their encodings.
fn set(parts: &[&[u8]]) -> Vec<u8> {
    let mut p = parts.to_vec();
    p.sort();
    tlv(0x31, &p.concat())
}

/// An OID's content bytes from its dotted form.
fn oid_bytes(dotted: &str) -> Vec<u8> {
    let arcs: Vec<u64> = dotted.split('.').filter_map(|a| a.parse().ok()).collect();
    let mut out = Vec::new();
    if arcs.len() < 2 {
        return out;
    }
    let mut push = |mut v: u64| {
        let mut tmp = vec![(v & 0x7F) as u8];
        v >>= 7;
        while v > 0 {
            tmp.push(0x80 | (v & 0x7F) as u8);
            v >>= 7;
        }
        tmp.reverse();
        out.extend(tmp);
    };
    push(arcs[0] * 40 + arcs[1]);
    for &a in &arcs[2..] {
        push(a);
    }
    out
}

fn oid_tlv(dotted: &str) -> Vec<u8> {
    tlv(0x06, &oid_bytes(dotted))
}

fn oid_is(content: &[u8], dotted: &str) -> bool {
    content == oid_bytes(dotted).as_slice()
}

fn oid_to_string(content: &[u8]) -> Option<String> {
    let mut arcs: Vec<u64> = Vec::new();
    let mut v: u64 = 0;
    for &b in content {
        if v > (u64::MAX >> 7) {
            return None;
        }
        v = (v << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            if arcs.is_empty() {
                let first = (v / 40).min(2);
                arcs.push(first);
                arcs.push(v - first * 40);
            } else {
                arcs.push(v);
            }
            v = 0;
        }
    }
    if arcs.is_empty() {
        return None;
    }
    Some(arcs.iter().map(u64::to_string).collect::<Vec<_>>().join("."))
}

#[cfg(test)]
#[path = "smime_engine_tests.rs"]
pub mod tests;
