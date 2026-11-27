// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Just enough HTTP/1.1 for the hub: read one request head (bounded, with a deadline), answer plainly, and hand a WebSocket
//! upgrade to tungstenite with the bytes already read put back in front. One request per connection; every answer closes it.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

/// A byte stream under a connection: a TCP socket or a TLS stream.
pub trait Rw: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Rw for T {}
pub type Io = Box<dyn Rw>;

/// A stream with bytes already read pushed back in front of it.
pub struct Prefixed {
    front: Vec<u8>,
    pos: usize,
    inner: Io,
}

impl Prefixed {
    pub fn new(front: Vec<u8>, inner: Io) -> Prefixed {
        Prefixed {
            front,
            pos: 0,
            inner,
        }
    }
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos < self.front.len() {
            let n = (self.front.len() - self.pos).min(buf.remaining());
            let (from, to) = (self.pos, self.pos + n);
            buf.put_slice(&self.front[from..to]);
            self.pos = to;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// One request head, parsed. The hub answers GET only and reads no body, so no query, length or body is kept.
#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub websocket: bool,
    /// Everything read so far: the head, and any bytes after it (at most `HEAD_LIMIT` plus one read).
    pub buffered: Vec<u8>,
}

const HEAD_LIMIT: usize = 8 * 1024;

/// Read the head of one request. `None`: the peer went away, sent rubbish, or was too slow or too big (the connection is just closed).
pub async fn read_request(io: &mut Io, deadline: Duration) -> Option<Request> {
    tokio::time::timeout(deadline, async {
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        loop {
            let mut headers = [httparse::EMPTY_HEADER; 32];
            let mut req = httparse::Request::new(&mut headers);
            match req.parse(&buf) {
                Ok(httparse::Status::Complete(_)) => {
                    let target = req.path?;
                    let path = target.split_once('?').map_or(target, |(p, _)| p);
                    let websocket = req
                        .headers
                        .iter()
                        .find(|h| h.name.eq_ignore_ascii_case("upgrade"))
                        .and_then(|h| std::str::from_utf8(h.value).ok())
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket"));
                    return Some(Request {
                        method: req.method?.to_string(),
                        path: path.to_string(),
                        websocket,
                        buffered: buf,
                    });
                }
                Ok(httparse::Status::Partial) => {}
                Err(_) => return None,
            }
            if buf.len() >= HEAD_LIMIT {
                return None;
            }
            let n = io.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    })
    .await
    .ok()?
}

/// Answer and close. `extra` is whole header lines the hub wrote itself (each ending \r\n), never anything from the peer.
pub async fn respond(io: &mut Io, status: u16, extra: &str, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let send = async {
        io.write_all(head.as_bytes()).await?;
        io.write_all(body).await?;
        io.flush().await?;
        io.shutdown().await
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), send).await;
}

/// A plain-words answer.
pub async fn say(io: &mut Io, status: u16, extra: &str, words: &str) {
    respond(
        io,
        status,
        extra,
        "text/plain; charset=utf-8",
        words.as_bytes(),
    )
    .await;
}
