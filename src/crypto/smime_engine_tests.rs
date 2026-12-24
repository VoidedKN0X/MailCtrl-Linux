//! Tests against a throwaway CA and users made with the `openssl` command-line tool, in a temporary folder
//! under `target/`. Only made-up names and addresses.

use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;

const PASSWORD: &str = "s3cret";
const MSG: &[u8] = b"Content-Type: text/plain; charset=utf-8\r\n\r\nHello from OpenSSL\r\n";

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let p = self.path(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    /// Runs `openssl` in the fixture folder; whether it worked.
    fn openssl(&self, args: &[&str]) -> bool {
        openssl_in(&self.dir, args)
    }

    fn der_cert(&self, name: &str) -> Vec<u8> {
        read_certs(&self.read(name)).unwrap().remove(0)
    }

    fn alice(&self) -> Identity {
        read_pkcs12(&self.read("alice.p12"), PASSWORD).unwrap()
    }

    fn ec(&self) -> Identity {
        read_pkcs12(&self.read("ec.p12"), PASSWORD).unwrap()
    }
}

fn openssl_in(dir: &Path, args: &[&str]) -> bool {
    let out = Command::new("openssl").args(args).current_dir(dir).output().expect("openssl CLI");
    if !out.status.success() {
        eprintln!("openssl {args:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    out.status.success()
}

fn fixture() -> &'static Fixture {
    static F: OnceLock<Fixture> = OnceLock::new();
    F.get_or_init(|| {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        // Earlier runs' folders.
        for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("smime-test-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = base.join(format!("smime-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = Fixture { dir };
        f.write("ca.ext", b"basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n");
        f.write(
            "alice.ext",
            b"basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=emailProtection\nsubjectAltName=email:test@example.org\nsubjectKeyIdentifier=hash\n",
        );
        f.write(
            "ec.ext",
            b"basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=emailProtection\nsubjectAltName=email:ec@example.org\nsubjectKeyIdentifier=hash\n",
        );
        f.write("server.ext", b"basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n");
        f.write("msg.txt", MSG);
        let ok = |args: &[&str]| assert!(f.openssl(args), "openssl {args:?}");
        // Root and intermediate CA.
        ok(&["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "3650",
            "-subj", "/O=Example Test/CN=Test Root CA", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign"]);
        ok(&["req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "int.key", "-out", "int.csr", "-subj", "/O=Example Test/CN=Test Intermediate CA"]);
        ok(&["x509", "-req", "-in", "int.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-set_serial", "2", "-days", "3000", "-extfile", "ca.ext", "-out", "int.pem"]);
        // Alice: RSA, from the intermediate.
        ok(&["req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "alice.key", "-out", "alice.csr", "-subj", "/CN=Alice Example/emailAddress=Alice@Example.ORG"]);
        ok(&["x509", "-req", "-in", "alice.csr", "-CA", "int.pem", "-CAkey", "int.key", "-set_serial", "4097", "-days", "365", "-extfile", "alice.ext", "-out", "alice.pem"]);
        // Erin: ECDSA P-256, from the root.
        ok(&["req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-keyout", "ec.key", "-out", "ec.csr", "-subj", "/CN=Erin Curve"]);
        ok(&["x509", "-req", "-in", "ec.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-set_serial", "5", "-days", "365", "-extfile", "ec.ext", "-out", "ec.pem"]);
        // Sam: RSA, server certificate only (no e-mail protection), no subject CN.
        ok(&["req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "sam.key", "-out", "sam.csr", "-subj", "/C=XX/O=Example Servers"]);
        ok(&["x509", "-req", "-in", "sam.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-set_serial", "6", "-days", "365", "-extfile", "server.ext", "-out", "sam.pem"]);
        // The chain in the "wrong" order (root first), to check it's put in order.
        let mut chain = f.read("ca.pem");
        chain.extend(f.read("int.pem"));
        f.write("chain.pem", &chain);
        ok(&["pkcs12", "-export", "-inkey", "alice.key", "-in", "alice.pem", "-certfile", "chain.pem", "-passout", "pass:s3cret", "-out", "alice.p12"]);
        let legacy = f.openssl(&["pkcs12", "-export", "-legacy", "-inkey", "alice.key", "-in", "alice.pem", "-certfile", "chain.pem", "-passout", "pass:s3cret", "-out", "alice-legacy.p12"]);
        if !legacy {
            eprintln!("note: this openssl can't write -legacy .p12 files");
        }
        ok(&["pkcs12", "-export", "-inkey", "ec.key", "-in", "ec.pem", "-certfile", "ca.pem", "-passout", "pass:s3cret", "-out", "ec.p12"]);
        ok(&["pkcs12", "-export", "-nokeys", "-in", "ca.pem", "-passout", "pass:s3cret", "-out", "nokey.p12"]);
        // Messages made by OpenSSL.
        ok(&["cms", "-sign", "-binary", "-in", "msg.txt", "-signer", "alice.pem", "-inkey", "alice.key", "-certfile", "int.pem", "-outform", "DER", "-out", "detached.der"]);
        ok(&["cms", "-sign", "-nodetach", "-binary", "-in", "msg.txt", "-signer", "alice.pem", "-inkey", "alice.key", "-outform", "DER", "-out", "opaque.der"]);
        ok(&["cms", "-sign", "-nodetach", "-binary", "-stream", "-in", "msg.txt", "-signer", "ec.pem", "-inkey", "ec.key", "-outform", "DER", "-out", "opaque-ec-ber.der"]);
        ok(&["cms", "-sign", "-binary", "-nocerts", "-in", "msg.txt", "-signer", "alice.pem", "-inkey", "alice.key", "-outform", "DER", "-out", "nocerts.der"]);
        ok(&["cms", "-sign", "-binary", "-in", "msg.txt", "-signer", "alice.pem", "-inkey", "alice.key", "-keyopt", "rsa_padding_mode:pss", "-outform", "DER", "-out", "pss.der"]);
        ok(&["cms", "-sign", "-binary", "-noattr", "-in", "msg.txt", "-signer", "alice.pem", "-inkey", "alice.key", "-outform", "DER", "-out", "noattr.der"]);
        ok(&["cms", "-sign", "-binary", "-keyid", "-in", "msg.txt", "-signer", "alice.pem", "-inkey", "alice.key", "-outform", "DER", "-out", "keyid.der"]);
        ok(&["cms", "-encrypt", "-binary", "-aes256", "-in", "msg.txt", "-outform", "DER", "-out", "enc-aes256.der", "alice.pem"]);
        ok(&["cms", "-encrypt", "-binary", "-aes128", "-in", "msg.txt", "-outform", "DER", "-out", "enc-aes128.der", "ec.pem", "alice.pem"]);
        ok(&["cms", "-encrypt", "-binary", "-aes192", "-stream", "-in", "msg.txt", "-outform", "DER", "-out", "enc-aes192-ber.der", "alice.pem"]);
        ok(&["cms", "-encrypt", "-binary", "-des3", "-in", "msg.txt", "-outform", "DER", "-out", "enc-des3.der", "alice.pem"]);
        ok(&["cms", "-encrypt", "-binary", "-aes256", "-in", "msg.txt", "-recip", "alice.pem", "-keyopt", "rsa_padding_mode:oaep", "-outform", "DER", "-out", "enc-oaep.der"]);
        ok(&["cms", "-encrypt", "-binary", "-aes256", "-in", "msg.txt", "-recip", "alice.pem", "-keyopt", "rsa_padding_mode:oaep", "-keyopt", "rsa_oaep_md:sha256", "-outform", "DER", "-out", "enc-oaep256.der"]);
        ok(&["cms", "-encrypt", "-binary", "-aes256", "-keyid", "-in", "msg.txt", "-outform", "DER", "-out", "enc-keyid.der", "alice.pem"]);
        ok(&["cms", "-encrypt", "-binary", "-aes256", "-in", "msg.txt", "-outform", "DER", "-out", "enc-ec.der", "ec.pem"]);
        let gcm = f.openssl(&["cms", "-encrypt", "-binary", "-aes-256-gcm", "-in", "msg.txt", "-outform", "DER", "-out", "enc-gcm.der", "alice.pem"]);
        if !gcm {
            eprintln!("note: this openssl can't write AuthEnvelopedData");
        }
        f
    })
}

// ------------------------------------------------------------------------------------------ .p12 and certificates

#[test]
fn reads_p12_modern_and_legacy() {
    let f = fixture();
    let mut files = vec!["alice.p12"];
    if f.path("alice-legacy.p12").exists() {
        files.push("alice-legacy.p12");
    }
    for file in files {
        let id = read_pkcs12(&f.read(file), PASSWORD).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        assert_eq!(id.chain.len(), 3, "{file}");
        assert_eq!(id.cert(), f.der_cert("alice.pem").as_slice());
        assert_eq!(id.chain[1], f.der_cert("int.pem"), "{file}: intermediate second");
        assert_eq!(id.chain[2], f.der_cert("ca.pem"), "{file}: root last");
        assert!(PKey::private_key_from_pkcs8(&id.key_der).is_ok());
        let info = info(id.cert()).unwrap();
        assert_eq!(info.name, "Alice Example");
    }
}

#[test]
fn p12_wrong_password_no_key_garbage() {
    let f = fixture();
    assert_eq!(read_pkcs12(&f.read("alice.p12"), "nope").unwrap_err(), SmimeFailure::BadPassword);
    if f.path("alice-legacy.p12").exists() {
        assert_eq!(read_pkcs12(&f.read("alice-legacy.p12"), "nope").unwrap_err(), SmimeFailure::BadPassword);
    }
    assert_eq!(read_pkcs12(&f.read("alice.p12"), "a\0b").unwrap_err(), SmimeFailure::BadPassword);
    assert_eq!(read_pkcs12(&f.read("nokey.p12"), PASSWORD).unwrap_err(), SmimeFailure::NoKeyInFile);
    assert_eq!(read_pkcs12(b"not a p12", PASSWORD).unwrap_err(), SmimeFailure::NotSmime);
    assert_eq!(read_pkcs12(&vec![0u8; 2 * 1024 * 1024], PASSWORD).unwrap_err(), SmimeFailure::TooBig);
}

#[test]
fn reads_ec_p12() {
    let f = fixture();
    let id = f.ec();
    assert_eq!(id.chain.len(), 2);
    assert_eq!(id.chain[1], f.der_cert("ca.pem"));
}

#[test]
fn reads_certs_pem_and_der() {
    let f = fixture();
    let chain = read_certs(&f.read("chain.pem")).unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0], f.der_cert("ca.pem"));
    let der = f.der_cert("alice.pem");
    assert_eq!(read_certs(&der).unwrap(), vec![der.clone()]);
    // PEM round trip.
    assert_eq!(read_certs(pem(&der).as_bytes()).unwrap(), vec![der.clone()]);
    assert!(pem(&der).lines().all(|l| l.len() <= 64));
    assert_eq!(read_certs(b"garbage").unwrap_err(), SmimeFailure::NotSmime);
    assert_eq!(read_certs(b"-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n").unwrap_err(), SmimeFailure::NotSmime);
}

#[test]
fn cert_info() {
    let f = fixture();
    let alice = f.der_cert("alice.pem");
    let i = info(&alice).unwrap();
    assert_eq!(i.fingerprint, fingerprint(&alice));
    assert_eq!(i.fingerprint.len(), 64);
    assert!(i.fingerprint.chars().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()));
    assert_eq!(i.name, "Alice Example");
    assert_eq!(i.emails, vec!["test@example.org".to_string(), "alice@example.org".to_string()]);
    assert_eq!(i.issuer, "Test Intermediate CA");
    assert!(i.can_sign && i.can_encrypt && !i.self_signed);
    assert_eq!(i.algorithm, "RSA 2048");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    assert!(!i.expired(now));
    assert!(i.expired(now + 400 * 86_400_000));
    assert!(i.expired(now - 86_400_000 * 2));
    assert!((i.not_after - i.not_before - 365 * 86_400_000).abs() < 1000);
    // Cross-check the dates with OpenSSL's own reading.
    let x = X509::from_der(&alice).unwrap();
    let epoch = openssl::asn1::Asn1Time::from_unix(0).unwrap();
    let d = epoch.diff(x.not_after()).unwrap();
    assert_eq!(i.not_after, (d.days as i64 * 86400 + d.secs as i64) * 1000);

    let ec = info(&f.der_cert("ec.pem")).unwrap();
    assert_eq!(ec.algorithm, "ECDSA P-256");
    assert!(ec.can_sign && !ec.can_encrypt);
    assert_eq!(ec.emails, vec!["ec@example.org".to_string()]);
    assert_eq!(ec.issuer, "Test Root CA");

    let ca = info(&f.der_cert("ca.pem")).unwrap();
    assert!(ca.self_signed);
    // keyCertSign only: no signing or encrypting mail.
    assert!(!ca.can_sign && !ca.can_encrypt);

    let sam = info(&f.der_cert("sam.pem")).unwrap();
    assert_eq!(sam.name, "C=XX,O=Example Servers");
    assert!(sam.emails.is_empty());
    assert!(!sam.can_sign && !sam.can_encrypt, "serverAuth only");

    assert_eq!(info(b"junk").unwrap_err(), SmimeFailure::NotSmime);
}

#[test]
fn kinds() {
    let f = fixture();
    assert_eq!(kind_of(&f.read("detached.der")), CmsKind::SignedData);
    assert_eq!(kind_of(&f.read("opaque-ec-ber.der")), CmsKind::SignedData);
    assert_eq!(kind_of(&f.read("enc-aes256.der")), CmsKind::EnvelopedData);
    if f.path("enc-gcm.der").exists() {
        assert_eq!(kind_of(&f.read("enc-gcm.der")), CmsKind::AuthEnvelopedData);
    }
    assert_eq!(kind_of(&f.der_cert("ca.pem")), CmsKind::Other);
    assert_eq!(kind_of(b""), CmsKind::Other);
    assert_eq!(kind_of(b"\x30\x80"), CmsKind::Other);
}

// ------------------------------------------------------------------------------------------ signatures

#[test]
fn checks_openssl_signatures() {
    let f = fixture();
    let alice = f.der_cert("alice.pem");
    let v = verify(Some(MSG), &f.read("detached.der"));
    assert_eq!(v.status, SigStatus::Valid);
    assert_eq!(v.signer.as_deref(), Some(alice.as_slice()));
    assert_eq!(v.certs.len(), 2);
    assert!(v.content.is_none());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    let t = v.signing_time.expect("signing time");
    assert!((now - t).abs() < 3_600_000, "{t} vs {now}");

    let mut changed = MSG.to_vec();
    changed.push(b'x');
    assert_eq!(verify(Some(&changed), &f.read("detached.der")).status, SigStatus::Bad);

    for file in ["opaque.der", "opaque-ec-ber.der"] {
        let o = verify(None, &f.read(file));
        assert_eq!(o.status, SigStatus::Valid, "{file}");
        assert_eq!(o.content.as_deref(), Some(MSG), "{file}");
    }
    assert_eq!(verify(Some(MSG), &f.read("nocerts.der")).status, SigStatus::NoCert);
    assert_eq!(verify(Some(MSG), &f.read("pss.der")).status, SigStatus::Valid, "RSA-PSS");
    assert_eq!(verify(Some(MSG), &f.read("noattr.der")).status, SigStatus::Valid, "no signed attributes");
    assert_eq!(verify(Some(&changed), &f.read("noattr.der")).status, SigStatus::Bad);
    assert_eq!(verify(Some(MSG), &f.read("keyid.der")).status, SigStatus::Valid, "subject key ID");
    // Detached signature with no content given: nothing to check.
    assert_eq!(verify(None, &f.read("detached.der")).status, SigStatus::Bad);
}

#[test]
fn signs_and_verifies() {
    let f = fixture();
    for id in [f.alice(), f.ec()] {
        let sig = sign(MSG, &id).unwrap();
        assert_eq!(kind_of(&sig), CmsKind::SignedData);
        let v = verify(Some(MSG), &sig);
        assert_eq!(v.status, SigStatus::Valid);
        assert_eq!(v.signer.as_deref(), Some(id.cert()));
        assert_eq!(v.certs.len(), id.chain.len());
        assert!(v.signing_time.is_some());
        let mut changed = MSG.to_vec();
        changed[5] ^= 1;
        assert_eq!(verify(Some(&changed), &sig).status, SigStatus::Bad);
        // A flipped bit in the signature value (the last bytes).
        let mut tampered = sig.clone();
        let n = tampered.len();
        tampered[n - 3] ^= 0x10;
        assert_eq!(verify(Some(MSG), &tampered).status, SigStatus::Bad);
    }
}

#[test]
fn openssl_checks_our_signatures() {
    let f = fixture();
    for (name, id) in [("alice", f.alice()), ("ec", f.ec())] {
        let sig = f.write(&format!("our-{name}.der"), &sign(MSG, &id).unwrap());
        let sig = sig.to_str().unwrap();
        assert!(f.openssl(&["cms", "-verify", "-binary", "-inform", "DER", "-in", sig, "-content", "msg.txt", "-CAfile", "ca.pem", "-purpose", "smimesign", "-out", "/dev/null"]), "{name}");
        // And it's DER all the way: OpenSSL's re-encoding is identical.
        let der = f.read(&format!("our-{name}.der"));
        let parsed = f.openssl(&["cms", "-cmsout", "-inform", "DER", "-in", sig, "-outform", "DER", "-out", &format!("re-{name}.der")]);
        assert!(parsed);
        assert_eq!(f.read(&format!("re-{name}.der")), der, "{name}: DER");
    }
}

#[test]
fn verify_never_panics_on_garbage() {
    let f = fixture();
    let sig = sign(MSG, &f.alice()).unwrap();
    assert_eq!(verify(Some(MSG), b"").status, SigStatus::Bad);
    assert_eq!(verify(Some(MSG), &f.read("enc-aes256.der")).status, SigStatus::Bad);
    // Every truncation, and a byte flipped at every position.
    for n in 0..sig.len() {
        let _ = verify(Some(MSG), &sig[..n]);
        let mut s = sig.clone();
        s[n] ^= 0xFF;
        let v = verify(Some(MSG), &s);
        // (Bytes outside what's signed, such as the version or the CA certificates, may change harmlessly.)
        if n >= sig.len() - 256 {
            assert_ne!(v.status, SigStatus::Valid, "flip at {n}");
        }
    }
    let ber = f.read("opaque-ec-ber.der");
    for n in 0..ber.len() {
        let _ = verify(None, &ber[..n]);
    }
    let enc = f.read("enc-aes192-ber.der");
    let ids = [f.alice()];
    for n in 0..enc.len() {
        assert!(decrypt(&enc[..n], &ids).is_err());
    }
}

// ------------------------------------------------------------------------------------------ encryption

#[test]
fn encrypts_and_decrypts() {
    let f = fixture();
    let alice = f.alice();
    let env = encrypt(MSG, &[alice.cert().to_vec(), alice.cert().to_vec()]).unwrap();
    assert_eq!(kind_of(&env), CmsKind::EnvelopedData);
    assert_eq!(decrypt(&env, std::slice::from_ref(&alice)).unwrap(), MSG);
    // The right identity is found among others.
    assert_eq!(decrypt(&env, &[f.ec(), alice.clone()]).unwrap(), MSG);
    assert_eq!(decrypt(&env, &[f.ec()]).unwrap_err(), SmimeFailure::NotForYou);
    assert_eq!(decrypt(&env, &[]).unwrap_err(), SmimeFailure::NotForYou);
    assert_eq!(encrypt(MSG, &[]).unwrap_err(), SmimeFailure::CantEncryptTo);
    assert_eq!(decrypt(b"nonsense", &[alice.clone()]).unwrap_err(), SmimeFailure::NotSmime);
    assert_eq!(decrypt(&f.read("detached.der"), &[alice]).unwrap_err(), SmimeFailure::NotSmime);
}

#[test]
fn decrypts_openssl_messages() {
    let f = fixture();
    let ids = [f.alice()];
    for file in ["enc-aes256.der", "enc-aes128.der", "enc-aes192-ber.der", "enc-des3.der", "enc-oaep.der", "enc-oaep256.der", "enc-keyid.der"] {
        assert_eq!(decrypt(&f.read(file), &ids).unwrap_or_else(|e| panic!("{file}: {e:?}")), MSG, "{file}");
    }
    // Only to an EC certificate (key agreement).
    assert_eq!(decrypt(&f.read("enc-ec.der"), &ids).unwrap_err(), SmimeFailure::NotForYou);
    assert_eq!(decrypt(&f.read("enc-ec.der"), &[f.alice(), f.ec()]).unwrap(), MSG);
    if f.path("enc-gcm.der").exists() {
        assert_eq!(decrypt(&f.read("enc-gcm.der"), &ids).unwrap(), MSG);
        assert_eq!(decrypt(&f.read("enc-gcm.der"), &[f.ec()]).unwrap_err(), SmimeFailure::NotForYou);
    }
}

#[test]
fn openssl_decrypts_ours() {
    let f = fixture();
    let env = encrypt(MSG, &[f.der_cert("ca.pem"), f.der_cert("alice.pem")]).unwrap();
    f.write("our-env.der", &env);
    assert!(f.openssl(&["cms", "-decrypt", "-binary", "-inform", "DER", "-in", "our-env.der", "-recip", "alice.pem", "-inkey", "alice.key", "-out", "our-env.txt"]));
    assert_eq!(f.read("our-env.txt"), MSG);
}

/// The example of RFC 3394 (4.6): a 256-bit key wrapped with a 256-bit key.
#[test]
fn key_wrap_as_in_the_rfc() {
    let kek = hex::decode("000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F").unwrap();
    let key = hex::decode("00112233445566778899AABBCCDDEEFF000102030405060708090A0B0C0D0E0F").unwrap();
    let wrapped = wrap(&kek, &key).unwrap();
    assert_eq!(hex::encode_upper(&wrapped), "28C9F404C4B810F4CBCCB35CFB87F8263F5786E2D80ED326CBC7F0E71A99F43BFB988B9B7A02DD21");
    assert_eq!(unwrap(&kek, &wrapped).unwrap(), key);
    for i in 0..wrapped.len() {
        let mut bad = wrapped.clone();
        bad[i] ^= 1;
        assert!(unwrap(&kek, &bad).is_none());
    }
}

/// Elliptic-curve certificates, ours to OpenSSL and OpenSSL's to us, with every curve and content cipher.
#[test]
fn elliptic_curve_encryption() {
    let f = fixture();
    let ok = |args: &[&str]| assert!(f.openssl(args), "openssl {args:?}");
    f.write(
        "agree.ext",
        b"basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyAgreement\nextendedKeyUsage=emailProtection\nsubjectAltName=email:ec@example.org\nsubjectKeyIdentifier=hash\n",
    );
    for (n, curve) in ["P-256", "P-384", "P-521", "brainpoolP256r1"].into_iter().enumerate() {
        let (key, csr, pem, p12) = (format!("c{n}.key"), format!("c{n}.csr"), format!("c{n}.pem"), format!("c{n}.p12"));
        ok(&["req", "-new", "-newkey", "ec", "-pkeyopt", &format!("ec_paramgen_curve:{curve}"), "-nodes", "-keyout", &key, "-out", &csr, "-subj", "/CN=Curve"]);
        ok(&["x509", "-req", "-in", &csr, "-CA", "ca.pem", "-CAkey", "ca.key", "-set_serial", &(20 + n).to_string(), "-days", "365", "-extfile", "agree.ext", "-out", &pem]);
        ok(&["pkcs12", "-export", "-inkey", &key, "-in", &pem, "-passout", "pass:s3cret", "-out", &p12]);
        let me = read_pkcs12(&f.read(&p12), "s3cret").unwrap();
        assert!(info(me.cert()).unwrap().can_encrypt);
        // Together with an RSA recipient.
        let env = encrypt(MSG, &[me.cert().to_vec(), f.alice().cert().to_vec()]).unwrap();
        assert_eq!(decrypt(&env, std::slice::from_ref(&me)).unwrap(), MSG, "{curve}");
        assert_eq!(decrypt(&env, &[f.alice()]).unwrap(), MSG);
        assert_eq!(decrypt(&env, &[f.ec()]).unwrap_err(), SmimeFailure::NotForYou);
        f.write("our-ec.der", &env);
        for (k, c) in [(key.as_str(), pem.as_str()), ("alice.key", "alice.pem")] {
            let args = ["cms", "-decrypt", "-binary", "-inform", "DER", "-in", "our-ec.der", "-recip", c, "-inkey", k, "-out", "our-ec.txt"];
            if !f.openssl(&args) {
                // What is needed to look into it elsewhere: the message (made up, like its keys) and whether it's always so.
                let again = (0..20).filter(|_| f.openssl(&args)).count();
                let same = f.read("our-ec.der") == env;
                panic!("{curve}, {c}: openssl can't read ours; again: {again} of 20; the file is as written: {same}\n{}", hex::encode(&env));
            }
            assert_eq!(f.read("our-ec.txt"), MSG);
        }
        // Theirs: the digest, the key wrap and the content cipher each in more than one kind, by key ID too.
        for (cipher, extra) in [
            ("-aes-256-cbc", vec!["-keyopt", "ecdh_kdf_md:sha1"]),
            ("-aes-128-cbc", vec!["-keyopt", "ecdh_kdf_md:sha256"]),
            ("-aes-192-cbc", vec!["-keyopt", "ecdh_kdf_md:sha512", "-keyopt", "ecdh_cofactor_mode:1"]),
            ("-aes-128-gcm", vec!["-keyopt", "ecdh_kdf_md:sha384"]),
            ("-aes-256-gcm", vec!["-keyid"]),
        ] {
            let mut args = vec!["cms", "-encrypt", "-binary", cipher, "-in", "msg.txt", "-outform", "DER", "-out", "their-ec.der", "-recip", &pem];
            args.extend(extra);
            ok(&args);
            let env = f.read("their-ec.der");
            assert_eq!(decrypt(&env, std::slice::from_ref(&me)).unwrap_or_else(|e| panic!("{curve} {cipher}: {e:?}")), MSG);
            assert_eq!(decrypt(&env, &[f.ec()]).unwrap_err(), SmimeFailure::NotForYou);
            // Cut short or changed anywhere: never a panic, and with AES-GCM never another text.
            for i in (0..env.len()).step_by(3) {
                assert!(decrypt(&env[..i], std::slice::from_ref(&me)).is_err());
                let mut bad = env.clone();
                bad[i] ^= 0x41;
                let r = decrypt(&bad, std::slice::from_ref(&me));
                assert!(!cipher.ends_with("gcm") || r.is_err() || r == Ok(MSG.to_vec()), "{curve} {cipher} byte {i}");
            }
        }
    }
    // A certificate that says it isn't for encrypting isn't offered.
    assert!(!info(&f.der_cert("ec.pem")).unwrap().can_encrypt);
}

#[test]
fn damaged_ciphertext_is_broken() {
    let f = fixture();
    let alice = f.alice();
    let mut env = encrypt(MSG, &[alice.cert().to_vec()]).unwrap();
    let n = env.len();
    // The last byte of the block before the last: exactly the padding's last byte changes with it, to more than a
    // block. (Changing the last block itself makes it random, and one in 256 of those is a valid padding.)
    env[n - 17] ^= 0x55;
    assert_eq!(decrypt(&env, &[alice]).unwrap_err(), SmimeFailure::Broken);
}

// ------------------------------------------------------------------------------------------ trust

fn store_of(certs: &[Vec<u8>]) -> X509Store {
    let mut b = store_builder().unwrap();
    for c in certs {
        b.add_cert(X509::from_der(c).unwrap()).unwrap();
    }
    b.build()
}

#[test]
fn trust() {
    let f = fixture();
    let alice = f.der_cert("alice.pem");
    let int = f.der_cert("int.pem");
    let root = f.der_cert("ca.pem");
    // The system's store is read (where the system has the usual bundle).
    if Path::new("/etc/ssl/cert.pem").exists() {
        assert!(!system_store().unwrap().all_certificates().is_empty());
    }
    // The throwaway CA isn't in the system's store.
    assert!(!trusted(&alice, &[int.clone(), root.clone()]));
    let store = store_of(&[root.clone()]);
    assert!(trusted_with(&store, &alice, &[int.clone()]));
    assert!(trusted_with(&store, &alice, &[root.clone(), int.clone()]));
    // Without the intermediate there's no path.
    assert!(!trusted_with(&store, &alice, &[]));
    assert!(trusted_with(&store, &f.der_cert("ec.pem"), &[]));
    // Not for e-mail.
    assert!(!trusted_with(&store, &f.der_cert("sam.pem"), &[]));
    // A store with another root only.
    let other = store_of(&[f.der_cert("int.pem")]);
    assert!(!trusted_with(&other, &f.der_cert("ec.pem"), &[]));
    assert!(!trusted_with(&store, b"junk", &[]));
    // What a signature in a message gives.
    let v = verify(Some(MSG), &f.read("detached.der"));
    assert!(trusted_with(&store, v.signer.as_deref().unwrap(), &v.certs));
}

#[test]
fn times() {
    let t = |tag: u8, s: &str| parse_time(&Tlv::read(&tlv(tag, s.as_bytes()), 0).unwrap().0);
    assert_eq!(t(0x17, "700101000000Z"), Some(0));
    assert_eq!(t(0x17, "491231235959Z"), Some(2_524_607_999_000));
    assert_eq!(t(0x18, "20500101000000Z"), Some(2_524_608_000_000));
    assert_eq!(t(0x18, "20240229120000.5Z"), Some(1_709_208_000_500));
    assert_eq!(t(0x17, "2402291300+0100"), Some(1_709_208_000_000));
    assert_eq!(t(0x17, "garbage"), None);
    for secs in [0i64, 951_782_400, 1_709_208_000, 2_524_608_000, 4_102_444_800] {
        assert_eq!(parse_time(&Tlv::read(&encode_time(secs), 0).unwrap().0), Some(secs * 1000));
    }
}
