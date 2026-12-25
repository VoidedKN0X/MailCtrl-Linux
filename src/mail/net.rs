// SPDX-License-Identifier: GPL-3.0-only
//! Connections to mail servers (Tls.kt): plain TCP, TLS from the first byte, or STARTTLS, with OpenSSL.
//!
//! A server's certificate is accepted when the phone trusts it (the system's certificate authorities) and
//! it's made out to the server's name, or when it's one you chose to trust before, matched by its exact
//! SHA-256 fingerprint (self-signed certificates such as Proton Mail Bridge's). The check runs right after
//! the handshake, before anything (a password) is sent. Only TLS 1.2 and 1.3.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode, SslVersion};
use openssl::x509::store::X509StoreBuilder;
use openssl::x509::verify::X509CheckFlags;
use openssl::x509::{X509, X509StoreContext};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_openssl::SslStream;

use super::{MailError, UntrustedCert};
use crate::i18n::t;


pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Opens a TCP connection, refusing to wait longer than [CONNECT_TIMEOUT].
pub async fn tcp(host: &str, port: u16) -> Result<TcpStream, MailError> {
    let addr = format!("{}:{}", host.trim().trim_start_matches('[').trim_end_matches(']'), port);
    let fut = async {
        let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host(addr.clone()).await.map_err(|_| unknown_host())?.collect();
        if addrs.is_empty() {
            return Err(unknown_host());
        }
        let mut last = None;
        for a in addrs {
            match TcpStream::connect(a).await {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    return Ok(s);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(connect_error(last))
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => Err(MailError::Net { msg: t("The server didn't answer in time").into(), never_connected: true }),
    }
}

fn unknown_host() -> MailError {
    MailError::Net { msg: t("Can't find that server. Check the address (and your VPN for a server at home).").into(), never_connected: true }
}

fn connect_error(_e: Option<std::io::Error>) -> MailError {
    MailError::Net { msg: t("Can't reach the server. Check the address, the port and your connection (or your VPN).").into(), never_connected: true }
}

pub fn tls_error() -> MailError {
    MailError::Net { msg: t("The secure connection failed. Check the port and the encryption setting.").into(), never_connected: false }
}

/// Upgrades [stream] to TLS for [host], checking the certificate as described above.
pub async fn tls<S: AsyncRead + AsyncWrite + Unpin + Send>(stream: S, host: &str, pinned: &[String]) -> Result<SslStream<S>, MailError> {
    let mut b = SslConnector::builder(SslMethod::tls_client()).map_err(|_| tls_error())?;
    let _ = b.set_min_proto_version(Some(SslVersion::TLS1_2));
    // Checked by hand after the handshake (to allow certificates trusted by fingerprint).
    b.set_verify(SslVerifyMode::NONE);
    let connector = b.build();
    let mut cfg = connector.configure().map_err(|_| tls_error())?;
    cfg.set_verify_hostname(false);
    let name = host.trim().trim_start_matches('[').trim_end_matches(']').to_string();
    let is_ip = name.parse::<std::net::IpAddr>().is_ok();
    cfg.set_use_server_name_indication(!is_ip);
    let ssl = cfg.into_ssl(&name).map_err(|_| tls_error())?;
    let mut s = SslStream::new(ssl, stream).map_err(|_| tls_error())?;
    match tokio::time::timeout(CONNECT_TIMEOUT, Pin::new(&mut s).connect()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            debug(&format!("TLS handshake failed: {e}"));
            // The connection broke meanwhile: the server didn't refuse anything.
            if e.io_error().is_some() {
                return Err(MailError::Net { msg: tls_error().message(), never_connected: true });
            }
            return Err(tls_error());
        }
        Err(_) => return Err(MailError::timeout()),
    }
    check(&s, &name, is_ip, pinned)?;
    Ok(s)
}

fn check<S>(s: &SslStream<S>, host: &str, is_ip: bool, pinned: &[String]) -> Result<(), MailError> {
    let ssl = s.ssl();
    let Some(leaf) = ssl.peer_certificate() else { return Err(tls_error()) };
    let fp = fingerprint(&leaf);
    // A certificate you trusted yourself: exactly this one, whatever name it carries.
    if pinned.iter().any(|p| p.eq_ignore_ascii_case(&fp)) {
        return Ok(());
    }
    let chain = openssl::stack::Stack::<X509>::new().ok().and_then(|mut st| {
        if let Some(c) = ssl.peer_cert_chain() {
            for x in c {
                let _ = st.push(x.to_owned());
            }
        }
        Some(st)
    });
    let ok = (|| -> Option<bool> {
        let mut sb = X509StoreBuilder::new().ok()?;
        sb.set_default_paths().ok()?;
        let param = {
            let mut p = openssl::x509::verify::X509VerifyParam::new().ok()?;
            p.set_hostflags(X509CheckFlags::NO_PARTIAL_WILDCARDS);
            if is_ip {
                p.set_ip(host.parse().ok()?).ok()?;
            } else {
                p.set_host(host.trim_end_matches('.')).ok()?;
            }
            p
        };
        sb.set_param(&param).ok()?;
        let store = sb.build();
        let mut ctx = X509StoreContext::new().ok()?;
        let chain = chain?;
        ctx.init(&store, &leaf, &chain, |c| c.verify_cert()).ok()
    })()
    .unwrap_or(false);
    if ok {
        return Ok(());
    }
    Err(MailError::Untrusted(UntrustedCert {
        host: host.to_string(),
        fingerprint: fp,
        subject: name_text(leaf.subject_name()),
        issuer: name_text(leaf.issuer_name()),
        valid_until: asn1_ms(leaf.not_after()),
    }))
}

pub fn fingerprint(c: &X509) -> String {
    c.digest(openssl::hash::MessageDigest::sha256()).map(|d| hex::encode_upper(d)).unwrap_or_default()
}

/// "AB:CD:…" in pairs, for reading out loud and comparing.
pub fn pretty(fp: &str) -> String {
    fp.as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).to_string()).collect::<Vec<_>>().join(":")
}

