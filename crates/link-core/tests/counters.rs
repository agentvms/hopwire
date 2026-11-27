// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Per-session counters and addresses (step 5, `docs/direct.md` "Counters"): every session counts the bytes it sent and received
//! on the wire (the encrypted frames, framing included), from zero when it starts, and knows the two addresses it runs between.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_core::testkit::FrontDoor;
use link_core::*;

const CRED: &str = "test_credential";

/// No pings during the test: the counts are the bytes the test moved plus framing, nothing else.
fn quiet() -> Liveness {
    Liveness {
        interval: Duration::from_secs(60),
        timeout: Duration::from_secs(600),
    }
}

struct Rig {
    server: Server,
    door: FrontDoor,
    machine_key: KeyPair,
    device_key: KeyPair,
}

async fn rig() -> Rig {
    let reg = Registry::new();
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
    let machine_key = KeyPair::generate();
    let device_key = KeyPair::generate();
    let allowed = Arc::new(Mutex::new(HashSet::from([device_key.public()])));
    let server = Server::bind(
        0,
        machine_key.clone(),
        Arc::new(move |k| allowed.lock().unwrap().contains(k)),
        reg,
        quiet(),
    )
    .await
    .unwrap();
    let door = FrontDoor::start(CRED, server.local_addr()).await;
    Rig {
        server,
        door,
        machine_key,
        device_key,
    }
}

async fn client(r: &Rig) -> Client {
    let mut c = ClientConfig::new(r.door.url(), r.device_key.clone());
    c.credential = Some(Secret::new(CRED));
    c.machine_key = Some(r.machine_key.public());
    c.liveness = quiet();
    c.pool_size = 1;
    let c = Client::start(c, Registry::new());
    tokio::time::timeout(Duration::from_secs(5), c.wait_online())
        .await
        .expect("online");
    c
}

/// Send `n` bytes through the echo channel and read them all back.
async fn move_bytes(c: &Client, n: usize) {
    let mut s = c.open("echo", false).await.unwrap();
    let chunk = vec![7u8; 64 * 1024];
    let (mut sent, mut got) = (0usize, 0usize);
    while got < n {
        if sent < n {
            let k = chunk.len().min(n - sent);
            s.send(&chunk[..k]).await.unwrap();
            sent += k;
        }
        let b = tokio::time::timeout(Duration::from_secs(10), s.recv())
            .await
            .expect("echo")
            .expect("open");
        got += b.len();
    }
    s.close().await;
}

/// Framing: a few bytes per frame and the 16-byte tag, at most a few percent of a bulk transfer.
fn near(counted: u64, moved: u64) -> bool {
    counted >= moved && counted <= moved + moved / 20 + 2048
}

#[tokio::test]
async fn counters_match_the_bytes_moved_on_both_ends_and_start_at_zero() {
    let r = rig().await;
    let c = client(&r).await;
    let mine = c.sessions().sessions();
    assert_eq!(mine.len(), 1);
    assert_eq!(
        mine[0].counters(),
        Counters::default(),
        "a new session starts at zero"
    );

    const N: u64 = 2_000_000;
    move_bytes(&c, N as usize).await;
    let here = mine[0].counters();
    // the far end's session of the same connection
    let far = r.server.sessions().sessions();
    assert_eq!(far.len(), 1);
    let there = far[0].counters();
    assert!(near(here.sent, N), "client sent {} for {N}", here.sent);
    assert!(
        near(here.received, N),
        "client received {} for {N}",
        here.received
    );
    assert!(near(there.sent, N), "server sent {} for {N}", there.sent);
    assert!(
        near(there.received, N),
        "server received {} for {N}",
        there.received
    );
    // what one side sent the other received (a stream close frame may still be in flight: allow a little)
    assert!(
        here.sent.abs_diff(there.received) < 256,
        "{here:?} {there:?}"
    );
    assert!(
        there.sent.abs_diff(here.received) < 256,
        "{here:?} {there:?}"
    );
}

#[tokio::test]
async fn a_new_session_counts_from_zero_and_does_not_inherit() {
    let r = rig().await;
    let first = client(&r).await;
    move_bytes(&first, 500_000).await;
    let old = first.sessions().sessions()[0].counters();
    assert!(old.sent > 500_000);
    first.shutdown().await;

    let second = client(&r).await;
    let s = &second.sessions().sessions()[0];
    assert_eq!(s.counters(), Counters::default());
    move_bytes(&second, 100_000).await;
    let c = s.counters();
    assert!(near(c.sent, 100_000) && near(c.received, 100_000), "{c:?}");
}

#[tokio::test]
async fn a_session_knows_the_two_addresses_it_runs_between() {
    let r = rig().await;
    let c = client(&r).await;
    let s = &c.sessions().sessions()[0];
    let a = s.addrs();
    let door: std::net::SocketAddr = r.door.url().trim_start_matches("ws://").parse().unwrap();
    assert_eq!(
        a.remote,
        Some(door),
        "the front door is the far end of the client's connection"
    );
    assert!(a.local.is_some_and(|l| l.ip().is_loopback()), "{a:?}");
    // the machine's side sees the front door's connection to it, from the loopback
    let far = r.server.sessions().sessions()[0].addrs();
    assert!(
        far.remote.is_some() && far.local == Some(r.server.local_addr()),
        "{far:?}"
    );
}
