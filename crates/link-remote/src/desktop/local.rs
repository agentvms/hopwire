// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Computer side of `desktop`: a loopback listener the browser talks to, and a loopback UDP socket for the
//! picture. Nothing else is opened, nothing listens beyond 127.0.0.1.
//!
//! Every connection must pass the local guard before a byte goes to the machine: the right `Host`
//! (DNS rebinding), a same-origin `Origin` when there is one, and the session cookie. The cookie is handed
//! out once, in exchange for the one-time secret in the address `avr desktop` prints.
//!
//! One browser connection is one request (the head is sent on with `Connection: close`), except
//! upgrades (WebSocket) which pass through as bytes. The one reply that is read and changed is the
//! answer to `POST /offer`: its candidates are replaced by this computer's loopback UDP socket, whose
//! datagrams ride a `desktop` media stream, so the picture never goes around Link.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_core::msg::{self, MsgReceiver, MsgSender};
use link_core::Stream;
use rand::RngExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;

use super::http::{self, Head};
use super::{pump_media, sdp, MediaStats, Msg};
use crate::proto::PIECE;

/// Name of the session cookie.
pub const COOKIE: &str = "avrdesk";
/// Path prefix of the one-time entry address.
pub const ENTRY: &str = "/avr-desktop/";

/// Wait for a browser's request head.
const HEAD_WAIT: Duration = Duration::from_secs(30);
/// Wait for the machine to answer an open.
const OPEN_WAIT: Duration = Duration::from_secs(15);
/// Wait for the whole `/offer` exchange.
const OFFER_WAIT: Duration = Duration::from_secs(20);
/// Wait for the machine to come online for the first open (it may be waking).
const PROBE_WAIT: Duration = Duration::from_secs(40);
const MAX_OFFER: usize = 1024 * 1024;
const MAX_CONNS: usize = 256;

pub type OpenFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Stream, String>> + Send>> + Send + Sync>;

pub struct Options {
    /// Opens a fresh `desktop` stream on the machine (waits for the machine, with its own deadline).
    pub open: OpenFn,
    /// What to tell the person (one line each; repeats are held back).
    pub log: Arc<dyn Fn(String) + Send + Sync>,
    /// The program's name as a person types it, for the lines that name a command ("<bin> desktop").
    pub bin: String,
}

