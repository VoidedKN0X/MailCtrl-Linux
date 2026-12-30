//! Tests for the OpenPGP engine, ported from the Android app's PgpEngineTest, ArmorImportTest and
//! AutocryptWkdTest, plus interoperability with GnuPG (when /usr/bin/gpg is there).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;


use crate::crypto::pgp_engine::*;

const PASS: &str = "correct horse battery";

fn alice() -> &'static Key {
    static K: OnceLock<Key> = OnceLock::new();
    K.get_or_init(|| generate("Alice", "alice@example.org", PASS, KeyType::Curve25519, 0).unwrap())
}

fn bob() -> &'static Key {
    static K: OnceLock<Key> = OnceLock::new();
    K.get_or_init(|| generate("Bob", "bob@example.net", "bobs secret", KeyType::Curve25519, 0).unwrap())
}

fn one() -> &'static Key {
    static K: OnceLock<Key> = OnceLock::new();
    K.get_or_init(|| generate("One", "one@example.org", "", KeyType::Curve25519, 0).unwrap())
}

fn two() -> &'static Key {
    static K: OnceLock<Key> = OnceLock::new();
    K.get_or_init(|| generate("Two", "two@example.org", "", KeyType::Curve25519, 0).unwrap())
}

/// A lookup over these keys (public halves), by the key ID of the primary key or any subkey.
fn lookup(keys: Vec<Key>) -> impl Fn(u64) -> Option<Key> {
    move |id| keys.iter().find(|k| k.has_key_id(id)).map(public_of)
}

fn none(_: u64) -> Option<Key> {
    None
}

// ---------------------------------------------------------------------- engine

#[test]
fn shareable_between_threads() {
    fn check<T: Clone + Send + Sync>() {}
    check::<Key>();
    check::<UnlockedKey>();
}

#[test]
fn generated_key_describes_itself() {
    let i = info(alice());
    assert_eq!(40, i.fingerprint.len());
    assert_eq!(vec!["Alice <alice@example.org>".to_string()], i.user_ids);
    assert_eq!(vec!["alice@example.org".to_string()], i.emails());
    assert_eq!("Alice <alice@example.org>", i.primary_user_id());
    assert!(i.secret);
    assert!(i.protected);
    assert!(i.can_encrypt);
    assert!(i.can_sign);
    assert!(!i.revoked);
    assert_eq!(None, i.expires);
    assert!(!i.expired(i64::MAX));
    assert_eq!("Ed25519", i.algorithm);
    assert_eq!(i.key_id, u64::from_str_radix(&i.fingerprint[24..], 16).unwrap());
    assert!((i.created - std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64).abs() < 600_000);
    // The public half carries no secret.
    let p = info(&public_of(alice()));
    assert!(!p.secret);
    assert!(!p.protected);
    assert_eq!(i.fingerprint, p.fingerprint);
    assert!(alice().is_secret());
    assert!(!public_of(alice()).is_secret());
    assert_eq!(i.fingerprint, alice().fingerprint());
}

#[test]
fn expiry_is_shown() {
    let two_years: u64 = 2 * 365 * 24 * 3600;
    let k = generate("", "exp@example.org", "", KeyType::Curve25519, two_years).unwrap();
    let i = info(&k);
    assert_eq!(Some(i.created + two_years as i64 * 1000), i.expires);
    assert_eq!(vec!["<exp@example.org>".to_string()], i.user_ids);
    assert!(!i.protected);
    assert!(!i.expired(i.created));
    assert!(i.expired(i.created + two_years as i64 * 1000));
    assert!(encryption_key_usable(&k));
}

#[test]
fn expired_key_is_not_used() {
    let k = generate("Short", "short@example.org", "", KeyType::Curve25519, 1).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let i = info(&k);
    assert!(i.expired(i64::MAX / 2));
    assert!(!i.can_encrypt && !i.can_sign);
    assert!(!encryption_key_usable(&k));
    assert_eq!(Err(PgpFailure::NoEncryptionKey), encrypt(b"x", &[k.clone()], None).map(|_| ()));
    let u = unlock(&k, "").unwrap();
    assert_eq!(Err(PgpFailure::NoSigningKey), sign_detached(b"x", &u).map(|_| ()));
}

#[test]
fn encrypt_and_decrypt_round_trip() {
    let data = "Hello Bob, this is secret. Ünïcödé ✓".as_bytes();
    let armored = encrypt(data, &[bob().clone(), public_of(alice())], None).unwrap();
    let text = String::from_utf8(armored.clone()).unwrap();
    assert!(text.starts_with("-----BEGIN PGP MESSAGE-----"));
    assert!(!text.contains("Version:"), "no version header");
    // Bob can read it, and so can Alice (encrypt-to-self).
    let for_bob = decrypt(&armored, &[unlock(bob(), "bobs secret").unwrap()], &none).unwrap();
    assert_eq!(data, &for_bob.data[..]);
    assert!(for_bob.signature.is_none());
    let for_alice = decrypt(&armored, &[unlock(alice(), PASS).unwrap()], &none).unwrap();
    assert_eq!(data, &for_alice.data[..]);
    let ids = recipients(&armored);
    assert_eq!(2, ids.len());
    assert!(ids.iter().all(|id| bob().has_key_id(*id) || alice().has_key_id(*id)));
    // Binary works too.
    assert_eq!(ids, recipients(&crate::crypto::pgp_engine::internal::binary(&armored)));
    assert!(recipients(b"hello").is_empty());
}

