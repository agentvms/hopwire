#![allow(dead_code)]
// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A fake desktop on loopback (HTTP with a WebSocket echo, and a UDP echo socket), a machine configured to
//! reach it, and helpers to drive `link_remote::desktop::local::Local` the way a browser would.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_remote::desktop::local::{Local, OpenFn, Options};
use link_remote::desktop::DesktopConfig;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use super::*;

pub const PUBLIC: &str = "203.0.113.7";

pub struct FakeDesktop {
    pub http: SocketAddr,
    pub udp: SocketAddr,
    /// Connections the fake HTTP server accepted.
    pub conns: Arc<AtomicUsize>,
    /// Request heads it saw.
    pub heads: Arc<Mutex<Vec<String>>>,
    /// Source addresses its UDP socket saw.
    pub peers: Arc<Mutex<Vec<SocketAddr>>>,
    /// Datagrams its UDP socket got.
    pub datagrams: Arc<AtomicUsize>,
}

pub fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i.wrapping_mul(31) % 251) as u8).collect()
}

impl FakeDesktop {
    pub async fn start() -> FakeDesktop {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = l.local_addr().unwrap();
        let udp_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let udp = udp_sock.local_addr().unwrap();
        let conns = Arc::new(AtomicUsize::new(0));
        let heads = Arc::new(Mutex::new(Vec::new()));
        let peers = Arc::new(Mutex::new(Vec::new()));
        let datagrams = Arc::new(AtomicUsize::new(0));
        {
            let (conns, heads) = (conns.clone(), heads.clone());
            tokio::spawn(async move {
                loop {
                    let Ok((s, _)) = l.accept().await else { return };
                    conns.fetch_add(1, Ordering::SeqCst);
                    let heads = heads.clone();
                    tokio::spawn(serve(s, heads, udp.port()));
                }
            });
        }
        {
            let (peers, datagrams) = (peers.clone(), datagrams.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                loop {
                    let Ok((n, from)) = udp_sock.recv_from(&mut buf).await else {
                        return;
                    };
                    datagrams.fetch_add(1, Ordering::SeqCst);
                    peers.lock().unwrap().push(from);
                    let _ = udp_sock.send_to(&buf[..n], from).await;
                }
            });
        }
        FakeDesktop {
            http,
            udp,
            conns,
            heads,
            peers,
            datagrams,
        }
    }

    /// The machine's facts about this desktop.
    pub fn config(&self) -> DesktopConfig {
        DesktopConfig {
            http_port: self.http.port(),
            udp_range: self.udp.port()..=self.udp.port(),
            media_host: Some("127.0.0.1".parse().unwrap()),
        }
    }
}

async fn read_head(s: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(p + 4);
            return Some((String::from_utf8_lossy(&buf).into_owned(), rest));
        }
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn serve(mut s: TcpStream, heads: Arc<Mutex<Vec<String>>>, udp_port: u16) {
    let Some((head, mut rest)) = read_head(&mut s).await else {
        return;
    };
    heads.lock().unwrap().push(head.clone());
    let first = head.lines().next().unwrap_or("").to_string();
    let reply = |status: &str, body: &[u8]| {
        let mut v = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        v.extend_from_slice(body);
        v
    };
    if first.starts_with("GET /hello") {
        let _ = s
            .write_all(&reply("200 OK", b"hello from the desktop"))
            .await;
    } else if first.starts_with("GET /big") {
        let _ = s
            .write_all(&reply("200 OK", &pattern(3 * 1024 * 1024)))
            .await;
    } else if first.starts_with("GET /hang") {
        // started, never finished
        let _ = s
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial")
            .await;
        tokio::time::sleep(Duration::from_secs(600)).await;
    } else if first.starts_with("POST /echo") || first.starts_with("POST /offer") {
        let len = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        while rest.len() < len {
            let mut b = vec![0u8; len - rest.len()];
            let n = s.read(&mut b).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            rest.extend_from_slice(&b[..n]);
        }
        if first.starts_with("POST /offer") {
            let sdp = format!(
                "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 {PUBLIC}\r\na=ice-ufrag:UF\r\na=ice-pwd:PWPWPWPWPWPWPWPWPWPWPW\r\na=fingerprint:sha-256 AA:BB\r\na=candidate:1 1 udp 2130706431 {PUBLIC} {udp_port} typ host\r\n"
            );
            let body = serde_json::json!({"type": "answer", "sdp": sdp}).to_string();
            let _ = s.write_all(&reply("200 OK", body.as_bytes())).await;
        } else {
            let _ = s.write_all(&reply("200 OK", &rest)).await;
        }
    } else if first.starts_with("GET /ws") {
        // hand the head and what came with it to the WebSocket acceptor
        let prefixed = Prefixed::new(head.into_bytes(), s);
        if let Ok(mut ws) = tokio_tungstenite::accept_async(prefixed).await {
            use futures_util::{SinkExt, StreamExt};
            while let Some(Ok(m)) = ws.next().await {
                if m.is_close() {
                    break;
                }
                if ws.send(m).await.is_err() {
                    break;
                }
            }
        }
    } else {
        let _ = s.write_all(&reply("404 Not Found", b"no")).await;
    }
}