fn name_text(n: &openssl::x509::X509NameRef) -> String {
    n.entries()
        .map(|e| {
            let k = e.object().nid().short_name().unwrap_or("?");
            let v = e.data().to_string().unwrap_or_default();
            format!("{k}={v}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// An ASN.1 time as epoch millis.
pub fn asn1_ms(t: &openssl::asn1::Asn1TimeRef) -> i64 {
    let Ok(epoch) = openssl::asn1::Asn1Time::from_unix(0) else { return 0 };
    match epoch.diff(t) {
        Ok(d) => (d.days as i64 * 86_400 + d.secs as i64) * 1000,
        Err(_) => 0,
    }
}

/// What a connection runs over: plain, TLS, or compressed on top of either; STARTTLS and COMPRESS switch
/// one into the other in place.
pub enum Wire {
    Plain(TcpStream),
    Tls(SslStream<TcpStream>),
    Deflate(Box<super::compress::Deflate>),
    Closed,
}

macro_rules! each {
    ($self:ident, $s:ident => $e:expr, $closed:expr) => {
        match $self.get_mut() {
            Wire::Plain($s) => { let $s = Pin::new($s); $e }
            Wire::Tls($s) => { let $s = Pin::new($s); $e }
            Wire::Deflate($s) => { let $s = Pin::new($s.as_mut()); $e }
            Wire::Closed => $closed,
        }
    };
}

impl AsyncRead for Wire {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        each!(self, s => s.poll_read(cx, buf), Poll::Ready(Ok(())))
    }
}

impl AsyncWrite for Wire {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        each!(self, s => s.poll_write(cx, buf), Poll::Ready(Err(std::io::ErrorKind::NotConnected.into())))
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        each!(self, s => s.poll_flush(cx), Poll::Ready(Ok(())))
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        each!(self, s => s.poll_shutdown(cx), Poll::Ready(Ok(())))
    }
}

/// A line-oriented reader/writer over a boxed stream with a read timeout.
pub struct Conn {
    pub io: Wire,
    pub buf: Vec<u8>,
    pub timeout: Duration,
}

impl Conn {
    pub fn new(io: Wire, timeout: Duration) -> Self {
        Self { io, buf: Vec::with_capacity(16 * 1024), timeout }
    }

    /// STARTTLS: the plain connection becomes a TLS one.
    pub async fn upgrade(&mut self, host: &str, pinned: &[String]) -> Result<(), MailError> {
        match std::mem::replace(&mut self.io, Wire::Closed) {
            Wire::Plain(t) => {
                self.io = Wire::Tls(tls(t, host, pinned).await?);
                self.buf.clear();
                Ok(())
            }
            other => {
                self.io = other;
                Err(tls_error())
            }
        }
    }

    /// COMPRESS=DEFLATE: everything from now on is compressed.
    pub fn compress(&mut self) {
        let inner = std::mem::replace(&mut self.io, Wire::Closed);
        self.io = Wire::Deflate(Box::new(super::compress::Deflate::new(inner)));
    }

    /// Reads more bytes into the buffer; an error when the server closed the connection or went quiet.
    pub async fn fill(&mut self) -> Result<(), MailError> {
        use tokio::io::AsyncReadExt;
        let mut chunk = [0u8; 16 * 1024];
        let n = match tokio::time::timeout(self.timeout, self.io.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            Ok(Err(_)) => return Err(MailError::dropped()),
            Err(_) => return Err(MailError::timeout()),
        };
        if n == 0 {
            debug("<< (closed)");
            return Err(MailError::dropped());
        }
        debug(&format!("<< {}", String::from_utf8_lossy(&chunk[..n.min(400)])));
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    /// One line without its CRLF.
    pub async fn line(&mut self) -> Result<String, MailError> {
        loop {
            if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                let l: Vec<u8> = self.buf.drain(..i + 2).collect();
                return Ok(String::from_utf8_lossy(&l[..i]).to_string());
            }
            if self.buf.len() > 64 * 1024 * 1024 {
                return Err(MailError::dropped());
            }
            self.fill().await?;
        }
    }

    pub async fn send(&mut self, data: &[u8]) -> Result<(), MailError> {
        use tokio::io::AsyncWriteExt;
        let shown = String::from_utf8_lossy(&data[..data.len().min(200)]).to_string();
        let secret = ["LOGIN", "AUTHENTICATE PLAIN ", "AUTH PLAIN "].iter().any(|k| shown.contains(k));
        debug(&format!(">> {}", if secret { "(sign-in)" } else { &shown }));
        let w = async {
            self.io.write_all(data).await?;
            self.io.flush().await
        };
        match tokio::time::timeout(Duration::from_secs(60), w).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(MailError::dropped()),
            Err(_) => Err(MailError::timeout()),
        }
    }
}

/// Protocol traffic on stderr with MAILCTRL_DEBUG set (passwords left out).
pub fn debug(s: &str) {
    if crate::hook!("MAILCTRL_DEBUG").ok().is_some() {
        eprintln!("{}", s.trim_end());
    }
}
