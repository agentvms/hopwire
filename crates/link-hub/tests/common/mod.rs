#![allow(dead_code)]
// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Shared by the hub's tests: a hub on loopback port 0, raw WebSocket ends, a pair of programs that know each other's keys.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use link_core::server::HostConfig;
use link_core::*;
use link_hub::{Hub, HubConfig, Limits};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type Raw = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub async fn hub_with(f: impl FnOnce(&mut Limits)) -> Hub {
    let mut cfg = HubConfig::loopback();
    f(&mut cfg.limits);
    Hub::start(cfg).await.unwrap()
}

pub async fn hub() -> Hub {
    hub_with(|_| {}).await
}

/// A rendezvous id for tests: 64 hex characters.
pub fn id(n: u8) -> String {
    format!("{n:064x}")
}

pub async fn raw(hub: &Hub, id: &str, side: &str) -> Raw {
    let (ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/relay/{id}/{side}", hub.addr()))
            .await
            .unwrap();
    ws
}

/// A host and a joiner of one id, once the hub has joined them (a host that sends before that is not following the protocol).
pub async fn raw_pair(hub: &Hub, id: &str) -> (Raw, Raw) {
    let before = hub.stats().pairs_total;
    let host = raw(hub, id, "host").await;
    let join = raw(hub, id, "join").await;
    until("the pair is joined", 5, || hub.stats().pairs_total > before).await;
    (host, join)
}

pub async fn next_binary(ws: &mut Raw, secs: u64) -> Option<Vec<u8>> {
    loop {
        match tokio::time::timeout(Duration::from_secs(secs), ws.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => return Some(b.to_vec()),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            _ => return None,
        }
    }
}

pub async fn send(ws: &mut Raw, data: &[u8]) {
    ws.send(Message::Binary(data.to_vec().into()))
        .await
        .unwrap();
}

/// Wait until `f` is true (polling the hub's own numbers), or fail.
pub async fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(
            tokio::time::Instant::now() < end,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub fn fast() -> Liveness {
    Liveness {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(1500),
    }
}

/// A computer and a machine that know each other's keys.
pub struct Pair {
    pub machine: KeyPair,
    pub device: KeyPair,
    pub id: RendezvousId,
}

pub fn pair() -> Pair {
    let (machine, device) = (KeyPair::generate(), KeyPair::generate());
    let id = RendezvousId::derive(&machine, &device.public()).unwrap();
    Pair {
        machine,
        device,
        id,
    }
}

pub fn echo(reg: &Registry) {
    reg.handle("echo", |mut s| {
        tokio::spawn(async move {
            while let Some(b) = s.recv().await {
                if s.send(&b).await.is_err() {
                    break;
                }
            }
            s.close().await;
        });
    });
}

/// The machine side, hosted at `hub` (here, `hub_url`: a test may put a tap in between).
pub fn host_at(
    hub_url: &str,
    p: &Pair,
    reg: Arc<Registry>,
    direct: bool,
) -> (Server, Option<link_core::direct::DirectServer>) {
    let allowed: Arc<Mutex<HashSet<PublicKey>>> =
        Arc::new(Mutex::new(HashSet::from([p.device.public()])));
    let mut cfg = HostConfig::new(hub_url.to_string(), {
        let id = p.id.clone();
        move || vec![id.clone()]
    });
    cfg.backoff_min = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(200);
    let server = Server::host(
        cfg,
        p.machine.clone(),
        Arc::new(move |k| allowed.lock().unwrap().contains(k)),
        reg,
        fast(),
    );
    let d = direct.then(|| server.enable_direct(dcfg()));
    (server, d)
}

pub fn dcfg() -> link_core::direct::DirectConfig {
    link_core::direct::DirectConfig {
        host_ips: Some(vec!["127.0.0.1".parse().unwrap()]),
        liveness: Liveness {
            interval: Duration::from_millis(100),
            timeout: Duration::from_millis(1500),
        },
        retry_min: Duration::from_millis(100),
        retry_max: Duration::from_millis(500),
        attempt_timeout: Duration::from_secs(4),
        ..Default::default()
    }
}

/// The computer side, dialling in through `hub_url`.
pub fn client_at(hub_url: &str, p: &Pair, direct: bool) -> Client {
    let mut c = ClientConfig::new("ws://unused.invalid", p.device.clone());
    c.dialer = Some(Arc::new(RelayDialer::new(
        hub_url,
        &p.id,
        Side::Join,
        &answer::Neutral,
    )));
    c.machine_key = Some(p.machine.public());
    c.liveness = fast();
    c.pool_size = 1;
    c.backoff_min = Duration::from_millis(20);
    c.backoff_max = Duration::from_millis(200);
    c.direct = direct.then(dcfg);
    Client::start(c, Registry::new())
}

/// A TCP tap: forwards to `to` and records the first `cap` bytes of everything that passed, both ways (what an eavesdropper sees).
pub async fn tap(
    to: SocketAddr,
    cap: usize,
) -> (SocketAddr, Arc<Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen: Arc<Mutex<Vec<u8>>> = Arc::default();
    let s = seen.clone();
    let h = tokio::spawn(async move {
        loop {
            let (a, _) = l.accept().await.unwrap();
            let s = s.clone();
            tokio::spawn(async move {
                let Ok(b) = TcpStream::connect(to).await else {
                    return;
                };
                let (mut ar, mut aw) = a.into_split();
                let (mut br, mut bw) = b.into_split();
                let (s1, s2) = (s.clone(), s);
                let up = async move { copy_noting(&mut ar, &mut bw, &s1, cap).await };
                let down = async move { copy_noting(&mut br, &mut aw, &s2, cap).await };
                let _ = tokio::join!(up, down);
            });
        }
    });
    (addr, seen, h)
}

async fn copy_noting(
    r: &mut tokio::net::tcp::OwnedReadHalf,
    w: &mut tokio::net::tcp::OwnedWriteHalf,
    seen: &Mutex<Vec<u8>>,
    cap: usize,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = r.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            let _ = w.shutdown().await;
            return;
        }
        {
            let mut s = seen.lock().unwrap();
            let room = cap.saturating_sub(s.len());
            s.extend_from_slice(&buf[..n.min(room)]);
        }
        if w.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}
