// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Direct route tests: UDP/QUIC between the two programs on loopback, introduced over the platform
//! session through the fake front door. Every test uses loopback port 0 and made-up credentials.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_core::direct::DirectConfig;
use link_core::testkit::{stun_responder, FrontDoor};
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

/// One request/reply on a fresh stream.
async fn ping(c: &Client, msg: &[u8]) -> Route {
    let mut s = c.open("echo", false).await.unwrap();
    s.send(msg).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), s.recv())
        .await
        .expect("reply in time")
        .unwrap();
    assert_eq!(&got[..], msg);
    let route = s.route();
    s.close().await;
    route
}

#[tokio::test]
async fn direct_route_comes_up_carries_data_and_the_front_door_sees_only_ciphertext() {
    let (stun, _stun_task) = stun_responder().await;
    let mut m = dcfg();
    m.stun = Some(stun);
    let r = rig(Some(m)).await;
    let mut d = dcfg();
    d.stun = Some(stun);
    let c = client(&r, Some(d));
    c.wait_online().await;
    wait_route(&c, Route::Direct, 10).await;
    assert_eq!(c.route().route, Route::Direct);
    assert!(c.route().kind.is_some());
    assert_eq!(ping(&c, b"hello direct").await, Route::Direct);
    assert_eq!(r.server.sessions().route(), Route::Direct);
    assert_eq!(r.direct.as_ref().unwrap().route().route, Route::Direct);

    // 3 MB straight through, readable only to the two ends.
    let before = r.door.bytes();
    let marker = b"SECRET-FILE-CONTENT-";
    let mut s = c.open("echo", false).await.unwrap();
    let total = 3 * 1024 * 1024;
    let mut sent = 0;
    let mut got = 0;
    let chunk: Vec<u8> = marker.iter().cycle().take(32 * 1024).copied().collect();
    while got < total {
        while sent < total && sent - got < 256 * 1024 {
            s.send(&chunk).await.unwrap();
            sent += chunk.len();
        }
        got += s.recv().await.unwrap().len();
    }
    s.close().await;
    let through_door = r.door.bytes() - before;
    assert!(
        through_door < 256 * 1024,
        "file data went through the front door: {through_door} bytes"
    );
    let seen = r.door.seen();
    assert!(!seen.windows(marker.len()).any(|w| w == marker));
    assert!(!seen.windows(9).any(|w| w == b"LINKPUNCH"));
}

/// The route names the pair in use: on loopback both sides say 127.0.0.1 with the real ports, and each side's local is
/// the other's remote.
#[tokio::test]
async fn the_direct_route_names_the_addresses_of_the_pair_on_both_sides() {
    let r = rig(Some(dcfg())).await;
    let c = client(&r, Some(dcfg()));
    c.wait_online().await;
    wait_route(&c, Route::Direct, 10).await;
    let mut m = r.direct.as_ref().unwrap().watch_route();
    tokio::time::timeout(
        Duration::from_secs(10),
        m.wait_for(|i| i.route == Route::Direct),
    )
    .await
    .expect("the machine's route in time")
    .unwrap();
    let (cr, mr) = (c.route(), r.direct.as_ref().unwrap().route());
    let (c_local, c_remote) = (
        cr.local.expect("computer local"),
        cr.remote.expect("computer remote"),
    );
    let (m_local, m_remote) = (
        mr.local.expect("machine local"),
        mr.remote.expect("machine remote"),
    );
    for a in [c_local, c_remote, m_local, m_remote] {
        assert_eq!(a.ip().to_string(), "127.0.0.1");
        assert_ne!(a.port(), 0);
    }
    assert_ne!(c_local.port(), c_remote.port());
    assert_eq!(c_local, m_remote);
    assert_eq!(c_remote, m_local);
    assert_eq!(
        cr.describe(),
        format!("direct (host) {c_local} -> {c_remote}")
    );
    assert_eq!(
        mr.describe(),
        format!("direct (host) {m_local} -> {m_remote}")
    );
}

#[tokio::test]
async fn peer_without_the_direct_channel_keeps_the_platform_route() {
    let r = rig(None).await;
    let c = client(&r, Some(dcfg()));
    c.wait_online().await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(c.route().route, Route::Platform);
    assert_eq!(ping(&c, b"still works").await, Route::Platform);
}

#[tokio::test]
async fn direct_blocked_falls_back_and_unblocked_returns_with_nothing_restarted() {
    let m = dcfg();
    let block = m.block.clone();
    let r = rig(Some(m)).await;
    block.store(true, Ordering::SeqCst); // the firewall drops UDP from the start
    let c = client(&r, Some(dcfg()));
    c.wait_online().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(c.route().route, Route::Platform);

    // A stream opened now lives on the platform route and must survive the switch to direct.
    let mut long = c.open("echo", false).await.unwrap();
    long.send(b"before").await.unwrap();
    assert_eq!(&long.recv().await.unwrap()[..], b"before");

    block.store(false, Ordering::SeqCst);
    wait_route(&c, Route::Direct, 15).await;
    assert_eq!(ping(&c, b"direct now").await, Route::Direct);
    long.send(b"after").await.unwrap();
    assert_eq!(&long.recv().await.unwrap()[..], b"after");
    long.close().await;

    // Block again: within a few seconds the route is platform and new requests succeed.
    let t = Instant::now();
    block.store(true, Ordering::SeqCst);
    wait_route(&c, Route::Platform, 8).await;
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    assert_eq!(ping(&c, b"platform again").await, Route::Platform);
    block.store(false, Ordering::SeqCst);
    wait_route(&c, Route::Direct, 15).await;
}

