// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `desktop`: carry a machine's remote desktop (an HTTP page with a WebRTC picture) to a browser on the
//! computer, through the same signed-in connection as every other channel.
//!
//! Only the computer opens `desktop` streams, and only the machine's program registers the handler. The machine
//! decides every target: HTTP goes to `127.0.0.1:<http_port>` and media to the machine's own address on a
//! port inside `udp_range`, both from its own configuration. The computer names no address, only (for
//! media) a port that the machine checks against its range.
//!
//! Two kinds of stream, each one `link_core::msg` message stream:
//! * HTTP pipe: `OpenHttp`, then `Data`/`Eof` both ways (raw bytes of one browser connection).
//! * Media: `OpenMedia{port}`, then one `Data` per UDP datagram both ways.

mod http;
pub mod local;
pub mod sdp;

use std::net::{Ipv4Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use link_core::msg::{self, MsgReceiver, MsgSender};
use link_core::{Registry, Stream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, Semaphore};

use crate::proto::PIECE;

pub const DESKTOP: &str = "desktop";

/// How long the machine waits for the first message of a new stream.
const FIRST: Duration = Duration::from_secs(10);
/// How long the machine waits for its own desktop to accept a connection.
const CONNECT: Duration = Duration::from_secs(5);
/// Streams open at once on the machine (a page is a few dozen short connections; one viewer's media).
const MAX_HTTP: usize = 128;
const MAX_MEDIA: usize = 4;
/// Datagrams queued toward the stream before the oldest are dropped (UDP may lose them; a stalled
/// stream must never stall the socket or grow memory).
const QUEUE: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    // computer -> machine
    OpenHttp,
    OpenMedia { port: u16 },
    // both ways
    Data(Vec<u8>),
    Eof,
    // machine -> computer
    Ready,
    Failed(String),
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Msg::OpenHttp => vec![1],
            Msg::OpenMedia { port } => {
                let mut v = vec![2];
                v.extend_from_slice(&port.to_be_bytes());
                v
            }
            Msg::Data(b) => {
                let mut v = Vec::with_capacity(1 + b.len());
                v.push(4);
                v.extend_from_slice(b);
                v
            }
            Msg::Eof => vec![5],
            Msg::Ready => vec![101],
            Msg::Failed(t) => {
                let mut v = vec![102];
                v.extend_from_slice(t.as_bytes());
                v
            }
        }
    }

    pub fn decode(b: &[u8]) -> Option<Msg> {
        let (tag, rest) = b.split_first()?;
        Some(match (tag, rest) {
            (1, []) => Msg::OpenHttp,
            (2, [a, b]) => Msg::OpenMedia {
                port: u16::from_be_bytes([*a, *b]),
            },
            (4, d) => Msg::Data(d.to_vec()),
            (5, []) => Msg::Eof,
            (101, []) => Msg::Ready,
            (102, t) => Msg::Failed(String::from_utf8_lossy(t).into_owned()),
            _ => return None,
        })
    }
}

/// Read-only counters of one computer-side media pipe, for `avr desktop --stats` (the speed measurement,
/// `docs/desktop-speed.md`). Nothing here changes what is sent or when.
#[derive(Debug, Default)]
pub struct MediaStats {
    /// Datagrams and bytes that came from the machine and went out on the local UDP socket (the picture).
    in_dg: AtomicU64,
    in_bytes: AtomicU64,
    /// Datagrams and bytes that came from the browser's UDP socket and were handed to the stream (input, feedback).
    out_dg: AtomicU64,
    out_bytes: AtomicU64,
    /// The longest a datagram sat between arriving on the socket and being accepted by the stream, in microseconds.
    wait_max_us: AtomicU64,
    /// Datagrams thrown away because the queue toward the stream was full.
    dropped: AtomicU64,
    last: std::sync::Mutex<Option<(std::time::Instant, [u64; 4])>>,
}