struct Media {
    task: JoinHandle<()>,
}
impl Drop for Media {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Inner {
    opts: Options,
    port: u16,
    entry_secret: String,
    entry_used: AtomicBool,
    cookie: String,
    media: Mutex<Option<Media>>,
    stats: Arc<MediaStats>,
    udp: Mutex<Vec<SocketAddr>>,
    last_log: Mutex<Option<(String, Instant)>>,
    live: std::sync::atomic::AtomicUsize,
}

pub struct Local {
    inner: Arc<Inner>,
    addr: SocketAddr,
    accept: JoinHandle<()>,
}

fn token() -> String {
    format!("{:032x}", rand::rng().random::<u128>())
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

impl Local {
    /// Listen on `127.0.0.1:<any port>`.
    pub async fn start(opts: Options) -> io::Result<Local> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let inner = Arc::new(Inner {
            opts,
            port: addr.port(),
            entry_secret: token(),
            entry_used: AtomicBool::new(false),
            cookie: token(),
            media: Mutex::new(None),
            stats: Arc::default(),
            udp: Mutex::new(Vec::new()),
            last_log: Mutex::new(None),
            live: Default::default(),
        });
        let i2 = inner.clone();
        let accept = tokio::spawn(async move {
            loop {
                let Ok((sock, from)) = listener.accept().await else {
                    return;
                };
                if !from.ip().is_loopback() || i2.live.load(Ordering::Relaxed) >= MAX_CONNS {
                    continue;
                }
                i2.live.fetch_add(1, Ordering::Relaxed);
                let i3 = i2.clone();
                tokio::spawn(async move {
                    connection(&i3, sock).await;
                    i3.live.fetch_sub(1, Ordering::Relaxed);
                });
            }
        });
        Ok(Local {
            inner,
            addr,
            accept,
        })
    }

    /// The media pipe's counters (read-only).
    pub fn stats(&self) -> Arc<MediaStats> {
        self.inner.stats.clone()
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The address to open in a browser (valid once).
    pub fn url(&self) -> String {
        format!(
            "http://127.0.0.1:{}{ENTRY}{}",
            self.port(),
            self.inner.entry_secret
        )
    }

    /// The one-time secret (tests; never print or log it).
    pub fn entry_secret(&self) -> &str {
        &self.inner.entry_secret
    }

    /// Every socket this has opened so far, as bound: the TCP listener and each UDP media socket.
    pub fn sockets(&self) -> Vec<SocketAddr> {
        let mut v = vec![self.addr];
        v.extend(self.inner.udp.lock().unwrap().iter().copied());
        v
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        self.accept.abort();
        self.inner.media.lock().unwrap().take();
    }
}

impl Inner {
    fn say(&self, line: String) {
        let mut last = self.last_log.lock().unwrap();
        if let Some((l, at)) = last.as_ref() {
            if *l == line && at.elapsed() < Duration::from_secs(10) {
                return;
            }
        }
        *last = Some((line.clone(), Instant::now()));
        (self.opts.log)(line);
    }

    fn words_closed(&self, on_purpose: bool) -> String {
        if on_purpose {
            "the machine went away (stopped or restarting)".into()
        } else {
            "lost the connection to the machine (it may have stopped or restarted)".into()
        }
    }

    /// A new stream, with the machine's `Ready` (or its refusal in words).
    async fn open(&self, first: Msg) -> Result<(Arc<MsgSender>, MsgReceiver), String> {
        let stream = tokio::time::timeout(OPEN_WAIT, (self.opts.open)())
            .await
            .map_err(|_| "no answer from the machine".to_string())??;
        let (tx, mut rx) = msg::split(stream);
        let tx = Arc::new(tx);
        // A machine that does not know the channel closes it at once, and under load that can beat our first
        // write: a failed write on a channel we just opened is the same answer as a close with no reply.
        let answer = match tx.send(&first.encode()).await {
            Ok(()) => tokio::time::timeout(OPEN_WAIT, rx.recv()).await,
            Err(_) => Ok(None),
        };
        match answer {
            Ok(Some(raw)) => match Msg::decode(&raw) {
                Some(Msg::Ready) => Ok((tx, rx)),
                Some(Msg::Failed(t)) => Err(t),
                _ => Err("the machine answered something unexpected".into()),
            },
            Ok(None) => {
                let on_purpose =
                    crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await;
                Err(crate::connect::gone_words(false, on_purpose, "desktop"))
            }
            Err(_) => Err("no answer from the machine".into()),
        }
    }
}

async fn deny(sock: &mut TcpStream, why: &str) {
    http::respond(sock, 403, &[], &http::page("Not allowed", why)).await;
}

async fn bad_gateway(i: &Inner, sock: &mut TcpStream, why: &str) {
    i.say(format!("{} desktop: {why}", i.opts.bin));
    http::respond(
        sock,
        502,
        &[],
        &http::page("The desktop cannot be reached", why),
    )
    .await;
}

async fn connection(i: &Arc<Inner>, mut sock: TcpStream) {
    let _ = sock.set_nodelay(true);
    let Ok((raw, rest)) = http::read_head(&mut sock, HEAD_WAIT).await else {
        return;
    };
    let Some(head) = Head::parse(&raw) else {
        http::respond(&mut sock, 400, &[], &http::page("Bad request", "not HTTP")).await;
        return;
    };
    let Some((method, target)) = head.request() else {
        http::respond(&mut sock, 400, &[], &http::page("Bad request", "not HTTP")).await;
        return;
    };
    let (method, target) = (method.to_string(), target.to_string());
    // The guard. Nothing below this point runs, and nothing is forwarded, unless it passes.
    if head.one("host") != Some(format!("127.0.0.1:{}", i.port).as_str()) {
        deny(
            &mut sock,
            &format!(
                "This address only works as 127.0.0.1 on the port {} printed.",
                i.opts.bin
            ),
        )
        .await;
        return;
    }
    if let Some(o) = head.all("origin").first() {
        if *o != format!("http://127.0.0.1:{}", i.port) {
            deny(&mut sock, "Requests from other pages are not accepted.").await;
            return;
        }
    }
    if let Some(secret) = target.strip_prefix(ENTRY) {
        if method == "GET"
            && same(secret, &i.entry_secret)
            && !i.entry_used.swap(true, Ordering::SeqCst)
        {
            let cookie = format!("{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/", i.cookie);
            http::respond(
                &mut sock,
                303,
                &[("Location", "/"), ("Set-Cookie", &cookie)],
                "",
            )
            .await;
        } else {
            deny(
                &mut sock,
                &format!(
                    "This address was already used. Run `{} desktop` again for a new one.",
                    i.opts.bin
                ),
            )
            .await;
        }
        return;
    }
    let has_cookie = head.all("cookie").iter().any(|h| {
        h.split(';').any(|p| {
            p.trim()
                .strip_prefix(COOKIE)
                .and_then(|v| v.strip_prefix('='))
                .is_some_and(|v| same(v, &i.cookie))
        })
    });
    if !has_cookie {
        deny(
            &mut sock,
            &format!(
                "Open the address `{} desktop` printed, in this browser.",
                i.opts.bin
            ),
        )
        .await;
        return;
    }
    let path = target.split('?').next().unwrap_or("");
    if method == "POST" && path == "/offer" {
        offer(i, sock, head, rest).await;
    } else {
        passthrough(i, sock, head, rest).await;
    }
}

/// Any other request: its head (changed as `Head::forwarded` says), then bytes both ways.
async fn passthrough(i: &Arc<Inner>, mut sock: TcpStream, head: Head, rest: Vec<u8>) {
    let (tx, rx) = match i.open(Msg::OpenHttp).await {
        Ok(p) => p,
        Err(why) => return bad_gateway(i, &mut sock, &why).await,
    };
    let mut first = head.forwarded(COOKIE, &[]);
    first.extend_from_slice(&rest);
    for piece in first.chunks(PIECE) {
        if tx.send(&Msg::Data(piece.to_vec()).encode()).await.is_err() {
            return bad_gateway(i, &mut sock, "lost the connection to the machine").await;
        }
    }
    // The pipe ends when the desktop closes (its `Eof`) or the stream drops. An end without `Eof` is the
    // machine going away.
    let (mut r, mut w) = sock.into_split();
    let up = {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; PIECE];
            loop {
                match r.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(&Msg::Eof.encode()).await;
                        return;
                    }
                    Ok(n) => {
                        if tx
                            .send(&Msg::Data(buf[..n].to_vec()).encode())
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        })
    };
    let mut rx = rx;
    let mut clean = false;
    while let Some(raw) = rx.recv().await {
        match Msg::decode(&raw) {
            Some(Msg::Data(b)) => {
                if w.write_all(&b).await.is_err() {
                    clean = true; // the browser left; not the machine's doing
                    break;
                }
            }
            Some(Msg::Eof) => {
                clean = true;
                break;
            }
            _ => {}
        }
    }
    up.abort();
    if !clean {
        let on_purpose = crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await;
        i.say(format!(
            "{} desktop: {}",
            i.opts.bin,
            i.words_closed(on_purpose)
        ));
    }
    let _ = w.shutdown().await;
}

