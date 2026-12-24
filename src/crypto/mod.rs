// SPDX-License-Identifier: GPL-3.0-only
//! Signed and encrypted mail: OpenPGP (rPGP) and S/MIME (OpenSSL), and what the app does with them
//! (PgpService.kt, SmimeService.kt).

pub mod pgp_engine;
pub mod service;
pub mod smime_engine;

use crate::i18n::t;

/// Something to send encrypted, signed, or both, with OpenPGP.
#[derive(Clone, Debug)]
pub struct PgpOutgoing {
    /// Every recipient's key, and yours (so you can read your own sent mail). Empty = sign only.
    pub encrypt_to: Vec<pgp_engine::Key>,
    /// Your key, when the message is signed.
    pub signer: Option<pgp_engine::UnlockedKey>,
}

/// What a message sent with S/MIME needs.
#[derive(Clone, Debug)]
pub struct SmimeOutgoing {
    /// Your certificate and key, when the message is signed.
    pub signer: Option<smime_engine::Identity>,
    /// Every recipient's certificate (DER), and yours. Empty = sign only.
    pub encrypt_to: Vec<Vec<u8>>,
}

/// A failed OpenPGP step, said for people.
pub fn pgp_friendly(e: pgp_engine::PgpFailure) -> String {
    use pgp_engine::PgpFailure::*;
    t(match e {
        NotPgp => "There's no OpenPGP data here",
        NoSecretKey => "This message is encrypted, but not to any of your keys on this phone",
        Broken => "The encrypted data is damaged or was changed on the way, so it isn't shown",
        NotProtected => "This message was encrypted without an integrity check, so it could have been changed by someone else. It isn't shown, to keep you safe.",
        TooBig => "That's too big to handle on the phone",
        NoEncryptionKey => "There's no valid key to encrypt to",
        NoSigningKey => "Your key can't sign: it has expired, was revoked, or has no signing key",
        WrongPassphrase => "Wrong passphrase",
    })
    .to_string()
}

/// A failed S/MIME step, said for people.
pub fn smime_friendly(e: smime_engine::SmimeFailure) -> String {
    use smime_engine::SmimeFailure::*;
    t(match e {
        NotSmime => "This isn't an S/MIME certificate or message.",
        BadPassword => "Wrong password.",
        NoKeyInFile => "There's no private key with its certificate in this file.",
        NotForYou => "This message is encrypted to a certificate that isn't on this phone.",
        Unsupported => "This uses an S/MIME method MailCtrl doesn't support.",
        Broken => "The S/MIME data is damaged and can't be read.",
        TooBig => "Too big to open.",
        CantEncryptTo => "A recipient's certificate can't be used to encrypt (MailCtrl encrypts to RSA and elliptic-curve certificates).",
    })
    .to_string()
}

#[cfg(test)]
mod signed_view_tests;