impl MediaStats {
    /// One line for the period since the last call, `route` being the words of the route in use:
    /// `stats: route=platform in=12 dg/s 14000 B/s out=3 dg/s 400 B/s wait_max=2 ms dropped=0`.
    /// The longest wait is the longest since the last call. The first call counts from the start.
    pub fn line(&self, route: &str) -> String {
        let now = std::time::Instant::now();
        let cur = [
            self.in_dg.load(Ordering::Relaxed),
            self.in_bytes.load(Ordering::Relaxed),
            self.out_dg.load(Ordering::Relaxed),
            self.out_bytes.load(Ordering::Relaxed),
        ];
        let mut last = self.last.lock().unwrap();
        let (t0, before) = last.unwrap_or((now - Duration::from_secs(1), [0; 4]));
        *last = Some((now, cur));
        let secs = now.duration_since(t0).as_secs_f64().max(0.001);
        let per = |i: usize| ((cur[i].saturating_sub(before[i])) as f64 / secs).round() as u64;
        let wait_ms = self.wait_max_us.swap(0, Ordering::Relaxed).div_ceil(1000);
        format!(
            "stats: route={route} in={} dg/s {} B/s out={} dg/s {} B/s wait_max={wait_ms} ms dropped={}",
            per(0),
            per(1),
            per(2),
            per(3),
            self.dropped.load(Ordering::Relaxed)
        )
    }
}

async fn send(tx: &MsgSender, m: &Msg) -> link_core::Result<()> {
    tx.send(&m.encode()).await
}

/// What the machine knows about its own desktop. Never taken from the computer.
#[derive(Debug, Clone)]
pub struct DesktopConfig {
    /// The desktop's HTTP port on 127.0.0.1.
    pub http_port: u16,
    /// UDP ports the desktop's media may use.
    pub udp_range: RangeInclusive<u16>,
    /// The machine's own address that media is sent to. `None`: found from the machine's default route.
    pub media_host: Option<Ipv4Addr>,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        DesktopConfig {
            http_port: 8080,
            udp_range: 50000..=50100,
            media_host: None,
        }
    }
}

/// The machine's own primary IPv4 address: the source address its default route would use. Nothing is sent.
fn own_address() -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(a) if !a.is_unspecified() => Some(a),
        _ => None,
    }
}

/// Register the `desktop` channel. Handlers run only for sessions that passed the device check.
pub fn serve(registry: &Registry, cfg: DesktopConfig) {
    let cfg = Arc::new(cfg);
    let http = Arc::new(Semaphore::new(MAX_HTTP));
    let media = Arc::new(Semaphore::new(MAX_MEDIA));
    registry.handle(DESKTOP, move |stream| {
        tokio::spawn(handle(stream, cfg.clone(), http.clone(), media.clone()));
    });
}