#[test]
fn signed_and_encrypted_verifies() {
    let data = b"Signed and sealed";
    let armored = encrypt(data, &[public_of(bob())], Some(&unlock(alice(), PASS).unwrap())).unwrap();
    let bob_key = unlock(bob(), "bobs secret").unwrap();
    let known = decrypt(&armored, &[bob_key.clone()], &lookup(vec![alice().clone()])).unwrap();
    assert_eq!(data, &known.data[..]);
    let sig = known.signature.unwrap();
    assert_eq!(SigStatus::Valid, sig.status);
    assert_eq!(Some(info(alice()).fingerprint), sig.signer_fingerprint);
    assert_eq!(vec!["alice@example.org".to_string()], sig.signer_emails());
    assert!(!sig.key_problem);
    assert!(sig.created.is_some());
    // Without Alice's public key the signature can't be checked.
    let unknown = decrypt(&armored, &[bob_key], &none).unwrap();
    assert_eq!(SigStatus::UnknownKey, unknown.signature.unwrap().status);
}

#[test]
fn not_for_me() {
    let armored = encrypt(b"x", &[public_of(bob())], None).unwrap();
    let r = decrypt(&armored, &[unlock(alice(), PASS).unwrap()], &none);
    assert_eq!(Some(PgpFailure::NoSecretKey), r.err());
    assert_eq!(Some(PgpFailure::NoSecretKey), decrypt(&armored, &[], &none).err());
}

#[test]
fn tampered_message_is_refused() {
    let data: Vec<u8> = (0..4000).map(|i| (i % 251) as u8).collect();
    let armored = encrypt(&data, &[public_of(bob())], None).unwrap();
    let mut bin = crate::crypto::pgp_engine::internal::binary(&armored);
    // Flip a byte well inside the encrypted data (past the session key packet).
    let n = bin.len() - 40;
    bin[n] ^= 0x01;
    let r = decrypt(&bin, &[unlock(bob(), "bobs secret").unwrap()], &none);
    assert!(matches!(r.err(), Some(PgpFailure::Broken) | Some(PgpFailure::TooBig)));
}

#[test]
fn message_without_integrity_check_is_refused() {
    let sed = crate::crypto::pgp_engine::internal::sed_message(bob(), b"EFAIL bait");
    assert_eq!(vec![info(bob()).key_id].len(), recipients(&sed).len());
    let r = decrypt(&sed, &[unlock(bob(), "bobs secret").unwrap()], &none);
    assert_eq!(Some(PgpFailure::NotProtected), r.err());
    // Not for Alice: that's said first.
    let r = decrypt(&sed, &[unlock(alice(), PASS).unwrap()], &none);
    assert_eq!(Some(PgpFailure::NoSecretKey), r.err());
}

#[test]
fn wrong_passphrase_is_refused() {
    assert_eq!(Some(PgpFailure::WrongPassphrase), unlock(alice(), "wrong").err());
    assert_eq!(Some(PgpFailure::WrongPassphrase), unlock(alice(), "").err());
    assert_eq!(Some(PgpFailure::WrongPassphrase), unlock(alice(), "Correct horse battery").err());
    assert!(unlock(alice(), PASS).is_ok());
    assert!(needs_passphrase(alice()));
    assert!(!needs_passphrase(&public_of(alice())));
    assert_eq!(Some(PgpFailure::NoSecretKey), unlock(&public_of(alice()), PASS).err());
}

#[test]
fn unprotected_key_opens_without_passphrase() {
    assert!(!needs_passphrase(one()));
    let k = unlock(one(), "").unwrap();
    assert_eq!(info(one()).fingerprint, k.fingerprint);
}

#[test]
fn detached_signature() {
    let data = b"Content-Type: text/plain\r\n\r\nHi\r\n";
    let sig = sign_detached(data, &unlock(alice(), PASS).unwrap()).unwrap();
    assert!(String::from_utf8_lossy(&sig).starts_with("-----BEGIN PGP SIGNATURE-----"));
    let ok = verify_detached(data, &sig, &lookup(vec![alice().clone()]));
    assert_eq!(SigStatus::Valid, ok.status);
    assert_eq!(info(alice()).key_id, ok.key_id);
    assert!(!ok.key_problem);
    let mut changed = data.to_vec();
    let n = changed.len() - 3;
    changed[n] = b'X';
    assert_eq!(SigStatus::Bad, verify_detached(&changed, &sig, &lookup(vec![alice().clone()])).status);
    let unknown = verify_detached(data, &sig, &lookup(vec![bob().clone()]));
    assert_eq!(SigStatus::UnknownKey, unknown.status);
    assert!(key_id_text(unknown.key_id).starts_with("0x"));
    assert_eq!(18, key_id_text(unknown.key_id).len());
    // Broken input never fails, it's just bad.
    let broken = verify_detached(data, b"garbage", &lookup(vec![alice().clone()]));
    assert_eq!((SigStatus::Bad, 0), (broken.status, broken.key_id));
    // A lookup that returns the wrong key: the math can't match.
    let wrong = verify_detached(data, &sig, &|_| Some(public_of(bob())));
    assert_eq!(SigStatus::Bad, wrong.status);
}

