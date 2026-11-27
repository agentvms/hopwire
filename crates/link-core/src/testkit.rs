// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Test harness: a fake front door standing in for the platform's preview front door.
//! It demands the Bearer credential, forwards the WebSocket to the machine side, can answer
//! 503 + Retry-After like a stopped machine, and can drop or black-hole traffic to make the
//! computer vanish. Loopback only, port 0.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Forward,
    /// Stopped machine: plain 503 with this Retry-After (seconds).
    Unavailable(u64),
    /// Any other plain answer, with no body: 404 is a deleted machine, 403 a refused sign-in.
    Status(u16),
    /// New connections are accepted and never answered.
    BlackHole,
}

pub struct FrontDoor {
    addr: SocketAddr,
    mode: Arc<Mutex<Mode>>,
    backend: Arc<Mutex<SocketAddr>>,
    paused: Arc<AtomicBool>,
    conns: Arc<Mutex<Vec<JoinHandle<()>>>>,
    attempts: Arc<AtomicUsize>,
    pending: Arc<AtomicUsize>,
    peak_pending: Arc<AtomicUsize>,
    tap: Arc<Tap>,
    task: JoinHandle<()>,
}

impl FrontDoor {
    pub async fn start(credential: &str, backend: SocketAddr) -> FrontDoor {
        FrontDoor::start_on(([127, 0, 0, 1], 0).into(), credential, backend).await
    }

    /// Like `start`, listening on `bind` (the network-namespace test puts the door on a "public" address).
    pub async fn start_on(bind: SocketAddr, credential: &str, backend: SocketAddr) -> FrontDoor {
        let listener = TcpListener::bind(bind).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mode = Arc::new(Mutex::new(Mode::Forward));
        let backend = Arc::new(Mutex::new(backend));
        let paused = Arc::new(AtomicBool::new(false));
        let conns: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let attempts = Arc::new(AtomicUsize::new(0));
        let pending = Arc::new(AtomicUsize::new(0));
        let peak_pending = Arc::new(AtomicUsize::new(0));
        let tap = Arc::new(Tap::default());
        let want = format!("Bearer {credential}");
        let (m, b, p, c, a, pe, pk, tp) = (
            mode.clone(),
            backend.clone(),
            paused.clone(),
            conns.clone(),
            attempts.clone(),
            pending.clone(),
            peak_pending.clone(),
            tap.clone(),
        );
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                a.fetch_add(1, Ordering::SeqCst);
                let h = tokio::spawn(serve(
                    tcp,
                    want.clone(),
                    m.clone(),
                    b.clone(),
                    p.clone(),
                    pe.clone(),
                    pk.clone(),
                    tp.clone(),
                ));
                c.lock().unwrap().push(h);
            }
        });
        FrontDoor {
            addr,
            mode,
            backend,
            paused,
            conns,
            attempts,
            pending,
            peak_pending,
            tap,
            task,
        }
    }

    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    pub fn set_mode(&self, m: Mode) {
        *self.mode.lock().unwrap() = m;
    }

    /// Point at a different machine-side address (a restarted machine side).
    pub fn set_backend(&self, a: SocketAddr) {
        *self.backend.lock().unwrap() = a;
    }

    /// Traffic on open connections silently vanishes (a sleeping computer, a dead network).
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Ordering::SeqCst);
    }

    /// Cut every open connection (the computer's program was killed).
    pub fn kill_connections(&self) {
        for h in self.conns.lock().unwrap().drain(..) {
            h.abort();
        }
    }

    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    /// Bytes forwarded through the front door in both directions (after the HTTP head).
    pub fn bytes(&self) -> u64 {
        self.tap.bytes.load(Ordering::SeqCst)
    }

    /// The first 256 KiB of everything the front door forwarded: what an eavesdropper there sees.
    pub fn seen(&self) -> Vec<u8> {
        self.tap.seen.lock().unwrap().clone()
    }

    /// Most connection attempts that were open and unanswered at the same time.
    pub fn peak_pending(&self) -> usize {
        self.peak_pending.load(Ordering::SeqCst)
    }
}

impl Drop for FrontDoor {
    fn drop(&mut self) {
        self.task.abort();
        self.kill_connections();
    }
}

async fn read_head(tcp: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tcp.read(&mut chunk).await.ok()?;
        if n == 0 || buf.len() > 16 * 1024 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Some(buf)
}

async fn reply(tcp: &mut TcpStream, status: &str, extra: &str) {
    let _ = tcp
        .write_all(
            format!("HTTP/1.1 {status}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    mut tcp: TcpStream,
    want: String,
    mode: Arc<Mutex<Mode>>,
    backend: Arc<Mutex<SocketAddr>>,
    paused: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    tap: Arc<Tap>,
) {
    let now = pending.fetch_add(1, Ordering::SeqCst) + 1;
    peak.fetch_max(now, Ordering::SeqCst);
    let _guard = Guard(pending.clone());
    let m = *mode.lock().unwrap();
    if m == Mode::BlackHole {
        std::future::pending::<()>().await;
    }
    let Some(head) = read_head(&mut tcp).await else {
        return;
    };
    let text = String::from_utf8_lossy(&head).to_string();
    let auth = text
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("authorization")
                .then(|| v.trim().to_string())
        })
        .unwrap_or_default();
    if auth != want {
        reply(&mut tcp, "401 Unauthorized", "WWW-Authenticate: Basic\r\n").await;
        return;
    }
    if let Mode::Status(s) = m {
        let extra = if (301..=308).contains(&s) {
            "Location: https://platform.example/frp-auth/login\r\n"
        } else {
            ""
        };
        reply(&mut tcp, &format!("{s} Answer"), extra).await;
        return;
    }
    if let Mode::Unavailable(s) = m {
        reply(
            &mut tcp,
            "503 Service Unavailable",
            &format!("Retry-After: {s}\r\n"),
        )
        .await;
        return;
    }
    let target = *backend.lock().unwrap();
    let Ok(mut up) = TcpStream::connect(target).await else {
        reply(&mut tcp, "502 Bad Gateway", "").await;
        return;
    };
    if up.write_all(&head).await.is_err() {
        return;
    }
    // Established: from here the request is no longer "pending".
    drop(_guard);
    let (mut cr, mut cw) = tcp.into_split();
    let (mut ur, mut uw) = up.into_split();
    let p1 = paused.clone();
    let t1 = tap.clone();
    let a = async move {
        let mut b = [0u8; 16 * 1024];
        loop {
            let n = cr.read(&mut b).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            t1.tally(&b[..n]);
            if !p1.load(Ordering::SeqCst) && uw.write_all(&b[..n]).await.is_err() {
                break;
            }
        }
    };
    let b = async move {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = ur.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            tap.tally(&buf[..n]);
            if !paused.load(Ordering::SeqCst) && cw.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _ = a => {}, _ = b => {} }
}

struct Guard(Arc<AtomicUsize>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Tap {
    bytes: AtomicU64,
    seen: Mutex<Vec<u8>>,
}

impl Tap {
    fn tally(&self, data: &[u8]) {
        self.bytes.fetch_add(data.len() as u64, Ordering::SeqCst);
        let mut s = self.seen.lock().unwrap();
        let room = (256 * 1024usize).saturating_sub(s.len());
        s.extend_from_slice(&data[..data.len().min(room)]);
    }
}

/// A STUN binding responder on loopback port 0 (the fake "public" STUN server of tests).
pub async fn stun_responder() -> (SocketAddr, JoinHandle<()>) {
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    (addr, tokio::spawn(crate::stun::serve(sock)))
}