async fn handle(
    stream: Stream,
    cfg: Arc<DesktopConfig>,
    http: Arc<Semaphore>,
    media: Arc<Semaphore>,
) {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let Ok(Some(first)) = tokio::time::timeout(FIRST, rx.recv()).await else {
        return;
    };
    match Msg::decode(&first) {
        Some(Msg::OpenHttp) => {
            let Ok(_permit) = http.try_acquire() else {
                let _ = send(&tx, &Msg::Failed("too many desktop connections".into())).await;
                return;
            };
            let target = SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.http_port));
            let tcp = match tokio::time::timeout(CONNECT, TcpStream::connect(target)).await {
                Ok(Ok(t)) => t,
                _ => {
                    let _ = send(
                        &tx,
                        &Msg::Failed(format!(
                            "this machine has no desktop (nothing answers on its port {})",
                            cfg.http_port
                        )),
                    )
                    .await;
                    return;
                }
            };
            let _ = tcp.set_nodelay(true);
            if send(&tx, &Msg::Ready).await.is_err() {
                return;
            }
            pipe_tcp(tcp, tx, rx).await;
        }
        Some(Msg::OpenMedia { port }) => {
            if !cfg.udp_range.contains(&port) {
                let _ = send(
                    &tx,
                    &Msg::Failed(format!(
                        "refused: media port {port} is outside the desktop's range {}-{}",
                        cfg.udp_range.start(),
                        cfg.udp_range.end()
                    )),
                )
                .await;
                return;
            }
            let Ok(_permit) = media.try_acquire() else {
                let _ = send(&tx, &Msg::Failed("too many desktop viewers".into())).await;
                return;
            };
            let Some(host) = cfg.media_host.or_else(own_address) else {
                let _ = send(
                    &tx,
                    &Msg::Failed("cannot find this machine's own address".into()),
                )
                .await;
                return;
            };
            // Bound to loopback and connected to the machine's own address: the kernel routes it through
            // `lo`, the desktop sees a peer on the machine, and nothing new listens on the public side.
            let sock = match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await {
                Ok(s) => s,
                Err(e) => {
                    let _ = send(
                        &tx,
                        &Msg::Failed(format!("cannot open a media socket: {e}")),
                    )
                    .await;
                    return;
                }
            };
            if let Err(e) = sock.connect((host, port)).await {
                let _ = send(
                    &tx,
                    &Msg::Failed(format!("cannot reach the desktop's media: {e}")),
                )
                .await;
                return;
            }
            if send(&tx, &Msg::Ready).await.is_err() {
                return;
            }
            pump_media(Arc::new(sock), tx, rx, false, Arc::default()).await;
        }
        _ => {
            let _ = send(&tx, &Msg::Failed("unknown request".into())).await;
        }
    }
}

/// Bytes both ways between a TCP connection and a stream until either side is done.
/// The stream's `Eof` half-closes the connection; the connection's end sends `Eof` and ends the pipe.
pub(crate) async fn pipe_tcp(tcp: TcpStream, tx: Arc<MsgSender>, rx: MsgReceiver) {
    pipe(tcp, tx, rx, false).await
}

/// Like `pipe_tcp`, but a half-closed connection keeps receiving: the pipe ends when both directions have
/// said `Eof` (or the stream or connection is gone). What a port forward needs: a client that sends its
/// request, closes its writing side and waits for the whole reply.
pub(crate) async fn pipe_tcp_both<S>(tcp: S, tx: Arc<MsgSender>, rx: MsgReceiver)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    pipe(tcp, tx, rx, true).await
}

async fn pipe<S>(tcp: S, tx: Arc<MsgSender>, mut rx: MsgReceiver, both: bool)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    let (mut r, mut w) = tokio::io::split(tcp);
    let up = {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; PIECE];
            loop {
                match r.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        let _ = send(&tx, &Msg::Eof).await;
                        return;
                    }
                    Ok(n) => {
                        if send(&tx, &Msg::Data(buf[..n].to_vec())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        })
    };
    let (eof_tx, mut eof_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let down = async {
        while let Some(raw) = rx.recv().await {
            match Msg::decode(&raw) {
                Some(Msg::Data(b)) => {
                    if w.write_all(&b).await.is_err() {
                        return false;
                    }
                }
                Some(Msg::Eof) => {
                    let _ = w.shutdown().await;
                    if both {
                        // Keep reading: the stream's closure must still be seen while the reply is awaited.
                        let _ = eof_tx.send(());
                    }
                }
                _ => {}
            }
        }
        false
    };
    tokio::pin!(down);
    let mut up = up;
    if !both {
        tokio::select! {
            _ = &mut up => {}
            _ = &mut down => { up.abort(); }
        }
        return;
    }
    // Both ways: the pipe ends when both directions have said `Eof`, or as soon as the stream is gone
    // (closed, session lost, or a write error), even while the reply is still awaited.
    let (mut up_done, mut eof_seen) = (false, false);
    while !(up_done && eof_seen) {
        tokio::select! {
            _ = &mut up, if !up_done => up_done = true,
            Some(()) = eof_rx.recv(), if !eof_seen => eof_seen = true,
            _ = &mut down => break,
        }
    }
    up.abort();
}

