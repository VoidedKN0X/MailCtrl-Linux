// SPDX-License-Identifier: GPL-3.0-only
//! A small HTTP/1.1 client for the few times MailCtrl goes on the web: a key lookup (WKD) you tapped,
//! pictures of a message you chose to load, and ntfy (the test wake-up and listening for wake-ups).
//! HTTPS is checked like a browser does (system certificate authorities, the host's name).

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::mail::net::{self, Wire};

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug)]
pub enum HttpError {
    Unreachable,
    TooBig,
    Bad,
}

struct Url {
    tls: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse(url: &str) -> Option<Url> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let (hostport, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = path.split('#').next().unwrap_or("/");
    let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    let hostport = hostport.rsplit('@').next()?;
    let (host, port) = if hostport.starts_with('[') {
        let end = hostport.find(']')?;
        let h = &hostport[..=end];
        let p = hostport[end + 1..].strip_prefix(':').and_then(|p| p.parse().ok());
        (h.to_string(), p)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.parse().ok()?)),
            None => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return None;
    }
    Some(Url { tls, port: port.unwrap_or(if tls { 443 } else { 80 }), host, path })
}

/// The server in an http(s) address.
pub fn host(url: &str) -> Option<String> {
    parse(url).map(|u| u.host)
}

async fn open(u: &Url) -> Result<Wire, HttpError> {
    let tcp = net::tcp(&u.host, u.port).await.map_err(|_| HttpError::Unreachable)?;
    Ok(if u.tls { Wire::Tls(net::tls(tcp, &u.host, &[]).await.map_err(|_| HttpError::Unreachable)?) } else { Wire::Plain(tcp) })
}

fn request(method: &str, u: &Url, extra: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut r = format!("{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: MailCtrl\r\nConnection: close\r\n", u.path, u.host);
    for (k, v) in extra {
        r.push_str(&format!("{k}: {v}\r\n"));
    }
    if method != "GET" {
        r.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    r.push_str("\r\n");
    let mut v = r.into_bytes();
    v.extend_from_slice(body);
    v
}

/// Reads the status line and headers; returns what was read past them.
async fn head(w: &mut Wire) -> Result<(u16, Vec<(String, String)>, Vec<u8>), HttpError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(i) = buf.windows(4).position(|x| x == b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&buf[..i]).to_string();
            let rest = buf[i + 4..].to_vec();
            let mut lines = text.split("\r\n");
            let status = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).ok_or(HttpError::Bad)?;
            let headers = lines.filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))).collect();
            return Ok((status, headers, rest));
        }
        if buf.len() > 64 * 1024 {
            return Err(HttpError::Bad);
        }
        let n = tokio::time::timeout(Duration::from_secs(15), w.read(&mut chunk)).await.map_err(|_| HttpError::Unreachable)?.map_err(|_| HttpError::Unreachable)?;
        if n == 0 {
            return Err(HttpError::Bad);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn dechunk(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![];
    let mut i = 0;
    loop {
        let eol = data[i..].windows(2).position(|x| x == b"\r\n")? + i;
        let size = usize::from_str_radix(String::from_utf8_lossy(&data[i..eol]).split(';').next()?.trim(), 16).ok()?;
        i = eol + 2;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(i..i + size)?);
        i += size + 2;
    }
}

/// One request; follows up to [redirects] redirects (0 for none). [max]: bytes at most in the answer.
pub async fn fetch(method: &str, url: &str, extra: &[(&str, &str)], body: &[u8], max: usize, redirects: u32) -> Result<Response, HttpError> {
    // At most a few at once (a newsletter's pictures would all be asked for together).
    static GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);
    let _turn = GATE.acquire().await;
    let mut url = url.to_string();
    for _ in 0..=redirects {
        let u = parse(&url).ok_or(HttpError::Bad)?;
        let mut w = open(&u).await?;
        w.write_all(&request(method, &u, extra, body)).await.map_err(|_| HttpError::Unreachable)?;
        let (status, headers, mut data) = head(&mut w).await?;
        let r = Response { status, headers, body: vec![] };
        if (300..400).contains(&status) && redirects > 0 {
            if let Some(loc) = r.header("location") {
                url = if loc.starts_with("http") { loc.to_string() } else { format!("{}://{}{}", if u.tls { "https" } else { "http" }, u.host, loc) };
                continue;
            }
        }
        let length: Option<usize> = r.header("content-length").and_then(|v| v.parse().ok());
        if length.is_some_and(|l| l > max) {
            return Err(HttpError::TooBig);
        }
        let mut chunk = [0u8; 16384];
        loop {
            if length.is_some_and(|l| data.len() >= l) {
                break;
            }
            let n = tokio::time::timeout(Duration::from_secs(20), w.read(&mut chunk)).await.map_err(|_| HttpError::Unreachable)?.map_err(|_| HttpError::Unreachable)?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
            if data.len() > max + 64 * 1024 {
                return Err(HttpError::TooBig);
            }
        }
        let chunked = r.header("transfer-encoding").is_some_and(|v| v.to_lowercase().contains("chunked"));
        let body = if chunked { dechunk(&data).ok_or(HttpError::Bad)? } else { data };
        if body.len() > max {
            return Err(HttpError::TooBig);
        }
        return Ok(Response { body, ..r });
    }
    Err(HttpError::Bad)
}

/// A long-lived GET whose body is read line by line ([on_line] for each, until it returns false or the
/// connection ends). Ok(status) once the connection closes; quiet for [idle] counts as closed.
pub async fn stream_lines(url: &str, idle: Duration, mut on_line: impl FnMut(&str) -> bool, mut on_open: impl FnMut()) -> Result<u16, HttpError> {
    let u = parse(url).ok_or(HttpError::Bad)?;
    let mut w = open(&u).await?;
    w.write_all(&request("GET", &u, &[], b"")).await.map_err(|_| HttpError::Unreachable)?;
    let (status, headers, mut data) = head(&mut w).await?;
    if !(200..300).contains(&status) {
        return Ok(status);
    }
    on_open();
    let chunked = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_lowercase().contains("chunked"));
    let mut raw = std::mem::take(&mut data);
    let mut text = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        // Take whole chunks out of the raw bytes (or everything, without chunking).
        if chunked {
            loop {
                let Some(eol) = raw.windows(2).position(|x| x == b"\r\n") else { break };
                let Ok(size) = usize::from_str_radix(String::from_utf8_lossy(&raw[..eol]).split(';').next().unwrap_or("").trim(), 16) else { return Ok(status) };
                if size == 0 {
                    return Ok(status);
                }
                if raw.len() < eol + 2 + size + 2 {
                    break;
                }
                text.extend_from_slice(&raw[eol + 2..eol + 2 + size]);
                raw.drain(..eol + 2 + size + 2);
            }
        } else {
            text.append(&mut raw);
        }
        while let Some(i) = text.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = text.drain(..=i).collect();
            if !on_line(String::from_utf8_lossy(&line).trim()) {
                return Ok(status);
            }
        }
        let n = match tokio::time::timeout(idle, w.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            _ => return Ok(status),
        };
        if n == 0 {
            return Ok(status);
        }
        raw.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls() {
        let u = parse("https://ntfy.example.org:8443/upAbc/json?poll=1").unwrap();
        assert!(u.tls);
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("ntfy.example.org", 8443, "/upAbc/json?poll=1"));
        let u = parse("http://x.org").unwrap();
        assert_eq!((u.port, u.path.as_str()), (80, "/"));
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
    }
}