#[test]
fn cleartext_parsing() {
    let text = "Some text before\n-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nHello,\n- - a dash line\ntrailing   \n\nBye\n-----BEGIN PGP SIGNATURE-----\n\nAAAA\n-----END PGP SIGNATURE-----\nafter\n";
    let c = parse_cleartext(text).unwrap();
    assert_eq!(b"Hello,\r\n- a dash line\r\ntrailing\r\n\r\nBye".to_vec(), c.signed);
    let all = c.around.as_deref().unwrap();
    assert!(all.starts_with("Some text before\nHello,\n- a dash line") && all.ends_with("Bye\nafter"));
    // What wasn't signed is told apart from what was.
    assert!(c.shown.starts_with("Hello,\n- a dash line") && c.shown.ends_with("Bye"), "{}", c.shown);
    assert!(!c.shown.contains("BEGIN PGP"));
    assert!(String::from_utf8(c.signature).unwrap().starts_with("-----BEGIN PGP SIGNATURE-----"));
    assert!(parse_cleartext("no armor here").is_none());
    // A bad signature block never panics.
    assert_eq!(SigStatus::Bad, verify_cleartext(&parse_cleartext(text).unwrap(), &none).status);
}

#[test]
fn rsa_key_round_trip() {
    // RSA-4096 generation takes a while (seconds with optimised dependencies).
    let rsa = generate("Old School", "rsa@example.org", GPG_PASS, KeyType::Rsa4096, 0).unwrap();
    let i = info(&rsa);
    assert_eq!("RSA 4096", i.algorithm);
    assert!(i.can_encrypt && i.can_sign);
    let unlocked = unlock(&rsa, GPG_PASS).unwrap();
    let data = b"RSA works";
    let msg = encrypt(data, &[public_of(&rsa)], Some(&unlocked)).unwrap();
    let out = decrypt(&msg, &[unlocked.clone()], &lookup(vec![rsa.clone()])).unwrap();
    assert_eq!(data, &out.data[..]);
    assert_eq!(SigStatus::Valid, out.signature.unwrap().status);
    let sig = sign_detached(data, &unlocked).unwrap();
    assert_eq!(SigStatus::Valid, verify_detached(data, &sig, &lookup(vec![rsa.clone()])).status);
    assert_eq!(SigStatus::Bad, verify_detached(b"RSA work", &sig, &lookup(vec![rsa.clone()])).status);
    assert_eq!(Some(PgpFailure::WrongPassphrase), unlock(&rsa, "nope").err());
    // GnuPG reads it too. (Not with the larger prime first, as rPGP writes half of all keys: "Bad secret key" from newer versions.
    // MailCtrl gives no secret key away; if it ever does, the primes have to be put in order first.)
    let SecretParams::Plain(pgp::types::PlainSecretParams::RSA(sub)) = unlocked.key.secret_subkeys[0].key.secret_params() else { panic!("not RSA") };
    let (_, p, q, _) = sub.to_bytes().unwrap();
    if let Some(g) = Gpg::new("rsa-ours").filter(|_| p < q) {
        g.import(&rsa.to_bytes());
        let (out, status) = g.run(&["--decrypt"], &msg);
        assert_eq!(data.to_vec(), out, "{status}");
        assert!(status.contains("GOODSIG"), "{status}");
    }
}

