// SPDX-License-Identifier: GPL-3.0-only
//! IMAP COMPRESS=DEFLATE (RFC 4978): everything after signing in travels compressed, when the server
//! offers it (Gmail, Fastmail, Dovecot and most others). Lists and messages are several times smaller.

use std::pin::Pin;
use std::task::{Context, Poll};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::net::Wire;

pub struct Deflate {
    inner: Wire,
    de: Decompress,
    co: Compress,
    /// Compressed bytes read from the server, not yet inflated.
    raw: Vec<u8>,
    raw_pos: usize,
    /// Inflated bytes not yet handed out.
    plain: Vec<u8>,
    plain_pos: usize,
    /// Compressed bytes waiting to be written.
    out: Vec<u8>,
    out_pos: usize,
    eof: bool,
}

impl Deflate {
    pub fn new(inner: Wire) -> Self {
        Self {
            inner,
            de: Decompress::new(false),
            co: Compress::new(Compression::new(5), false),
            raw: Vec::new(),
            raw_pos: 0,
            plain: Vec::new(),
            plain_pos: 0,
            out: Vec::new(),
            out_pos: 0,
            eof: false,
        }
    }

    fn compress(&mut self, data: &[u8], flush: FlushCompress) -> std::io::Result<()> {
        let mut input = data;
        loop {
            self.out.reserve(input.len() / 2 + 1024);
            let before_in = self.co.total_in();
            let len = self.out.len();
            let cap = self.out.capacity();
            self.out.resize(cap, 0);
            let before_out = self.co.total_out();
            let st = self.co.compress(input, &mut self.out[len..], flush).map_err(std::io::Error::other)?;
            let produced = (self.co.total_out() - before_out) as usize;
            self.out.truncate(len + produced);
            let used = (self.co.total_in() - before_in) as usize;
            input = &input[used..];
            if input.is_empty() && (produced < cap - len || st == Status::StreamEnd) {
                return Ok(());
            }
        }
    }

    fn poll_write_out(&mut self, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        while self.out_pos < self.out.len() {
            let n = match Pin::new(&mut self.inner).poll_write(cx, &self.out[self.out_pos..]) {
                Poll::Ready(Ok(n)) => n,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            };
            if n == 0 {
                return Poll::Ready(Err(std::io::ErrorKind::WriteZero.into()));
            }
            self.out_pos += n;
        }
        self.out.clear();
        self.out_pos = 0;
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for Deflate {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let me = self.get_mut();
        loop {
            if me.plain_pos < me.plain.len() {
                let n = (me.plain.len() - me.plain_pos).min(buf.remaining());
                buf.put_slice(&me.plain[me.plain_pos..me.plain_pos + n]);
                me.plain_pos += n;
                return Poll::Ready(Ok(()));
            }
            me.plain.clear();
            me.plain_pos = 0;
            if me.raw_pos < me.raw.len() {
                me.plain.resize(64 * 1024, 0);
                let bi = me.de.total_in();
                let bo = me.de.total_out();
                me.de.decompress(&me.raw[me.raw_pos..], &mut me.plain, FlushDecompress::Sync).map_err(std::io::Error::other)?;
                me.raw_pos += (me.de.total_in() - bi) as usize;
                let produced = (me.de.total_out() - bo) as usize;
                me.plain.truncate(produced);
                if me.raw_pos >= me.raw.len() {
                    me.raw.clear();
                    me.raw_pos = 0;
                }
                if produced > 0 {
                    continue;
                }
                if me.raw_pos < me.raw.len() {
                    // Input left but nothing produced: needs more input to go on.
                    let rest = me.raw.split_off(me.raw_pos);
                    me.raw = rest;
                    me.raw_pos = 0;
                }
            }
            if me.eof {
                return Poll::Ready(Ok(()));
            }
            let mut tmp = [0u8; 16 * 1024];
            let mut rb = ReadBuf::new(&mut tmp);
            match Pin::new(&mut me.inner).poll_read(cx, &mut rb) {
                Poll::Ready(Ok(())) => {
                    let got = rb.filled();
                    if got.is_empty() {
                        me.eof = true;
                        return Poll::Ready(Ok(()));
                    }
                    me.raw.extend_from_slice(got);
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl AsyncWrite for Deflate {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        let me = self.get_mut();
        // Don't let pending output grow without bound.
        if me.out.len() - me.out_pos > 256 * 1024 {
            match me.poll_write_out(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
        me.compress(buf, FlushCompress::None)?;
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let me = self.get_mut();
        if me.out_pos == 0 {
            me.compress(&[], FlushCompress::Sync)?;
        }
        match me.poll_write_out(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut me.inner).poll_flush(cx),
            other => other,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