/// A stream that first yields `head` (already read) and then the socket.
pub struct Prefixed {
    head: std::io::Cursor<Vec<u8>>,
    s: TcpStream,
}
impl Prefixed {
    fn new(head: Vec<u8>, s: TcpStream) -> Self {
        Prefixed {
            head: std::io::Cursor::new(head),
            s,
        }
    }
}
impl tokio::io::AsyncRead for Prefixed {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let pos = self.head.position() as usize;
        let len = self.head.get_ref().len();
        if pos < len {
            let n = (len - pos).min(buf.remaining());
            let start = pos;
            buf.put_slice(&self.head.get_ref()[start..start + n]);
            self.head.set_position((pos + n) as u64);
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.s).poll_read(cx, buf)
    }
}
impl tokio::io::AsyncWrite for Prefixed {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        b: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.s).poll_write(cx, b)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.s).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.s).poll_shutdown(cx)
    }
}

/// A machine with a fake desktop, and a `Local` (what `avr desktop` runs) reaching it.
pub struct Setup {
    pub w: Arc<World>,
    pub fake: FakeDesktop,
    pub local: Local,
    /// What `avr desktop` would have printed for the person.
    pub log: Arc<Mutex<Vec<String>>>,
}

pub async fn setup(name: &str, direct: bool, live: Liveness) -> Setup {
    let fake = FakeDesktop::start().await;
    let cfg = fake.config();
    let w = Arc::new(if direct {
        build_direct(name, live, cfg).await
    } else {
        world_with(name, live, move |r| link_remote::serve_all_with(r, cfg)).await
    });
    let local = local_for(&w).await;
    Setup {
        w: w.clone(),
        fake,
        local: local.0,
        log: local.1,
    }
}

async fn build_direct(name: &str, live: Liveness, cfg: DesktopConfig) -> World {
    world_direct_with(name, live, move |r| link_remote::serve_all_with(r, cfg)).await
}

pub fn open_fn(w: &Arc<World>) -> OpenFn {
    let w = w.clone();
    Arc::new(move || {
        let w = w.clone();
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(8), async {
                w.client.wait_online().await;
                w.client
                    .open("desktop", false)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await
            .map_err(|_| "no answer from the machine".to_string())?
        })
    })
}

pub async fn local_for(w: &Arc<World>) -> (Local, Arc<Mutex<Vec<String>>>) {
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let l = log.clone();
    let local = Local::start(Options {
        open: open_fn(w),
        log: Arc::new(move |s| l.lock().unwrap().push(s)),
        bin: "tool".to_string(),
    })
    .await
    .unwrap();
    (local, log)
}

/// One raw HTTP exchange with the loopback listener: send `req`, read until the listener closes.
pub async fn raw(port: u16, req: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(req).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut out))
        .await
        .expect("the listener closed the connection")
        .ok();
    out
}

pub fn status(reply: &[u8]) -> u16 {
    String::from_utf8_lossy(reply)
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

pub fn body(reply: &[u8]) -> &[u8] {
    let p = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(0);
    &reply[p..]
}

pub fn get(port: u16, path: &str, extra: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\n").into_bytes()
}

/// Do what a browser does with the printed address: the cookie it ends up holding.
pub async fn sign_in(local: &Local) -> String {
    let port = local.port();
    let path = format!(
        "{}{}",
        link_remote::desktop::local::ENTRY,
        local.entry_secret()
    );
    let r = raw(port, &get(port, &path, "")).await;
    assert_eq!(status(&r), 303, "{}", String::from_utf8_lossy(&r));
    let text = String::from_utf8_lossy(&r).into_owned();
    let line = text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .expect("a cookie");
    assert!(
        line.contains("HttpOnly") && line.contains("SameSite=Strict"),
        "{line}"
    );
    line["set-cookie:".len()..]
        .trim()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}