#[test]
fn exported_key_reads_back() {
    let armored = armor_public(alice());
    assert!(armored.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
    assert!(!armored.contains("Version:"));
    let back = read_keys(armored.as_bytes()).unwrap();
    assert_eq!(1, back.len());
    assert!(!back[0].is_secret());
    assert_eq!(info(alice()).fingerprint, info(&back[0]).fingerprint);
    let secret = read_keys(&alice().to_bytes()).unwrap();
    assert_eq!(1, secret.len());
    assert!(secret[0].is_secret());
    assert!(unlock(&secret[0], PASS).is_ok());
    let again = Key::from_bytes(&alice().to_bytes()).unwrap();
    assert_eq!(alice().fingerprint(), again.fingerprint());
    assert_eq!(Some(PgpFailure::NotPgp), Key::from_bytes(b"nope").err());
    assert_eq!(public_bytes(alice()), public_of(alice()).to_bytes());
    assert_eq!(Some(PgpFailure::TooBig), read_keys(&vec![0u8; MAX_KEY_BYTES + 1]).err());
}

#[test]
fn merge_keeps_key() {
    let p = public_of(bob());
    let merged = merge(&p, &p);
    assert_eq!(info(&p).fingerprint, info(&merged).fingerprint);
    assert_eq!(p.to_bytes(), merged.to_bytes());
    // Different keys: the new one wins.
    assert_eq!(info(alice()).fingerprint, info(&merge(&p, &public_of(alice()))).fingerprint);
    // A secret key stays secret when merged with its public half.
    let m = merge(alice(), &public_of(alice()));
    assert!(m.is_secret());
    assert!(unlock(&m, PASS).is_ok());
}

#[test]
fn email_of_user_ids() {
    assert_eq!(Some("a@b.org".to_string()), email_of("Name <A@b.org>"));
    assert_eq!(Some("a@b.org".to_string()), email_of("a@b.org"));
    assert_eq!(None, email_of("Just a name"));
    assert_eq!(Some("x@y.z".to_string()), email_of("Weird <name> <x@y.z>"));
    assert_eq!(Some("x@y.z".to_string()), email_of("<a<x@y.z>"));
    assert_eq!(None, email_of("<@b>"));
    assert_eq!("1234 5678 9ABC", pretty("123456789ABC"));
    assert_eq!("0x1234ABCD5678EF90", key_id_text(0x1234ABCD5678EF90));
}

#[test]
fn not_pgp_data() {
    let r = decrypt(b"hello", &[], &none);
    assert!(matches!(r.err(), Some(PgpFailure::NotPgp) | Some(PgpFailure::Broken)));
    // Base64 of random bytes isn't a key either.
    let b64 = base64::engine::general_purpose::STANDARD.encode([7u8; 64]);
    assert!(read_keys(b64.as_bytes()).unwrap().is_empty());
    // Signed-only isn't encrypted.
    let sig = sign_detached(b"x", &unlock(one(), "").unwrap()).unwrap();
    assert!(decrypt(&sig, &[], &none).is_err());
}

// ---------------------------------------------------------------------- armor import

/// Armor written by hand, so headers and checksum can be left out or added.
fn armor(data: &[u8], headers: &[&str], crc: bool, typ: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(data);
    let mut s = format!("-----BEGIN PGP {typ}-----\n");
    for h in headers {
        s.push_str(h);
        s.push('\n');
    }
    s.push('\n');
    for c in b64.as_bytes().chunks(64) {
        s.push_str(std::str::from_utf8(c).unwrap());
        s.push('\n');
    }
    if crc {
        s.push('=');
        s.push_str(&crc24(data));
        s.push('\n');
    }
    s.push_str(&format!("-----END PGP {typ}-----\n"));
    s
}

fn crc24(data: &[u8]) -> String {
    let mut crc: u32 = 0xB704CE;
    for &b in data {
        crc ^= (b as u32) << 16;
        for _ in 0..8 {
            crc <<= 1;
            if crc & 0x1000000 != 0 {
                crc ^= 0x1864CFB;
            }
        }
    }
    crc &= 0xFFFFFF;
    base64::engine::general_purpose::STANDARD.encode([(crc >> 16) as u8, (crc >> 8) as u8, crc as u8])
}

fn pub_one() -> Vec<u8> {
    public_bytes(one())
}
fn pub_two() -> Vec<u8> {
    public_bytes(two())
}
fn fp_one() -> String {
    info(one()).fingerprint
}
fn fp_two() -> String {
    info(two()).fingerprint
}
fn fps(text: &str) -> Vec<String> {
    read_keys(text.as_bytes()).unwrap().iter().map(|k| info(k).fingerprint).collect()
}
fn pk_armor(data: &[u8]) -> String {
    armor(data, &[], true, "PUBLIC KEY BLOCK")
}

#[test]
fn armor_with_headers() {
    assert_eq!(vec![fp_one()], fps(&armor(&pub_one(), &["Version: GnuPG v2", "Comment: https://example.org/key"], true, "PUBLIC KEY BLOCK")));
}

#[test]
fn armor_crlf_line_ends() {
    assert_eq!(vec![fp_one()], fps(&pk_armor(&pub_one()).replace('\n', "\r\n")));
}

#[test]
fn armor_text_around_the_block() {
    let mail = format!("Hi! Here is my key:\n\n{}\nThanks,\nOne\n", pk_armor(&pub_one()));
    assert_eq!(vec![fp_one()], fps(&mail));
}

#[test]
fn armor_no_headers_and_no_blank_line() {
    let text = pk_armor(&pub_one()).replace("-----\n\n", "-----\n");
    assert_eq!(vec![fp_one()], fps(&text));
}

#[test]
fn armor_without_checksum() {
    assert_eq!(vec![fp_one()], fps(&armor(&pub_one(), &[], false, "PUBLIC KEY BLOCK")));
}

#[test]
fn armor_indented_lines() {
    let text: Vec<String> = pk_armor(&pub_one()).lines().map(|l| format!("    {l}")).collect();
    assert_eq!(vec![fp_one()], fps(&text.join("\n")));
}

#[test]
fn armor_trailing_spaces() {
    let text: Vec<String> = pk_armor(&pub_one()).lines().map(|l| format!("{l}  \t")).collect();
    assert_eq!(vec![fp_one()], fps(&text.join("\n")));
}

#[test]
fn armor_two_blocks_in_one_file() {
    assert_eq!(vec![fp_one(), fp_two()], fps(&format!("{}\n{}", pk_armor(&pub_one()), pk_armor(&pub_two()))));
}

#[test]
fn armor_two_keys_in_one_block() {
    let both = [pub_one(), pub_two()].concat();
    assert_eq!(vec![fp_one(), fp_two()], fps(&pk_armor(&both)));
}

#[test]
fn binary_keys() {
    let keys = read_keys(&[pub_one(), pub_two()].concat()).unwrap();
    assert_eq!(vec![fp_one(), fp_two()], keys.iter().map(|k| info(k).fingerprint).collect::<Vec<_>>());
    assert!(keys.iter().all(|k| !k.is_secret()));
}

#[test]
fn secret_key_block() {
    let keys = read_keys(armor(&one().to_bytes(), &[], true, "PRIVATE KEY BLOCK").as_bytes()).unwrap();
    assert_eq!(1, keys.len());
    assert!(keys[0].is_secret());
}

#[test]
fn quoted_block_is_ignored() {
    let quoted: Vec<String> = pk_armor(&pub_one()).lines().map(|l| format!("> {l}")).collect();
    assert!(fps(&quoted.join("\n")).is_empty());
}

#[test]
fn missing_end_line() {
    let a = pk_armor(&pub_one());
    let text = &a[..a.find("-----END").unwrap()];
    assert!(fps(text).is_empty());
}

#[test]
fn garbage() {
    assert!(fps("-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nnot base64 at all !!!\n-----END PGP PUBLIC KEY BLOCK-----\n").is_empty());
    let junk: Vec<u8> = (0..300).map(|i| (i * 7) as u8).collect();
    assert!(read_keys(&junk).unwrap().is_empty());
    assert!(fps("").is_empty());
}

#[test]
fn damaged_second_key_keeps_first() {
    let two = pub_two();
    let broken = [pub_one(), two[..two.len() / 2].to_vec()].concat();
    let keys = read_keys(pk_armor(&broken).as_bytes()).unwrap();
    assert_eq!(fp_one(), info(&keys[0]).fingerprint);
}

#[test]
fn message_blocks_arent_keys() {
    let msg = encrypt(b"x", &[one().clone()], None).unwrap();
    assert!(read_keys(&msg).unwrap().is_empty());
}

// ---------------------------------------------------------------------- Autocrypt and WKD

#[test]
fn autocrypt_round_trip() {
    let key = public_bytes(one());
    let header = autocrypt_build("me@example.org", &key);
    assert!(header.starts_with("addr=me@example.org; keydata="));
    // Folded: no line longer than 78 characters.
    assert!(header.split("\r\n").all(|l| l.len() <= 78));
    let parsed = autocrypt_parse(&header).unwrap();
    assert_eq!("me@example.org", parsed.addr);
    assert!(!parsed.prefer_encrypt);
    assert_eq!(key, parsed.key_data);
    assert_eq!(1, read_keys(&parsed.key_data).unwrap().len());
}

#[test]
fn autocrypt_attributes() {
    let h = autocrypt_parse("addr=Someone@Example.org; prefer-encrypt=mutual; _ignored=1; keydata=AAEC AwQ=").unwrap();
    assert_eq!("someone@example.org", h.addr);
    assert!(h.prefer_encrypt);
    assert_eq!(vec![0u8, 1, 2, 3, 4], h.key_data);
    // An unknown attribute without "_" makes the header invalid (Autocrypt level 1).
    assert!(autocrypt_parse("addr=a@b.c; critical=1; keydata=AAEC").is_none());
    assert!(autocrypt_parse("keydata=AAEC").is_none());
    assert!(autocrypt_parse("addr=a@b.c").is_none());
    assert!(autocrypt_parse("addr=a@b.c; keydata=!!!").is_none());
}

#[test]
fn wkd_hash_matches_the_specification() {
    // The example from the Web Key Directory draft.
    assert_eq!("iy9q119eutrkn8s1mk4r39qejnbu3n5q", crate::crypto::pgp_engine::internal::wkd_hash("Joe.Doe"));
    let urls = wkd_urls("Joe.Doe@Example.ORG").unwrap();
    assert_eq!(
        "https://openpgpkey.example.org/.well-known/openpgpkey/example.org/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe",
        urls[0]
    );
    assert_eq!("https://example.org/.well-known/openpgpkey/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe", urls[1]);
    assert_eq!("example.org", wkd_domain("Joe.Doe@Example.ORG"));
}

#[test]
fn wkd_refuses_odd_domains() {
    for bad in ["nobody", "a@", "a@exa mple.org", "a@exa/mple.org", "a@.org", "a@x..org"] {
        assert!(wkd_urls(bad).is_none(), "{bad}");
    }
    // The local part is escaped in the query.
    assert!(wkd_urls("a b+c@example.org").unwrap()[1].ends_with("?l=a%20b%2Bc"));
}

#[test]
fn zbase32() {
    use crate::crypto::pgp_engine::internal::zbase32;
    assert_eq!("", zbase32(&[]));
    assert_eq!("yy", zbase32(&[0]));
    assert_eq!("6y", zbase32(&[0xF0]));
}

// ---------------------------------------------------------------------- GnuPG

/// A throwaway GnuPG home in a temporary directory (never ~/.gnupg). None when gpg isn't installed.
struct Gpg {
    home: PathBuf,
}

const GPG: &str = "/usr/bin/gpg";
const GPG_PASS: &str = "gpg pass";

impl Gpg {
    fn new(name: &str) -> Option<Gpg> {
        if !Path::new(GPG).exists() {
            eprintln!("gpg not installed: interop test skipped");
            return None;
        }
        let home = std::env::temp_dir().join(format!("mailctrl-pgp-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Some(Gpg { home })
    }

    /// Runs gpg with `stdin`; returns stdout and the status lines.
    fn run(&self, args: &[&str], stdin: &[u8]) -> (Vec<u8>, String) {
        let status = self.home.join("status");
        let mut cmd = Command::new(GPG);
        cmd.env("GNUPGHOME", &self.home)
            .args(["--batch", "--yes", "--no-tty", "--pinentry-mode", "loopback", "--passphrase", GPG_PASS])
            .arg("--status-file")
            .arg(&status)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        {
            use std::io::Write;
            let mut si = child.stdin.take().unwrap();
            si.write_all(stdin).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let st = std::fs::read_to_string(&status).unwrap_or_default();
        if !out.status.success() {
            eprintln!("gpg {args:?} failed: {}\n{st}", String::from_utf8_lossy(&out.stderr));
        }
        (out.stdout, st)
    }

    fn import(&self, key: &[u8]) {
        let (_, st) = self.run(&["--import"], key);
        assert!(st.contains("IMPORT_OK"), "{st}");
        // Trust it, so verification reports are plain.
        let (fpr, _) = self.run(&["--with-colons", "--list-keys"], b"");
        for line in String::from_utf8_lossy(&fpr).lines().filter(|l| l.starts_with("fpr:")) {
            let fp = line.split(':').nth(9).unwrap();
            self.run(&["--import-ownertrust"], format!("{fp}:6:\n").as_bytes());
        }
    }

    fn file(&self, name: &str, data: &[u8]) -> String {
        let p = self.home.join(name);
        std::fs::write(&p, data).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn gen_key(&self, uid: &str, algo: &str) -> Vec<Key> {
        let (_, st) = self.run(&["--quick-gen-key", uid, algo, "default", "never"], b"");
        assert!(st.contains("KEY_CREATED"), "{st}");
        if algo.starts_with("rsa") {
            // An RSA primary key alone only signs: add the encryption subkey, as GnuPG's own default does.
            let fp = st.lines().find_map(|l| l.split("KEY_CREATED P ").nth(1)).unwrap().trim().to_string();
            let (_, st) = self.run(&["--quick-add-key", &fp, algo, "encr", "never"], b"");
            assert!(st.contains("KEY_CREATED S"), "{st}");
        }
        let (sec, _) = self.run(&["--armor", "--export-secret-keys", uid], b"");
        read_keys(&sec).unwrap()
    }
}

impl Drop for Gpg {
    fn drop(&mut self) {
        let _ = Command::new("gpgconf")
            .env("GNUPGHOME", &self.home)
            .args(["--kill", "all"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

#[test]
fn gpg_reads_ours() {
    let Some(g) = Gpg::new("reads-ours") else { return };
    let me = generate("Test User", "test@example.org", GPG_PASS, KeyType::Curve25519, 0).unwrap();
    g.import(&me.to_bytes());
    let u = unlock(&me, GPG_PASS).unwrap();

    // Encrypted and signed: gpg decrypts and checks the signature.
    let data = "Grüße from MailCtrl\r\n".as_bytes();
    let msg = encrypt(data, &[public_of(&me)], Some(&u)).unwrap();
    let (out, st) = g.run(&["--decrypt"], &msg);
    assert_eq!(data.to_vec(), out);
    assert!(st.contains("GOODSIG") && st.contains("VALIDSIG"), "{st}");
    assert!(st.contains("DECRYPTION_OKAY"), "{st}");
    assert!(st.contains("DECRYPTION_INFO 2 9"), "MDC with AES-256: {st}"); // mdc_method 2, cipher 9 = AES256

    // Detached signature over CRLF data (a MIME part).
    let part = b"Content-Type: text/plain; charset=utf-8\r\n\r\nHello\r\n  trailing  \r\n";
    let sig = sign_detached(part, &u).unwrap();
    let sig_file = g.file("part.sig", &sig);
    let data_file = g.file("part", part);
    let (_, st) = g.run(&["--verify", &sig_file, &data_file], b"");
    assert!(st.contains("GOODSIG") && st.contains("VALIDSIG"), "{st}");
    // The signature names the issuer by fingerprint, and is SHA-256 (hash algorithm 8) over a binary document.
    assert!(st.contains(&format!("VALIDSIG {}", me.fingerprint())), "{st}");
    let validsig = st.lines().find(|l| l.contains("VALIDSIG")).unwrap();
    let f: Vec<&str> = validsig.split(' ').collect();
    assert_eq!("00", f[10], "signature class: {validsig}");
    assert_eq!("8", f[9], "hash algorithm: {validsig}");
    let (_, st) = g.run(&["--verify", &sig_file, "-"], b"changed");
    assert!(st.contains("BADSIG"), "{st}");
    let (pkts, _) = g.run(&["--list-packets"], &sig);
    assert!(String::from_utf8_lossy(&pkts).contains("issuer fpr"), "{}", String::from_utf8_lossy(&pkts));

    // The key itself: preferences and features as GnuPG sees them.
    let (listing, _) = g.run(&["--with-colons", "--list-keys", "test@example.org"], b"");
    let listing = String::from_utf8_lossy(&listing);
    assert!(listing.contains("pub:u:255:22:"), "{listing}"); // EdDSA, ultimately trusted
    assert!(listing.contains(":scSC:") || listing.contains(":scESC:"), "{listing}");
    assert!(listing.contains("sub:u:255:18:"), "{listing}"); // ECDH
    // The user ID line carries the preferences: AES-256/192/128, SHA-512/384/256/224, ZLIB/BZIP2/ZIP/none, MDC.
    let (pkts, _) = g.run(&["--list-packets"], &public_bytes(&me));
    let pkts = String::from_utf8_lossy(&pkts);
    for want in ["pref-sym-algos: 9 8 7", "pref-hash-algos: 10 9 8 11", "pref-zip-algos: 2 3 1 0", "features: 01", "primary user ID", "digest algo 10", "key expires after"] {
        assert_eq!(want != "key expires after", pkts.contains(want), "{want}: {pkts}");
    }

    // Key expiry as GnuPG sees it.
    let exp = generate("Exp User", "exp@example.org", "", KeyType::Curve25519, 86400).unwrap();
    g.import(&public_bytes(&exp));
    let (listing, _) = g.run(&["--with-colons", "--list-keys", "exp@example.org"], b"");
    let listing = String::from_utf8_lossy(&listing);
    let expected = (info(&exp).expires.unwrap() / 1000).to_string();
    for prefix in ["pub:", "sub:"] {
        let line = listing.lines().find(|l| l.starts_with(prefix)).unwrap();
        assert_eq!(expected, line.split(':').nth(6).unwrap(), "{line}");
    }

    // A protected secret key: gpg opens it with our passphrase (it signs with it).
    let (signed, st) = g.run(&["--sign", "--armor", "-u", "test@example.org"], b"by gpg with our key");
    assert!(st.contains("SIG_CREATED"), "{st}");
    let _ = signed;
}

fn check_gpg_key(g: &Gpg, keys: Vec<Key>, email: &str, algorithm: &str) {
    assert_eq!(1, keys.len());
    let theirs = keys[0].clone();
    assert!(theirs.is_secret());
    let i = info(&theirs);
    assert_eq!(algorithm, i.algorithm);
    assert!(i.can_encrypt && i.can_sign && i.protected, "{i:?}");
    assert_eq!(vec![email.to_string()], i.emails());
    assert_eq!(Some(PgpFailure::WrongPassphrase), unlock(&theirs, "wrong").err());
    let u = unlock(&theirs, GPG_PASS).unwrap();
    let certs = lookup(vec![theirs.clone()]);

    // gpg encrypts and signs; we decrypt and check.
    let (msg, _) = g.run(&["--encrypt", "--sign", "--armor", "-r", email, "-u", email], b"From GnuPG with love\n");
    assert_eq!(1, recipients(&msg).len());
    let d = decrypt(&msg, &[u.clone()], &certs).unwrap();
    assert_eq!(b"From GnuPG with love\n".to_vec(), d.data);
    let s = d.signature.unwrap();
    assert_eq!(SigStatus::Valid, s.status);
    assert!(!s.key_problem);
    assert_eq!(Some(i.fingerprint.clone()), s.signer_fingerprint);

    // gpg compresses with something else on request.
    for algo in ["zip", "zlib", "bzip2", "none"] {
        let (msg, _) = g.run(&["--encrypt", "--sign", "--compress-algo", algo, "-r", email, "-u", email], b"compressed");
        let d = decrypt(&msg, &[u.clone()], &certs).unwrap_or_else(|e| panic!("{algo}: {e}"));
        assert_eq!(b"compressed".to_vec(), d.data, "{algo}");
        assert_eq!(SigStatus::Valid, d.signature.unwrap().status, "{algo}");
    }

    // We encrypt; gpg decrypts with its own copy.
    let ours = encrypt(b"to gpg", &[public_of(&theirs)], Some(&u)).unwrap();
    let (out, st) = g.run(&["--decrypt"], &ours);
    assert_eq!(b"to gpg".to_vec(), out);
    assert!(st.contains("GOODSIG"), "{st}");

    // Detached signature over CRLF data.
    let part = b"Content-Type: text/plain\r\n\r\nSigned by gpg\r\n";
    let data_file = g.file("detached", part);
    let (sig, _) = g.run(&["--detach-sign", "--armor", "-u", email, "-o", "-", &data_file], b"");
    assert_eq!(SigStatus::Valid, verify_detached(part, &sig, &certs).status);
    assert_eq!(SigStatus::Bad, verify_detached(b"Content-Type: text/plain\r\n\r\nSigned by gpG\r\n", &sig, &certs).status);
    assert_eq!(SigStatus::UnknownKey, verify_detached(part, &sig, &none).status);

    // Cleartext signature (gpg --clearsign), UTF-8.
    let text = "Hello from gpg,\n- a line with a dash\nFrom the start\ntrailing spaces   \n\nÜnïcödé\n";
    let (clear, _) = g.run(&["--clearsign", "-u", email], text.as_bytes());
    let c = parse_cleartext(&String::from_utf8(clear.clone()).unwrap()).unwrap();
    assert!(c.shown.contains("- a line with a dash"));
    assert!(!c.shown.contains("BEGIN PGP"));
    assert_eq!(SigStatus::Valid, verify_cleartext(&c, &certs).status);
    // CRLF mail gives the same result.
    let crlf = String::from_utf8(clear.clone()).unwrap().replace('\n', "\r\n");
    assert_eq!(SigStatus::Valid, verify_cleartext(&parse_cleartext(&crlf).unwrap(), &certs).status);
    let forged = String::from_utf8(clear).unwrap().replace("Hello", "Jello");
    assert_eq!(SigStatus::Bad, verify_cleartext(&parse_cleartext(&forged).unwrap(), &certs).status);

    // Cleartext signature over ISO-8859-1 bytes: the signature covers those, not their UTF-8.
    let latin1: Vec<u8> = b"Gr\xFC\xDFe aus K\xF6ln\nCaf\xE9\n".to_vec();
    let (clear, _) = g.run(&["--clearsign", "-u", email], &latin1);
    let decode = |b: &[u8]| b.iter().map(|&c| c as char).collect::<String>();
    let c = parse_cleartext_raw(&clear, &decode).unwrap();
    assert!(c.shown.contains("Grüße aus Köln\nCafé"), "{}", c.shown);
    // gpg up to 2.4 signs the final line break too (it writes an extra one before the signature), newer ones don't.
    let signed = &b"Gr\xFC\xDFe aus K\xF6ln\r\nCaf\xE9"[..];
    assert_eq!(signed, c.signed.strip_suffix(b"\r\n").unwrap_or(&c.signed));
    assert_eq!(SigStatus::Valid, verify_cleartext(&c, &certs).status);
    // Read as UTF-8 the bytes change, so it can't match.
    assert_eq!(SigStatus::Bad, verify_cleartext(&parse_cleartext(&String::from_utf8_lossy(&clear)).unwrap(), &certs).status);
}

#[test]
fn we_read_gpg_curve25519() {
    let Some(g) = Gpg::new("gpg-25519") else { return };
    let keys = g.gen_key("Gpg User <gpg@example.org>", "future-default");
    check_gpg_key(&g, keys, "gpg@example.org", "Ed25519");

    // A second user ID added in gpg comes in by merging.
    let (before, _) = g.run(&["--export", "gpg@example.org"], b"");
    let (_, st) = g.run(&["--quick-add-uid", "gpg@example.org", "Gpg Other <other@example.org>"], b"");
    assert!(!st.contains("FAILURE"), "{st}");
    let (after, _) = g.run(&["--export", "gpg@example.org"], b"");
    let old = Key::from_bytes(&before).unwrap();
    let new = Key::from_bytes(&after).unwrap();
    let merged = merge(&old, &new);
    assert_eq!(2, info(&merged).user_ids.len());
    assert_eq!(info(&old).fingerprint, info(&merged).fingerprint);
    let merged_back = merge(&new, &old);
    assert_eq!(2, info(&merged_back).user_ids.len());

    // Secret subkeys only (primary kept offline, "gnu-dummy"): still decrypts, and signs nothing.
    let (sub_only, _) = g.run(&["--export-secret-subkeys", "gpg@example.org"], b"");
    let k = Key::from_bytes(&sub_only).unwrap();
    assert!(k.is_secret() && needs_passphrase(&k));
    let u = unlock(&k, GPG_PASS).unwrap();
    let (msg, _) = g.run(&["--encrypt", "-r", "gpg@example.org"], b"for the subkey");
    assert_eq!(b"for the subkey".to_vec(), decrypt(&msg, &[u.clone()], &none).unwrap().data);
    assert_eq!(Some(PgpFailure::NoSigningKey), sign_detached(b"x", &u).err());

    // Revoked in gpg: still checks out mathematically, but the key has a problem.
    let part = b"before revocation";
    let data_file = g.file("rev", part);
    let (sig, _) = g.run(&["--detach-sign", "-u", "gpg@example.org", "-o", "-", &data_file], b"");
    let fp = info(&new).fingerprint;
    let rev_file = g.home.join("openpgp-revocs.d").join(format!("{fp}.rev"));
    let rev = std::fs::read_to_string(&rev_file).unwrap().replace(":-----BEGIN", "-----BEGIN");
    let (_, st) = g.run(&["--import"], rev.as_bytes());
    assert!(st.contains("IMPORT"), "{st}");
    let (revoked, _) = g.run(&["--export", "gpg@example.org"], b"");
    let rk = Key::from_bytes(&revoked).unwrap();
    let ri = info(&rk);
    assert!(ri.revoked && !ri.can_encrypt && !ri.can_sign, "{ri:?}");
    assert!(!encryption_key_usable(&rk));
    let check = verify_detached(part, &sig, &|_| Some(rk.clone()));
    assert_eq!(SigStatus::Valid, check.status);
    assert!(check.key_problem);
    assert_eq!(Some(PgpFailure::NoEncryptionKey), encrypt(b"x", &[rk], None).err());
}

#[test]
fn we_read_gpg_rsa() {
    let Some(g) = Gpg::new("gpg-rsa") else { return };
    let keys = g.gen_key("Gpg Rsa <rsa@example.org>", "rsa3072");
    check_gpg_key(&g, keys, "rsa@example.org", "RSA 3072");
}

/// Keys, a message and a signature written by MailCtrl 1.0.10 (with the OpenPGP library of that
/// release) still work: a stored key opens with its passphrase, decrypts, and its signatures check.
/// The key is a throwaway made for this test ("Fixture Person").
#[test]
fn keys_and_messages_of_1_0_10_still_open() {
    let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (name, algorithm) in [("curve", "Ed25519"), ("rsa", "RSA 4096")] {
        let read = |ext: &str| std::fs::read(d.join(format!("pgp-1.0.10-{name}.{ext}"))).unwrap();
        let k = Key::from_bytes(&read("key")).unwrap();
        let i = info(&k);
        assert!(i.algorithm.contains(algorithm.split(' ').next().unwrap()), "{}", i.algorithm);
        assert_eq!(vec!["Fixture Person <fixture@example.org>".to_string()], i.user_ids);
        assert!(unlock(&k, "wrong pass").is_err());
        let u = unlock(&k, "fixture pass").unwrap();
        let out = decrypt(&read("msg"), &[u.clone()], &lookup(vec![k.clone()])).unwrap();
        assert_eq!(b"written by 1.0.10", &out.data[..]);
        assert_eq!(SigStatus::Valid, out.signature.unwrap().status);
        assert_eq!(SigStatus::Valid, verify_detached(b"signed by 1.0.10", &read("sig"), &lookup(vec![k.clone()])).status);
        assert_eq!(SigStatus::Bad, verify_detached(b"signed by 1.0.1x", &read("sig"), &lookup(vec![k.clone()])).status);
        // And the other way round: what this version writes with the old key reads back.
        let again = encrypt(b"new", &[public_of(&k)], Some(&u)).unwrap();
        assert_eq!(b"new", &decrypt(&again, &[u.clone()], &lookup(vec![k.clone()])).unwrap().data[..]);
        // Stored again and read again, the key is the same key.
        assert_eq!(i.fingerprint, info(&Key::from_bytes(&k.to_bytes()).unwrap()).fingerprint);
    }
}
