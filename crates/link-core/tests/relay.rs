// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Host mode and the relay dialer, against a bare-bones stand-in for a hub (loopback, port 0): the machine side dials out and
//! waits, the computer side dials in, the stand-in joins the two and copies messages; the usual handshake and sessions run on top.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use link_core::server::HostConfig;
use link_core::*;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::WebSocketStream;

type Ws = WebSocketStream<tokio::net::TcpStream>;

/// Joins a `/relay/<id>/host` connection to the next `/relay/<id>/join` of the same id and copies messages both ways.
struct StandIn {
    addr: SocketAddr,
    hosts_seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

#[allow(clippy::result_large_err)] // the callback type tungstenite asks for
async fn stand_in() -> StandIn {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let waiting: Arc<Mutex<HashMap<String, VecDeque<Ws>>>> = Arc::default();
    let hosts_seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = hosts_seen.clone();
    let task = tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (waiting, seen) = (waiting.clone(), seen.clone());
            tokio::spawn(async move {
                let path = Arc::new(Mutex::new(String::new()));
                let p = path.clone();
                let ws =
                    tokio_tungstenite::accept_hdr_async(tcp, move |r: &Request, resp: Response| {
                        *p.lock().unwrap() = r.uri().path().to_string();
                        Ok(resp)
                    })
                    .await
                    .unwrap();
                let path = path.lock().unwrap().clone();
                let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                assert_eq!(parts[0], "relay", "{path}");
                assert_eq!(parts[1].len(), 64, "{path}");
                let id = parts[1].to_string();
                match parts[2] {
                    "host" => {
                        seen.lock().unwrap().push(id.clone());
                        waiting.lock().unwrap().entry(id).or_default().push_back(ws);
                    }
                    "join" => {
                        // wait for a host of this id (the real hub waits a while too)
                        for _ in 0..200 {
                            let host = waiting
                                .lock()
                                .unwrap()
                                .get_mut(&id)
                                .and_then(|q| q.pop_front());
                            if let Some(host) = host {
                                copy(ws, host).await;
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }
                    other => panic!("side {other}"),
                }
            });
        }
    });
    StandIn {
        addr,
        hosts_seen,
        task,
    }
}