/// UDP datagrams both ways between a socket and a stream, one `Data` message each. Datagrams that
/// cannot be queued are dropped (it is UDP); the socket is never blocked by the stream. With `learn`
/// the socket is not connected: replies go to the last loopback address a datagram came from.
pub(crate) async fn pump_media(
    sock: Arc<UdpSocket>,
    tx: Arc<MsgSender>,
    mut rx: MsgReceiver,
    learn: bool,
    stats: Arc<MediaStats>,
) {
    let (q_tx, mut q_rx) = mpsc::channel::<(Vec<u8>, std::time::Instant)>(QUEUE);
    let peer: Arc<std::sync::Mutex<Option<SocketAddr>>> = Arc::default();
    let reader = {
        let (sock, peer, stats) = (sock.clone(), peer.clone(), stats.clone());
        async move {
            let mut buf = vec![0u8; 65536];
            loop {
                match sock.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        if learn {
                            if !from.ip().is_loopback() {
                                continue; // only this computer's own programs may feed the pipe
                            }
                            *peer.lock().unwrap() = Some(from);
                        }
                        if q_tx
                            .try_send((buf[..n].to_vec(), std::time::Instant::now()))
                            .is_err()
                        {
                            stats.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    // an ICMP "port unreachable" from a connected socket: the other end is not up yet
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    Err(_) => return,
                }
            }
        }
    };
    let sender = {
        let (tx, stats) = (tx.clone(), stats.clone());
        async move {
            while let Some((d, queued)) = q_rx.recv().await {
                let n = d.len() as u64;
                if send(&tx, &Msg::Data(d)).await.is_err() {
                    return;
                }
                stats.out_dg.fetch_add(1, Ordering::Relaxed);
                stats.out_bytes.fetch_add(n, Ordering::Relaxed);
                stats
                    .wait_max_us
                    .fetch_max(queued.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    };
    let writer = {
        let (sock, stats) = (sock.clone(), stats.clone());
        async move {
            while let Some(raw) = rx.recv().await {
                if let Some(Msg::Data(d)) = Msg::decode(&raw) {
                    stats.in_dg.fetch_add(1, Ordering::Relaxed);
                    stats.in_bytes.fetch_add(d.len() as u64, Ordering::Relaxed);
                    let r = if learn {
                        let to = *peer.lock().unwrap();
                        match to {
                            Some(a) => sock.send_to(&d, a).await.map(|_| ()),
                            None => Ok(()),
                        }
                    } else {
                        sock.send(&d).await.map(|_| ())
                    };
                    if let Err(e) = r {
                        if e.kind() != std::io::ErrorKind::ConnectionRefused {
                            return;
                        }
                    }
                }
            }
        }
    };
    // All three are plain futures of this one: finishing or being cancelled drops them together,
    // which closes the socket and releases the sender.
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
        _ = sender => {}
    }
}

#[cfg(test)]
mod stats_tests {
    use super::*;

    #[test]
    fn stats_line_has_the_shape_the_measure_script_parses() {
        let s = MediaStats::default();
        s.in_dg.store(10, Ordering::Relaxed);
        s.in_bytes.store(12000, Ordering::Relaxed);
        s.wait_max_us.store(2500, Ordering::Relaxed);
        s.dropped.store(1, Ordering::Relaxed);
        let l = s.line("platform (direct failed: x)");
        assert!(
            l.starts_with("stats: route=platform (direct failed: x) in="),
            "{l}"
        );
        assert!(
            l.contains(" dg/s ") && l.contains(" B/s out=0 dg/s 0 B/s wait_max=3 ms dropped=1"),
            "{l}"
        );
        // the wait is reported once, then starts over
        assert!(s.line("platform").contains("wait_max=0 ms"));
    }
}
