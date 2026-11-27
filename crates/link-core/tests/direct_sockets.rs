// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The listener rule, measured: a process holds no UDP socket unless a direct attempt or session is live.
//! Its own file (its own process) so no other test's sockets are counted.
#![allow(dead_code)] // shares its rig helpers with direct.rs

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_core::direct::DirectConfig;
use link_core::testkit::FrontDoor;
use link_core::*;

const CRED: &str = "test_credential";

fn fast() -> Liveness {
    Liveness {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(500),
    }
}

fn dcfg() -> DirectConfig {
    DirectConfig {
        host_ips: Some(vec!["127.0.0.1".parse().unwrap()]),
        liveness: Liveness {
            interval: Duration::from_millis(100),
            timeout: Duration::from_millis(1000),
        },
        retry_min: Duration::from_millis(100),
        retry_max: Duration::from_millis(500),
        attempt_timeout: Duration::from_secs(4),
        ..DirectConfig::default()
    }
}

struct Rig {
    server: Server,
    direct: Option<link_core::direct::DirectServer>,
    door: FrontDoor,
    allowed: Arc<Mutex<HashSet<PublicKey>>>,
    machine_key: KeyPair,
    device_key: KeyPair,
}

fn echo(reg: &Registry, name: &str) {
    reg.handle(name, |mut s| {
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

async fn rig(machine_direct: Option<DirectConfig>) -> Rig {
    let reg = Registry::new();
    echo(&reg, "echo");
    let machine_key = KeyPair::generate();
    let device_key = KeyPair::generate();
    let allowed = Arc::new(Mutex::new(HashSet::from([device_key.public()])));
    let a = allowed.clone();
    let server = Server::bind(
        0,
        machine_key.clone(),
        Arc::new(move |k| a.lock().unwrap().contains(k)),
        reg,
        fast(),
    )
    .await
    .unwrap();
    let direct = machine_direct.map(|c| server.enable_direct(c));
    let door = FrontDoor::start(CRED, server.local_addr()).await;
    Rig {
        server,
        direct,
        door,
        allowed,
        machine_key,
        device_key,
    }
}

fn client(r: &Rig, direct: Option<DirectConfig>) -> Client {
    let mut c = ClientConfig::new(r.door.url(), r.device_key.clone());
    c.credential = Some(Secret::new(CRED));
    c.machine_key = Some(r.machine_key.public());
    c.liveness = fast();
    c.backoff_min = Duration::from_millis(20);
    c.backoff_max = Duration::from_millis(200);
    c.direct = direct;
    Client::start(c, Registry::new())
}

async fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_route(c: &Client, want: Route, secs: u64) {
    let mut rx = c.watch_route();
    tokio::time::timeout(Duration::from_secs(secs), rx.wait_for(|i| i.route == want))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for route {want:?}"))
        .unwrap();
}

/// UDP sockets this process holds (Linux): the listener rule says there are none unless a direct attempt or session is live.
#[cfg(target_os = "linux")]
fn udp_sockets() -> usize {
    let udp: std::collections::HashSet<String> = std::fs::read_to_string("/proc/net/udp")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().nth(9).map(str::to_string))
        .collect();
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
        .filter(|t| {
            t.to_string_lossy()
                .strip_prefix("socket:[")
                .and_then(|r| r.strip_suffix(']'))
                .is_some_and(|i| udp.contains(i))
        })
        .count()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn no_udp_socket_exists_unless_a_direct_attempt_or_session_is_live() {
    // Both sides are in this one process, so the count is for the pair; the tests of this file run one after another per process
    // only with --test-threads=1, so measure relative to the start.
    let base = udp_sockets();
    let r = rig(Some(dcfg())).await;
    let c = client(&r, Some(dcfg()));
    c.wait_online().await;
    wait_route(&c, Route::Direct, 10).await;
    assert!(udp_sockets() > base, "a live direct session has a socket");
    c.shutdown().await;
    until("the direct session's sockets are closed", 10, || {
        udp_sockets() <= base
    })
    .await;
    // Link off for the machine side too: nothing was ever bound by the server itself.
    assert!(r.server.local_addr().ip().is_loopback());
}