/// `POST /offer`: send it on, read the whole answer, make its candidate the loopback socket, answer.
async fn offer(i: &Arc<Inner>, mut sock: TcpStream, head: Head, mut body: Vec<u8>) {
    let chunked = head
        .all("transfer-encoding")
        .iter()
        .any(|v| v.to_ascii_lowercase().contains("chunked"));
    let len = head
        .one("content-length")
        .and_then(|v| v.parse::<usize>().ok());
    let (Some(len), false) = (len, chunked) else {
        http::respond(
            &mut sock,
            400,
            &[],
            &http::page("Bad request", "the offer has no length"),
        )
        .await;
        return;
    };
    if len > MAX_OFFER {
        http::respond(
            &mut sock,
            413,
            &[],
            &http::page("Too large", "the offer is too large"),
        )
        .await;
        return;
    }
    let work = async {
        while body.len() < len {
            let mut buf = vec![0u8; (len - body.len()).min(PIECE)];
            let n = sock.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("the browser stopped sending".to_string());
            }
            body.extend_from_slice(&buf[..n]);
        }
        body.truncate(len);
        exchange(i, &head, &body).await
    };
    match tokio::time::timeout(OFFER_WAIT, work).await {
        Ok(Ok(reply)) => {
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                let _ = sock.write_all(&reply).await;
                let _ = sock.shutdown().await;
            })
            .await;
        }
        Ok(Err(why)) => bad_gateway(i, &mut sock, &why).await,
        Err(_) => bad_gateway(i, &mut sock, "no answer from the machine").await,
    }
}