#[tokio::test]
async fn removing_a_device_closes_its_direct_sessions_too() {
    let r = rig(Some(dcfg())).await;
    let c = client(&r, Some(dcfg()));
    c.wait_online().await;
    wait_route(&c, Route::Direct, 10).await;
    r.allowed.lock().unwrap().clear();
    until("every machine session closed", 10, || {
        r.server.sessions().is_empty()
    })
    .await;
    assert!(c.open("echo", false).await.is_err() || r.server.sessions().is_empty());
}

#[tokio::test]
async fn without_a_direct_config_the_route_stays_platform_and_its_channel_stays_open() {
    let r = rig(None).await;
    let c = client(&r, None);
    c.wait_online().await;
    let mut rx = c.watch_route();
    let waited = tokio::time::timeout(Duration::from_millis(300), rx.changed()).await;
    assert!(
        waited.is_err(),
        "the route channel must stay open and quiet: {waited:?}"
    );
    assert_eq!(c.route().route, Route::Platform);
    assert_eq!(c.route().describe(), "platform");
}

/// The status words after an attempt that cannot work: waits for the computer to say why.
async fn why_words(c: &Client, secs: u64) -> String {
    let mut rx = c.watch_route();
    let got = tokio::time::timeout(Duration::from_secs(secs), rx.wait_for(|i| i.why.is_some()))
        .await
        .expect("a reason in time")
        .unwrap()
        .describe();
    got
}

/// Both sides only know private addresses (the shipped defaults: no STUN, nothing advertised): the status says
/// that, instead of "timed out".
#[tokio::test]
async fn defaults_with_private_addresses_only_say_neither_side_has_a_public_address() {
    let mut m = dcfg();
    m.host_ips = Some(vec!["10.254.0.2".parse().unwrap()]);
    let r = rig(Some(m)).await;
    let mut d = dcfg();
    d.host_ips = Some(vec!["192.168.254.20".parse().unwrap()]);
    let c = client(&r, Some(d));
    c.wait_online().await;
    let words = why_words(&c, 15).await;
    assert_eq!(
        words,
        "platform (direct not possible: neither side has a public address to offer (no STUN server is configured), so a direct path cannot be set up)"
    );
    assert_eq!(ping(&c, b"still works").await, Route::Platform);
}

/// The machine offers a public address but no datagram gets through (a firewall): UDP-blocked reason, platform keeps working.
#[tokio::test]
async fn a_public_machine_address_that_gets_no_udp_through_says_udp_is_blocked() {
    let mut m = dcfg();
    m.host_ips = Some(vec!["203.0.113.9".parse().unwrap()]);
    let r = rig(Some(m)).await;
    let mut d = dcfg();
    d.host_ips = Some(vec!["192.168.254.20".parse().unwrap()]);
    let c = client(&r, Some(d));
    c.wait_online().await;
    let words = why_words(&c, 15).await;
    assert_eq!(
        words,
        "platform (direct not possible: no UDP got through between this computer and the machine: the UDP port of the machine is not reachable, or UDP is blocked on this network)"
    );
    assert_eq!(ping(&c, b"still works").await, Route::Platform);
}

/// A machine whose program has no `direct` channel: said plainly, not as a failure.
#[tokio::test]
async fn an_older_machine_without_the_channel_is_said_plainly() {
    let mut d = dcfg();
    d.host_ips = Some(vec!["127.0.0.1".parse().unwrap()]);
    // the machine side answers `no` only on `no-udp`/`disabled`; an older machine is the case we can make here
    let r2 = rig(None).await;
    let c = client(&r2, Some(d));
    c.wait_online().await;
    let words = why_words(&c, 10).await;
    assert_eq!(
        words,
        "platform (direct not possible: the machine's program does not support the direct route)"
    );
}

/// Every port of the machine's configured range taken: said as a resource problem (not "unsupported"), and direct
/// comes up by itself once a port is free.
#[tokio::test]
async fn an_occupied_port_range_is_said_plainly_and_recovers() {
    let held = std::net::UdpSocket::bind(("0.0.0.0", 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let mut m = dcfg();
    m.ports = Some((port, port));
    let r = rig(Some(m)).await;
    let c = client(&r, Some(dcfg()));
    c.wait_online().await;
    let words = why_words(&c, 10).await;
    assert!(
        words.contains("no free UDP port") && !words.contains("does not support"),
        "{words}"
    );
    assert_eq!(ping(&c, b"still works").await, Route::Platform);
    drop(held);
    wait_route(&c, Route::Direct, 15).await;
}
