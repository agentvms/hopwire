// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The UDP socket of a direct attempt. It only ever hands QUIC datagrams from addresses of the
//! introduced peer: the offered candidates, plus any address that proves itself with a probe
//! carrying this attempt's secret token (the secret travelled inside the encrypted signalling).
//! Everything else is dropped before QUIC sees it, and counted.

use std::collections::HashSet;
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};

pub const MAGIC: &[u8; 9] = b"LINKPUNCH";
pub const TOKEN_LEN: usize = 16;
pub const PROBE_LEN: usize = MAGIC.len() + TOKEN_LEN;

pub fn probe(token: &[u8; TOKEN_LEN]) -> [u8; PROBE_LEN] {
    let mut p = [0u8; PROBE_LEN];
    p[..MAGIC.len()].copy_from_slice(MAGIC);
    p[MAGIC.len()..].copy_from_slice(token);
    p
}

/// Who may talk to this socket, shared with the code that runs the attempt.
pub struct Gate {
    allow: Mutex<HashSet<SocketAddr>>,
    token: [u8; TOKEN_LEN],
    /// Datagrams dropped because the source was not introduced (or a probe had the wrong token).
    pub dropped: AtomicU64,
    /// Valid probes received: proof that datagrams from the peer reach this socket.
    pub learned: AtomicU64,
    /// Test hook: drop everything in both directions, like a firewall rule.
    block: Arc<AtomicBool>,
}

impl Gate {
    pub fn new(
        introduced: impl IntoIterator<Item = SocketAddr>,
        token: [u8; TOKEN_LEN],
        block: Arc<AtomicBool>,
    ) -> Arc<Gate> {
        Arc::new(Gate {
            allow: Mutex::new(introduced.into_iter().collect()),
            token,
            dropped: AtomicU64::new(0),
            learned: AtomicU64::new(0),
            block,
        })
    }

    pub fn allows(&self, a: &SocketAddr) -> bool {
        self.allow.lock().unwrap().contains(a)
    }

    fn is_blocked(&self) -> bool {
        self.block.load(Ordering::Relaxed)
    }
}

pub struct FilterSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    gate: Arc<Gate>,
}

impl FilterSocket {
    pub fn new(inner: Arc<dyn AsyncUdpSocket>, gate: Arc<Gate>) -> Arc<FilterSocket> {
        Arc::new(FilterSocket { inner, gate })
    }
}

impl fmt::Debug for FilterSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FilterSocket")
    }
}

impl AsyncUdpSocket for FilterSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        if self.gate.is_blocked() {
            return Ok(()); // looks sent, goes nowhere
        }
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let r = self.inner.poll_recv(cx, bufs, meta);
        if let Poll::Ready(Ok(n)) = r {
            let blocked = self.gate.is_blocked();
            for (m, b) in meta.iter_mut().zip(bufs.iter()).take(n) {
                let data = &b[..m.len];
                let is_probe = data.len() >= PROBE_LEN && data.starts_with(MAGIC);
                // keep: QUIC may see it; count: it was a stranger (or a wrong probe)
                let (keep, stranger) = if blocked {
                    (false, false)
                } else if is_probe {
                    // A probe with our token proves the sender is the introduced peer.
                    let good = super::pin::ct_eq(&data[MAGIC.len()..PROBE_LEN], &self.gate.token);
                    if good {
                        self.gate.learned.fetch_add(1, Ordering::Relaxed);
                        self.gate.allow.lock().unwrap().insert(m.addr);
                    }
                    (false, !good) // a probe is never QUIC's business
                } else {
                    let ok = self.gate.allows(&m.addr);
                    (ok, !ok)
                };
                if stranger {
                    self.gate.dropped.fetch_add(1, Ordering::Relaxed);
                }
                if !keep {
                    m.len = 0; // an empty datagram is skipped by QUIC
                }
            }
        }
        r
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;

    struct T {
        filter: Arc<FilterSocket>,
        gate: Arc<Gate>,
        to: SocketAddr,
        _keep: Vec<UdpSocket>,
    }

    fn setup(introduced: Vec<SocketAddr>, token: [u8; 16]) -> T {
        let inner = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = inner.local_addr().unwrap();
        let rt = quinn::default_runtime().unwrap();
        let wrapped = rt.wrap_udp_socket(inner).unwrap();
        let gate = Gate::new(introduced, token, Arc::new(AtomicBool::new(false)));
        T {
            filter: FilterSocket::new(wrapped, gate.clone()),
            gate,
            to,
            _keep: vec![],
        }
    }

    /// Receive one datagram through the filter; the length QUIC would see (0 = dropped).
    async fn recv_len(f: &Arc<FilterSocket>) -> usize {
        let mut buf = vec![0u8; 2048];
        let mut meta = [RecvMeta::default()];
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            std::future::poll_fn(|cx| {
                let mut bufs = [IoSliceMut::new(&mut buf)];
                f.poll_recv(cx, &mut bufs, &mut meta)
            }),
        )
        .await
        .expect("a datagram")
        .unwrap();
        assert_eq!(n, 1);
        meta[0].len
    }

    #[tokio::test]
    async fn unintroduced_source_gets_nothing() {
        let friend = UdpSocket::bind("127.0.0.1:0").unwrap();
        let stranger = UdpSocket::bind("127.0.0.1:0").unwrap();
        let t = setup(vec![friend.local_addr().unwrap()], [7; 16]);
        stranger.send_to(b"\x40 quic-looking bytes", t.to).unwrap();
        assert_eq!(recv_len(&t.filter).await, 0);
        assert_eq!(t.gate.dropped.load(Ordering::Relaxed), 1);
        friend
            .send_to(b"\x40 from the introduced peer", t.to)
            .unwrap();
        assert!(recv_len(&t.filter).await > 0);
    }

    #[tokio::test]
    async fn probe_with_the_wrong_token_gets_nothing_and_the_right_one_introduces_the_sender() {
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let t = setup(vec![], [9; 16]);
        peer.send_to(&probe(&[1; 16]), t.to).unwrap();
        assert_eq!(recv_len(&t.filter).await, 0);
        peer.send_to(b"\x40 data", t.to).unwrap();
        assert_eq!(
            recv_len(&t.filter).await,
            0,
            "wrong probe must not introduce"
        );
        peer.send_to(&probe(&[9; 16]), t.to).unwrap();
        assert_eq!(recv_len(&t.filter).await, 0, "a probe is never passed on");
        assert!(t.gate.allows(&peer.local_addr().unwrap()));
        peer.send_to(b"\x40 data", t.to).unwrap();
        assert!(recv_len(&t.filter).await > 0);
    }

    #[tokio::test]
    async fn blocked_socket_drops_everything() {
        let friend = UdpSocket::bind("127.0.0.1:0").unwrap();
        let t = setup(vec![friend.local_addr().unwrap()], [7; 16]);
        t.gate.block.store(true, Ordering::SeqCst);
        friend.send_to(b"\x40 hello", t.to).unwrap();
        assert_eq!(recv_len(&t.filter).await, 0);
    }
}