async fn copy(a: Ws, b: Ws) {
    let (mut at, mut ar) = a.split();
    let (mut bt, mut br) = b.split();
    let ab = async {
        while let Some(Ok(m)) = ar.next().await {
            if bt.send(m).await.is_err() {
                break;
            }
        }
    };
    let ba = async {
        while let Some(Ok(m)) = br.next().await {
            if at.send(m).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _ = ab => {}, _ = ba => {} }
}

fn fast() -> Liveness {
    Liveness {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(600),
    }
}

fn echo(reg: &Registry) {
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

struct Pair {
    machine: KeyPair,
    device: KeyPair,
    id: RendezvousId,
}

fn pair() -> Pair {
    let (machine, device) = (KeyPair::generate(), KeyPair::generate());
    let id = RendezvousId::derive(&machine, &device.public()).unwrap();
    assert_eq!(
        id,
        RendezvousId::derive(&device, &machine.public()).unwrap()
    );
    Pair {
        machine,
        device,
        id,
    }
}

fn host_cfg(hub: SocketAddr, ids: Vec<RendezvousId>, waiting: usize) -> HostConfig {
    let mut c = HostConfig::new(format!("ws://{hub}"), move || ids.clone());
    c.waiting = waiting;
    c.backoff_min = Duration::from_millis(20);
    c.backoff_max = Duration::from_millis(200);
    c
}

fn client(hub: SocketAddr, p: &Pair, pool: usize) -> Client {
    let mut c = ClientConfig::new("ws://unused.invalid", p.device.clone());
    c.dialer = Some(Arc::new(RelayDialer::new(
        &format!("ws://{hub}"),
        &p.id,
        Side::Join,
        &answer::Neutral,
    )));
    c.machine_key = Some(p.machine.public());
    c.liveness = fast();
    c.pool_size = pool;
    c.backoff_min = Duration::from_millis(20);
    c.backoff_max = Duration::from_millis(200);
    Client::start(c, Registry::new())
}

fn host(hub: SocketAddr, p: &Pair, waiting: usize) -> Server {
    let reg = Registry::new();
    echo(&reg);
    let allowed = HashSet::from([p.device.public()]);
    Server::host(
        host_cfg(hub, vec![p.id.clone()], waiting),
        p.machine.clone(),
        Arc::new(move |k| allowed.contains(k)),
        reg,
        fast(),
    )
}

async fn say(c: &Client, msg: &[u8]) -> Vec<u8> {
    let mut s = c.open("echo", false).await.unwrap();
    s.send(msg).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), s.recv())
        .await
        .expect("reply")
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn a_hosted_server_and_a_client_meet_through_a_hub_and_talk() {
    let hub = stand_in().await;
    let p = pair();
    let server = host(hub.addr, &p, 3);
    assert!(!server.is_listening(), "host mode listens on nothing");
    let c = client(hub.addr, &p, 3);
    tokio::time::timeout(Duration::from_secs(10), c.wait_online())
        .await
        .expect("online");
    assert_eq!(say(&c, b"hello").await, b"hello");
    // the machine's own view: the same session, opened from its side
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    while server.sessions().is_empty() {
        assert!(tokio::time::Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        server.sessions().sessions()[0].remote_key(),
        p.device.public()
    );
    hub.task.abort();
}

#[tokio::test]
async fn the_host_waits_again_after_each_arrival_so_a_pool_of_sessions_comes_up() {
    let hub = stand_in().await;
    let p = pair();
    let server = host(hub.addr, &p, 1); // one waiting connection at a time still serves a pool of three
    let c = client(hub.addr, &p, 3);
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    while server.sessions().len() < 3 {
        assert!(
            tokio::time::Instant::now() < until,
            "only {} sessions",
            server.sessions().len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(say(&c, b"x").await, b"x");
    assert!(hub.hosts_seen.lock().unwrap().len() >= 3);
    hub.task.abort();
}

#[tokio::test]
async fn a_device_that_is_not_allowed_gets_no_session_through_the_hub() {
    let hub = stand_in().await;
    let p = pair();
    let server = host(hub.addr, &p, 1);
    // another device that knows the machine's key and so the id, but is not on the allow list
    let stranger = KeyPair::generate();
    let id = RendezvousId::derive(&stranger, &p.machine.public()).unwrap();
    let ids = vec![p.id.clone(), id.clone()];
    drop(server);
    let allowed = HashSet::from([p.device.public()]);
    let server = Server::host(
        host_cfg(hub.addr, ids, 1),
        p.machine.clone(),
        Arc::new(move |k| allowed.contains(k)),
        Registry::new(),
        fast(),
    );
    let bad = Pair {
        machine: p.machine.clone(),
        device: stranger,
        id,
    };
    let c = client(hub.addr, &bad, 1);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(server.sessions().len(), 0);
    assert!(
        matches!(c.state(), LinkState::Offline(_) | LinkState::Connecting),
        "{:?}",
        c.state()
    );
    hub.task.abort();
}

#[tokio::test]
async fn bind_still_listens_on_loopback_only() {
    let s = Server::bind(
        0,
        KeyPair::generate(),
        Arc::new(|_| false),
        Registry::new(),
        fast(),
    )
    .await
    .unwrap();
    assert!(s.is_listening());
    assert!(s.local_addr().ip().is_loopback());
}

#[tokio::test]
async fn a_hosted_server_follows_the_list_of_ids() {
    let hub = stand_in().await;
    let (p, q) = (pair(), pair());
    let ids = Arc::new(Mutex::new(vec![p.id.clone()]));
    let i = ids.clone();
    let mut cfg = HostConfig::new(format!("ws://{}", hub.addr), move || {
        i.lock().unwrap().clone()
    });
    cfg.waiting = 1;
    cfg.reconcile = Duration::from_secs(60);
    let server = Server::host(
        cfg,
        p.machine.clone(),
        Arc::new(|_| true),
        Registry::new(),
        fast(),
    );
    let wait_for = |n: usize| {
        let seen = hub.hosts_seen.clone();
        async move {
            let until = tokio::time::Instant::now() + Duration::from_secs(5);
            while seen.lock().unwrap().len() < n {
                assert!(tokio::time::Instant::now() < until);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    wait_for(1).await;
    ids.lock().unwrap().push(q.id.clone());
    server.refresh_hosts();
    wait_for(2).await;
    let seen = hub.hosts_seen.lock().unwrap().clone();
    assert!(seen.contains(&p.id.as_str().to_string()) && seen.contains(&q.id.as_str().to_string()));
    hub.task.abort();
}
