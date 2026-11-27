// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The little HTTP that the computer's loopback listener has to understand: one request head (to check
//! it and to ask for `Connection: close`), a buffered `/offer` reply, and small fixed answers.
//! Everything else the browser and the desktop say to each other passes through as bytes.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest request head accepted.
pub const MAX_HEAD: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Head {
    pub first_line: String,
    pub headers: Vec<(String, String)>,
}

impl Head {
    pub fn parse(raw: &[u8]) -> Option<Head> {
        let text = std::str::from_utf8(raw).ok()?;
        let mut lines = text.split("\r\n");
        let first_line = lines.next()?.to_string();
        if first_line.is_empty() {
            return None;
        }
        let mut headers = Vec::new();
        for l in lines {
            if l.is_empty() {
                continue;
            }
            let (k, v) = l.split_once(':')?;
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
        Some(Head {
            first_line,
            headers,
        })
    }

    /// All values of a header (names are case-insensitive).
    pub fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// The header's value when it appears exactly once.
    pub fn one(&self, name: &str) -> Option<&str> {
        match self.all(name).as_slice() {
            [v] => Some(v),
            _ => None,
        }
    }

    /// `(method, target)` of a request line `METHOD target HTTP/1.x`.
    pub fn request(&self) -> Option<(&str, &str)> {
        let mut p = self.first_line.split(' ');
        let (m, t, v) = (p.next()?, p.next()?, p.next()?);
        (v.starts_with("HTTP/1.") && p.next().is_none()).then_some((m, t))
    }

    /// Status code of a response line `HTTP/1.x 200 OK`.
    pub fn status(&self) -> Option<u16> {
        self.first_line.split(' ').nth(1)?.parse().ok()
    }

    pub fn is_upgrade(&self) -> bool {
        self.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("upgrade"))
    }

    /// The head as sent on: the guard cookie removed (the desktop never sees it) and, unless the request
    /// upgrades the connection, `Connection: close` so one connection carries one request and the
    /// byte pipe never has to find where a request ends.
    pub fn forwarded(&self, cookie_name: &str, extra: &[(&str, String)]) -> Vec<u8> {
        let upgrade = self.is_upgrade();
        let mut out = format!("{}\r\n", self.first_line);
        for (k, v) in &self.headers {
            let lk = k.to_ascii_lowercase();
            if !upgrade
                && matches!(
                    lk.as_str(),
                    "connection" | "keep-alive" | "proxy-connection"
                )
            {
                continue;
            }
            if lk == "cookie" {
                let kept: Vec<&str> = v
                    .split(';')
                    .map(str::trim)
                    .filter(|p| {
                        !p.is_empty() && p.split('=').next().map(str::trim) != Some(cookie_name)
                    })
                    .collect();
                if !kept.is_empty() {
                    out.push_str(&format!("{k}: {}\r\n", kept.join("; ")));
                }
                continue;
            }
            if extra.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
                continue;
            }
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        for (k, v) in extra {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        if !upgrade {
            out.push_str("Connection: close\r\n");
        }
        out.push_str("\r\n");
        out.into_bytes()
    }
}

pub fn find_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// Read until the end of a head. Returns the head (with its blank line) and any bytes read past it.
pub async fn read_head(
    r: &mut (impl AsyncRead + Unpin),
    wait: Duration,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let work = async {
        loop {
            if let Some(end) = find_end(&buf) {
                let rest = buf.split_off(end);
                return Ok((buf, rest));
            }
            if buf.len() > MAX_HEAD {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "head too large"));
            }
            let n = r.read(&mut chunk).await?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    };
    tokio::time::timeout(wait, work)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// A short, fixed answer; the connection closes after it.
pub async fn respond(
    w: &mut (impl AsyncWrite + Unpin),
    status: u16,
    extra: &[(&str, &str)],
    body: &str,
) {
    let reason = match status {
        200 => "OK",
        303 => "See Other",
        400 => "Bad Request",
        403 => "Forbidden",
        413 => "Payload Too Large",
        _ => "Bad Gateway",
    };
    let mut out = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in extra {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!(
        "Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        let _ = w.write_all(out.as_bytes()).await;
        let _ = w.shutdown().await;
    })
    .await;
}

/// A page for people: what went wrong and what to do about it.
pub fn page(title: &str, text: &str) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        "<!doctype html><meta charset=utf-8><title>{t}</title><body style=\"font:16px system-ui;margin:3em auto;max-width:34em\"><h1>{t}</h1><p>{x}</p>",
        t = esc(title),
        x = esc(text)
    )
}

/// The body of a buffered response, de-chunked. `head_len` is where the body starts in `raw`.
pub fn response_body(head: &Head, raw: &[u8], head_len: usize) -> Result<Vec<u8>, String> {
    let body = &raw[head_len..];
    let chunked = head
        .all("transfer-encoding")
        .iter()
        .any(|v| v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        return dechunk(body);
    }
    if let Some(n) = head
        .one("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        if body.len() < n {
            return Err("the desktop's reply ended early".into());
        }
        return Ok(body[..n].to_vec());
    }
    Ok(body.to_vec())
}

fn dechunk(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "the desktop's reply is not valid HTTP".to_string();
    let mut out = Vec::new();
    loop {
        let eol = b.windows(2).position(|w| w == b"\r\n").ok_or_else(bad)?;
        let size_text = std::str::from_utf8(&b[..eol]).map_err(|_| bad())?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let n = usize::from_str_radix(size_text, 16).map_err(|_| bad())?;
        b = &b[eol + 2..];
        if n == 0 {
            return Ok(out);
        }
        if b.len() < n + 2 {
            return Err("the desktop's reply ended early".into());
        }
        out.extend_from_slice(&b[..n]);
        b = &b[n + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_drops_the_guard_cookie_and_asks_for_close() {
        let h = Head::parse(
            b"GET /x HTTP/1.1\r\nHost: a\r\nCookie: avrdesk=s3; theme=dark\r\nConnection: keep-alive\r\n\r\n",
        )
        .unwrap();
        let out = String::from_utf8(h.forwarded("avrdesk", &[])).unwrap();
        assert!(out.contains("Cookie: theme=dark\r\n"));
        assert!(!out.contains("s3"));
        assert!(!out.contains("keep-alive"));
        assert!(out.contains("Connection: close\r\n"));
        let only = Head::parse(b"GET / HTTP/1.1\r\nCookie: avrdesk=s3\r\n\r\n").unwrap();
        assert!(!String::from_utf8(only.forwarded("avrdesk", &[]))
            .unwrap()
            .contains("Cookie"));
    }

    #[test]
    fn upgrade_requests_keep_their_connection_header() {
        let h =
            Head::parse(b"GET /ws HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
                .unwrap();
        let out = String::from_utf8(h.forwarded("avrdesk", &[])).unwrap();
        assert!(out.contains("Connection: Upgrade\r\n"));
        assert!(!out.contains("Connection: close"));
    }

    #[test]
    fn dechunks() {
        let raw = b"5\r\nhello\r\n6;x=1\r\n world\r\n0\r\n\r\n";
        assert_eq!(dechunk(raw).unwrap(), b"hello world");
        assert!(dechunk(b"zz\r\n").is_err());
        assert!(dechunk(b"5\r\nhe").is_err());
    }
}