/// The offer to the desktop and the rewritten answer back, as the bytes to send the browser.
async fn exchange(i: &Arc<Inner>, head: &Head, body: &[u8]) -> Result<Vec<u8>, String> {
    let (tx, mut rx) = i.open(Msg::OpenHttp).await?;
    let mut first = head.forwarded(COOKIE, &[]);
    first.extend_from_slice(body);
    for piece in first.chunks(PIECE) {
        tx.send(&Msg::Data(piece.to_vec()).encode())
            .await
            .map_err(|_| "lost the connection to the machine".to_string())?;
    }
    // No half-close here: some servers treat the end of the request as the end of the connection. The head asks
    // for `Connection: close`, so the desktop's own close ends the reply.
    let mut raw = Vec::new();
    loop {
        let Some(m) = rx.recv().await else {
            let on_purpose = crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await;
            return Err(i.words_closed(on_purpose));
        };
        match Msg::decode(&m) {
            Some(Msg::Data(b)) => {
                raw.extend_from_slice(&b);
                if raw.len() > MAX_OFFER {
                    return Err("the desktop's reply is too large".into());
                }
            }
            Some(Msg::Eof) => break,
            _ => {}
        }
    }
    let end = http::find_end(&raw).ok_or("the desktop's reply is not valid HTTP")?;
    let reply_head = Head::parse(&raw[..end]).ok_or("the desktop's reply is not valid HTTP")?;
    if reply_head.status() != Some(200) {
        // the desktop said no: the browser hears it as it was said
        return Ok(raw);
    }
    let answer = http::response_body(&reply_head, &raw, end)?;
    let remote_port = sdp::body_port(&answer)?;
    // This computer's end of the picture: one loopback socket, replacing the previous viewer's.
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| format!("cannot open a media socket here: {e}"))?;
    let local = sock.local_addr().map_err(|e| e.to_string())?;
    let new_body = sdp::rewrite_body(&answer, local.port())?;
    let (mtx, mrx) = i.open(Msg::OpenMedia { port: remote_port }).await?;
    i.udp.lock().unwrap().push(local);
    let sock = Arc::new(sock);
    let stats = i.stats.clone();
    let task = tokio::spawn(async move {
        pump_media(sock, mtx, mrx, true, stats).await;
    });
    *i.media.lock().unwrap() = Some(Media { task });
    let mut out = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        new_body.len()
    );
    if let Some(ct) = reply_head.one("content-type") {
        out.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&new_body);
    Ok(bytes)
}

/// Ask the machine whether it has a desktop: opens an HTTP stream and waits for `Ready`.
pub async fn probe(open: &OpenFn) -> Result<(), String> {
    let stream = tokio::time::timeout(PROBE_WAIT, open())
        .await
        .map_err(|_| "no answer from the machine".to_string())??;
    let (tx, mut rx) = msg::split(stream);
    // A machine that does not know the channel closes it at once, and under load that can beat our first write:
    // a failed write on a channel we just opened is the same answer as a close with no reply.
    let answer = match tx.send(&Msg::OpenHttp.encode()).await {
        Ok(()) => tokio::time::timeout(OPEN_WAIT, rx.recv()).await,
        Err(_) => Ok(None),
    };
    match answer {
        Ok(Some(raw)) => match Msg::decode(&raw) {
            Some(Msg::Ready) => Ok(()),
            Some(Msg::Failed(t)) => Err(t),
            _ => Err("the machine answered something unexpected".into()),
        },
        Ok(None) => {
            let on_purpose = crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await;
            Err(crate::connect::gone_words(false, on_purpose, "desktop"))
        }
        Err(_) => Err("no answer from the machine".into()),
    }
}
