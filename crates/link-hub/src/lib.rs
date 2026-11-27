// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! link-hub: the meeting point and relay anyone can run (`docs/hub.md`).
//!
//! - STUN on UDP (link-core's responder), so two programs learn their public address.
//! - `/relay/<id>/host` and `/relay/<id>/join`: two programs that dial out under the same rendezvous id are joined, and the hub copies
//!   their WebSocket messages. What passes is end-to-end encrypted between them (the Noise handshake of `docs/protocol.md`).
//! - `/v1/pair`: the short-lived pairing mailbox (`docs/mailbox.md`).
//!
//! Counts only: no identity is kept, nothing is written to disk (but the certificate cache of `--domain`), every wait has a deadline.

pub mod http;
pub mod mailbox;
pub mod relay;
pub mod state;
pub mod tls;
pub mod unit;

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

use crate::http::{read_request, say, Io, Request};
use crate::relay::Pending;
use crate::state::{AddrGuard, Hold, IdKey, Shared};
pub use crate::state::{Limits, Refusal, Snapshot};
pub use crate::tls::{AcmeSettings, TlsMode};

#[derive(Clone)]
pub struct HubConfig {
    /// Where the relay and the mailbox listen (TCP).
    pub bind: SocketAddr,
    pub tls: TlsMode,
    /// Where STUN answers (UDP). `None`: no STUN.
    pub stun: Option<SocketAddr>,
    pub limits: Limits,
}

impl HubConfig {
    /// Loopback, port 0, no TLS, STUN on loopback port 0: what a test starts.
    pub fn loopback() -> HubConfig {
        HubConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            tls: TlsMode::Plain,
            stun: Some(([127, 0, 0, 1], 0).into()),
            limits: Limits::default(),
        }
    }
}

pub struct Hub {
    addr: SocketAddr,
    stun: Option<SocketAddr>,
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

impl Hub {
    pub async fn start(cfg: HubConfig) -> std::io::Result<Hub> {
        let listener = TcpListener::bind(cfg.bind).await?;
        let addr = listener.local_addr()?;
        let (acceptor, acme_task) = tls::Acceptor::new(&cfg.tls)?;
        let shared = Shared::new(cfg.limits.clone());
        let mut tasks: Vec<JoinHandle<()>> = acme_task.into_iter().collect();

        let mut stun = None;
        if let Some(bind) = cfg.stun {
            let sock = tokio::net::UdpSocket::bind(bind).await?;
            stun = Some(sock.local_addr()?);
            let sh = shared.clone();
            tasks.push(tokio::spawn(link_core::stun::serve_with(sock, move |e| {
                use link_core::stun::Event;
                match e {
                    Event::Answered => sh.stats.stun_answered.fetch_add(1, Relaxed),
                    Event::Ignored => sh.stats.stun_ignored.fetch_add(1, Relaxed),
                    Event::SendFailed(_) => 0,
                };
            })));
        }

        let sh = shared.clone();
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                sh.sweep();
                sh.mailboxes.sweep();
            }
        }));

        let (sh, acceptor) = (shared.clone(), Arc::new(acceptor));
        let slots = Arc::new(Semaphore::new(cfg.limits.max_connections.max(1)));
        tasks.push(tokio::spawn(async move {
            // The connections belong to this task: aborting it (the hub dropped) drops the set and aborts every one of them.
            let mut conns = tokio::task::JoinSet::new();
            loop {
                while conns.try_join_next().is_some() {}
                let (tcp, peer) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => {
                        // out of descriptors or the like: do not spin
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                // The hub holds as many connections as it will; the rest are dropped at the door.
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    sh.stats.refused.fetch_add(1, Relaxed);
                    continue;
                };
                let (sh, acceptor) = (sh.clone(), acceptor.clone());
                conns.spawn(async move {
                    let _ = tcp.set_nodelay(true);
                    connection(sh, acceptor, tcp, peer.ip(), slot).await;
                });
            }
        }));
        Ok(Hub {
            addr,
            stun,
            shared,
            tasks,
        })
    }

    /// The TCP address the relay and mailbox answer on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stun_addr(&self) -> Option<SocketAddr> {
        self.stun
    }

    /// The hub's numbers (counts only).
    pub fn stats(&self) -> Snapshot {
        self.shared.snapshot()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn hex32(s: &str) -> Option<IdKey> {
    let id = link_core::RendezvousId::parse(s)?;
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&id.as_str()[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// The caller's address as the mailbox keeps its tries (an IPv6 address counts as its /64).
fn addr_key(ip: IpAddr) -> [u8; 16] {
    let mut k = [0u8; 16];
    match ip {
        IpAddr::V4(a) => {
            k[..4].copy_from_slice(&a.octets());
            k[15] = 4;
        }
        IpAddr::V6(a) => k[..8].copy_from_slice(&a.octets()[..8]),
    }
    k
}

async fn connection(
    sh: Arc<Shared>,
    acceptor: Arc<tls::Acceptor>,
    tcp: tokio::net::TcpStream,
    ip: IpAddr,
    slot: OwnedSemaphorePermit,
) {
    let counted = sh.count_address(ip);
    let head = sh.limits.head_timeout;
    let Ok(Some(mut io)) = tokio::time::timeout(head, acceptor.accept(tcp)).await else {
        return;
    };
    let Some(req) = read_request(&mut io, head).await else {
        return;
    };
    let addr = match counted {
        Ok(g) => g,
        Err(r) => return say(&mut io, r.status(), r.extra(), r.words()).await,
    };
    route(sh, io, req, ip, addr, slot).await;
}

/// `addr` and `slot` count this connection; a relayed connection hands them on with its socket.
async fn route(
    sh: Arc<Shared>,
    mut io: Io,
    req: Request,
    ip: IpAddr,
    addr: AddrGuard,
    slot: OwnedSemaphorePermit,
) {
    let path = req.path.clone();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if req.method != "GET" {
        return say(&mut io, 404, "", "Nothing here.").await;
    }
    match parts.as_slice() {
        [""] => {
            let words = format!("{}\n", link_core::version_line("link-hub"));
            say(&mut io, 200, "", &words).await
        }
        ["relay", id, side @ ("host" | "join")] => {
            let Some(id) = hex32(id) else {
                return say(&mut io, 404, "", "No such address.").await;
            };
            if !req.websocket {
                return say(
                    &mut io,
                    400,
                    "",
                    "This address is for a WebSocket connection.",
                )
                .await;
            }
            let id_guard = match sh.admit(id) {
                Ok(g) => g,
                Err(r) => return say(&mut io, r.status(), r.extra(), r.words()).await,
            };
            let pending = Pending::new(io, req);
            let hold = Hold {
                id: id_guard,
                _addr: addr,
                _slot: slot,
            };
            if *side == "host" {
                relay::host(sh, pending, hold).await
            } else {
                relay::join(sh, pending, hold).await
            }
        }
        ["v1", "pair"] => {
            if !req.websocket {
                return say(
                    &mut io,
                    400,
                    "",
                    "This address is for a WebSocket connection.",
                )
                .await;
            }
            let Some(ws) = Pending::new(io, req).upgrade(mailbox::MAX_FRAME + 16).await else {
                return;
            };
            mailbox::serve(sh, ws, addr_key(ip)).await
        }
        _ => say(&mut io, 404, "", "No such address.").await,
    }
}
