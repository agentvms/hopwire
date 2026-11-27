// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The hub's limits, each under a test: wrong ids, pace, month, connections per address, idle and dead connections, a slow client, STUN.

mod common;
use common::*;
use futures_util::StreamExt;
use link_core::{Dialer, Error, RelayDialer, RendezvousId, Side};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message;

async fn status_of(hub: &link_hub::Hub, path: &str) -> u16 {
    match tokio_tungstenite::connect_async(format!("ws://{}{path}", hub.addr())).await {
        Err(WsError::Http(r)) => r.status().as_u16(),
        Ok(_) => 101,
        Err(e) => panic!("{e}"),
    }
}

fn dialer(hub: &link_hub::Hub, id: &str, side: Side) -> RelayDialer {
    RelayDialer::new(
        &format!("ws://{}", hub.addr()),
        &RendezvousId::parse(id).unwrap(),
        side,
        &link_core::answer::Neutral,
    )
}

#[tokio::test]
async fn a_wrong_or_unknown_id_is_never_joined_to_anyone() {
    let hub = hub_with(|l| l.join_wait = Duration::from_millis(400)).await;
    let mut waiting = raw(&hub, &id(1), "host").await;
    // an id nobody hosts: held for the wait, then told no (never joined to the host of another id)
    let t = Instant::now();
    assert_eq!(
        status_of(&hub, &format!("/relay/{}/join", id(2))).await,
        503
    );
    assert!(t.elapsed() >= Duration::from_millis(350));
    // ids that are not ids
    let bads = [
        "zz".to_string(),
        "a".repeat(63),
        "A".repeat(64),
        format!("{}%2f", "a".repeat(61)),
    ];
    for bad in &bads {
        assert_eq!(
            status_of(&hub, &format!("/relay/{bad}/join")).await,
            404,
            "{bad}"
        );
        assert_eq!(
            status_of(&hub, &format!("/relay/{bad}/host")).await,
            404,
            "{bad}"
        );
    }
    assert_eq!(
        status_of(&hub, &format!("/relay/{}/sideways", id(1))).await,
        404
    );
    assert!(
        next_binary(&mut waiting, 1).await.is_none(),
        "the host of another id was never joined to anyone"
    );
    assert_eq!(hub.stats().pairs_total, 0);
}

#[tokio::test]
async fn two_hosts_on_one_id_each_get_exactly_one_joiner_and_never_one_for_another_id() {
    let hub = hub().await;
    let mut ha = raw(&hub, &id(3), "host").await;
    let mut hb = raw(&hub, &id(3), "host").await;
    let mut other = raw(&hub, &id(4), "host").await;
    until("three hosts waiting", 5, || hub.stats().waiting_hosts == 3).await;
    let mut ja = raw(&hub, &id(3), "join").await;
    let mut jb = raw(&hub, &id(3), "join").await;
    send(&mut ja, b"from-a").await;
    send(&mut jb, b"from-b").await;
    let (ma, mb) = (
        next_binary(&mut ha, 3).await.unwrap(),
        next_binary(&mut hb, 3).await.unwrap(),
    );
    let mut got = vec![ma.clone(), mb.clone()];
    got.sort();
    assert_eq!(
        got,
        vec![b"from-a".to_vec(), b"from-b".to_vec()],
        "each host got one joiner's message"
    );
    // a reply goes to the joiner that host was joined to, and to no other
    send(&mut ha, &[b"re:", &ma[..]].concat()).await;
    send(&mut hb, &[b"re:", &mb[..]].concat()).await;
    assert_eq!(next_binary(&mut ja, 3).await.unwrap(), b"re:from-a");
    assert_eq!(next_binary(&mut jb, 3).await.unwrap(), b"re:from-b");
    assert!(next_binary(&mut other, 1).await.is_none());
}

#[tokio::test]
async fn the_pace_of_a_pair_holds() {
    let hub = hub_with(|l| l.bytes_per_sec = Some(500_000)).await;
    let (mut h, mut j) = raw_pair(&hub, &id(5)).await;
    let t = Instant::now();
    let reader = tokio::spawn(async move {
        let mut got = 0;
        while got < 1_000_000 {
            got += next_binary(&mut j, 20).await.expect("data").len();
        }
    });
    for _ in 0..100 {
        send(&mut h, &[7u8; 10_000]).await;
    }
    reader.await.unwrap();
    let took = t.elapsed();
    // 1 MB at 0.5 MB/s with 64 KiB of burst: about 1.9 s; far from instant, far from stuck
    assert!(
        took >= Duration::from_millis(1500),
        "went through in {took:?}: no pace held"
    );
    assert!(took < Duration::from_secs(12), "{took:?}");
}

#[tokio::test]
async fn the_monthly_cap_holds_and_says_so_in_plain_words() {
    let hub = hub_with(|l| l.monthly_bytes = Some(300_000)).await;
    let (mut h, mut j) = raw_pair(&hub, &id(6)).await;
    let sender = tokio::spawn(async move {
        use futures_util::SinkExt;
        for _ in 0..10 {
            let _ = h.send(Message::Binary(vec![1u8; 100_000].into())).await;
        }
        h
    });
    // the joiner gets what fits, then the close with the reason
    let mut got = 0usize;
    let reason = loop {
        match tokio::time::timeout(Duration::from_secs(10), j.next())
            .await
            .expect("close in time")
        {
            Some(Ok(Message::Binary(b))) => got += b.len(),
            Some(Ok(Message::Close(Some(f)))) => break f.reason.to_string(),
            other => panic!("{other:?}"),
        }
    };
    assert!((200_000..=300_000).contains(&got), "{got} bytes passed");
    assert!(
        reason.contains("all of its relay data for this month"),
        "{reason}"
    );
    drop(sender);
    // and the next try says it at the door, as the client's own error
    let err = dialer(&hub, &id(6), Side::Join)
        .dial(Duration::from_secs(5))
        .await
        .err()
        .expect("refused");
    match err {
        Error::Hub(t) => assert!(
            t.contains("starts again on the first day of next month"),
            "{t}"
        ),
        e => panic!("{e:?}"),
    }
    assert!(hub.stats().capped >= 1);
    // another pair is not affected
    let (mut h2, mut j2) = raw_pair(&hub, &id(7)).await;
    send(&mut h2, b"fine").await;
    assert_eq!(next_binary(&mut j2, 3).await.unwrap(), b"fine");
}

#[tokio::test]
async fn the_connection_cap_per_address_holds_and_frees_up() {
    let hub = hub_with(|l| l.per_address = 3).await;
    let mut held = Vec::new();
    for n in 10..13 {
        held.push(raw(&hub, &id(n), "host").await);
    }
    until("three counted", 5, || hub.stats().connections == 3).await;
    match dialer(&hub, &id(20), Side::Host)
        .dial(Duration::from_secs(5))
        .await
        .err()
        .expect("refused")
    {
        Error::Hub(t) => assert!(t.contains("Too many connections"), "{t}"),
        e => panic!("{e:?}"),
    }
    held.pop();
    until("one freed", 5, || hub.stats().connections == 2).await;
    assert!(dialer(&hub, &id(20), Side::Host)
        .dial(Duration::from_secs(5))
        .await
        .is_ok());
}

#[tokio::test]
async fn an_idle_relayed_pair_is_closed_and_a_busy_one_is_not() {
    let hub = hub_with(|l| l.idle = Duration::from_millis(500)).await;
    let (h, mut j) = raw_pair(&hub, &id(30)).await;
    let (mut bh, mut bj) = raw_pair(&hub, &id(31)).await;
    // the busy pair passes a message every 150 ms for a second and a half
    for i in 0..10u8 {
        send(&mut bh, &[i]).await;
        assert_eq!(next_binary(&mut bj, 2).await.unwrap(), [i]);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    // the idle one was closed with words
    let m = tokio::time::timeout(Duration::from_secs(3), j.next())
        .await
        .expect("closed");
    match m {
        Some(Ok(Message::Close(Some(f)))) => assert!(f.reason.contains("Nothing passed"), "{f:?}"),
        other => panic!("{other:?}"),
    }
    drop(h);
    until("idle counted", 3, || hub.stats().idle_closed >= 1).await;
    assert_eq!(hub.stats().idle_closed, 1, "the busy pair was not closed");
}

#[tokio::test]
async fn a_waiting_host_that_stops_answering_pings_is_dropped_and_one_that_answers_stays() {
    let hub = hub_with(|l| l.ping_interval = Duration::from_millis(100)).await;
    // never read: the library answers a ping only when its owner reads
    let _silent = raw(&hub, &id(40), "host").await;
    let mut alive = raw(&hub, &id(41), "host").await;
    let keep = tokio::spawn(async move { while let Some(Ok(_)) = alive.next().await {} });
    until("both waiting", 5, || hub.stats().waiting_hosts == 2).await;
    until("the silent one dropped", 5, || hub.stats().dead_closed == 1).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        hub.stats().waiting_hosts,
        1,
        "the host that answers pings keeps waiting"
    );
    assert_eq!(hub.stats().dead_closed, 1);
    keep.abort();
}

#[tokio::test]
async fn a_client_that_does_not_read_cannot_grow_the_hubs_memory_or_block_another_pair() {
    use futures_util::SinkExt;
    let hub = hub_with(|l| l.stall = Duration::from_secs(1)).await;
    let max = 128 * 1024;
    let (mut h, j) = raw_pair(&hub, &id(50)).await; // j is never read
    let pusher = tokio::spawn(async move {
        let chunk = vec![9u8; 16 * 1024];
        let mut sent = 0usize;
        while sent < 50_000_000 {
            if h.send(Message::Binary(chunk.clone().into())).await.is_err() {
                break;
            }
            sent += chunk.len();
        }
        sent
    });
    // while it stalls, another pair is served
    let (mut h2, mut j2) = raw_pair(&hub, &id(51)).await;
    send(&mut h2, b"still served").await;
    assert_eq!(next_binary(&mut j2, 3).await.unwrap(), b"still served");
    until("the stalled pair is closed", 30, || {
        hub.stats().stalled == 1
    })
    .await;
    let s = hub.stats();
    assert!(
        s.buffered_peak <= 2 * max as u64,
        "the hub held {} bytes at once",
        s.buffered_peak
    );
    assert!(s.forwarded < 50_000_000, "{}", s.forwarded);
    let sent = tokio::time::timeout(Duration::from_secs(10), pusher)
        .await
        .expect("the pusher is cut off")
        .unwrap();
    assert!(sent < 50_000_000, "{sent}");
    until("nothing held", 5, || hub.stats().buffered == 0).await;
    drop(j);
}

#[tokio::test]
async fn stun_answers_on_udp() {
    let hub = hub().await;
    let server = hub.stun_addr().expect("stun on");
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let me = sock.local_addr().unwrap();
    let got = tokio::task::spawn_blocking(move || {
        link_core::stun::discover(&sock, server, Duration::from_secs(3))
    })
    .await
    .unwrap();
    assert_eq!(got, Some(me));
    assert!(hub.stats().stun_answered >= 1);
}

#[tokio::test]
async fn a_connection_that_never_finishes_its_request_is_closed() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let hub = hub_with(|l| l.head_timeout = Duration::from_millis(300)).await;
    let mut tcp = tokio::net::TcpStream::connect(hub.addr()).await.unwrap();
    tcp.write_all(b"GET /relay/").await.unwrap(); // and then nothing
    let mut buf = [0u8; 16];
    let n = tokio::time::timeout(Duration::from_secs(3), tcp.read(&mut buf))
        .await
        .expect("closed by the hub")
        .unwrap_or(0);
    assert_eq!(n, 0);
    until("not counted any more", 3, || hub.stats().connections == 0).await;
}

/// A host and a joiner joined by the hub, in the order given (the first waits, the second arrives and hands over its connection).
async fn live_pair(hub: &link_hub::Hub, id: &str, joiner_first: bool) -> (Raw, Raw) {
    let url = |side: &str| format!("ws://{}/relay/{id}/{side}", hub.addr());
    let (first, second) = if joiner_first {
        ("join", "host")
    } else {
        ("host", "join")
    };
    let a = tokio::spawn(tokio_tungstenite::connect_async(url(first)));
    until("the first side waits", 5, || {
        let s = hub.stats();
        s.waiting_hosts + s.waiting_joiners == 1
    })
    .await;
    let b = tokio_tungstenite::connect_async(url(second))
        .await
        .unwrap()
        .0;
    let a = a.await.unwrap().unwrap().0;
    if joiner_first {
        (b, a)
    } else {
        (a, b)
    }
}

#[tokio::test]
async fn a_live_pair_counts_as_two_connections_whichever_side_arrived_first() {
    for joiner_first in [false, true] {
        // the per-address cap: two sockets of one address are open, so a third is refused
        let hub = hub_with(|l| l.per_address = 2).await;
        let (mut h, mut j) = live_pair(&hub, &id(40), joiner_first).await;
        send(&mut h, b"still relaying").await;
        assert_eq!(next_binary(&mut j, 3).await.unwrap(), b"still relaying");
        assert_eq!(hub.stats().connections, 2);
        match dialer(&hub, &id(41), Side::Host)
            .dial(Duration::from_secs(5))
            .await
            .err()
            .expect("refused")
        {
            Error::Hub(t) => assert!(t.contains("Too many connections"), "{t}"),
            e => panic!("{e:?}"),
        }
        drop((h, j));
        until("both given back", 5, || hub.stats().connections == 0).await;
        assert!(dialer(&hub, &id(41), Side::Host)
            .dial(Duration::from_secs(5))
            .await
            .is_ok());

        // the cap on all connections: two sockets are open, so a third is dropped at the door
        let hub = hub_with(|l| l.max_connections = 2).await;
        let (h, j) = live_pair(&hub, &id(42), joiner_first).await;
        let refused = hub.stats().refused;
        let mut third = tokio::net::TcpStream::connect(hub.addr()).await.unwrap();
        let _ = third.write_all(b"GET / HTTP/1.1\r\n\r\n").await;
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(3), third.read(&mut buf))
            .await
            .expect("dropped by the hub")
            .unwrap_or(0);
        assert_eq!(n, 0, "no answer for a third connection");
        assert!(hub.stats().refused > refused);
        drop((h, j));
        until("both given back", 5, || hub.stats().connections == 0).await;
        assert_eq!(status_of(&hub, "/").await, 200); // the door is open again (the banner answers)
    }
}

#[tokio::test]
async fn a_joiner_that_sends_bytes_while_it_waits_is_closed_at_once_and_holds_nothing() {
    let hub = hub_with(|l| l.join_wait = Duration::from_secs(30)).await;
    let mut tcp = tokio::net::TcpStream::connect(hub.addr()).await.unwrap();
    let req = format!(
        "GET /relay/{}/join HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        id(50)
    );
    tcp.write_all(req.as_bytes()).await.unwrap();
    until("the joiner waits", 5, || hub.stats().waiting_joiners == 1).await;
    let _ = tcp.write_all(&[b'x'; 4096]).await; // the hub may already have closed on the first byte
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), tcp.read_to_end(&mut answer))
        .await
        .expect("closed long before join_wait");
    assert!(
        answer.is_empty() || answer.starts_with(b"HTTP/1.1 400"),
        "{answer:?}"
    );
    until("nothing is held", 3, || {
        let s = hub.stats();
        s.waiting_joiners == 0 && s.connections == 0
    })
    .await;
    // another pair is not disturbed
    let (mut h, mut j) = raw_pair(&hub, &id(51)).await;
    send(&mut h, b"fine").await;
    assert_eq!(next_binary(&mut j, 3).await.unwrap(), b"fine");
}

#[tokio::test]
async fn dropping_the_hub_closes_the_pairs_it_was_relaying() {
    let hub = hub().await;
    let (mut h, mut j) = raw_pair(&hub, &id(60)).await;
    send(&mut h, b"before").await;
    assert_eq!(next_binary(&mut j, 3).await.unwrap(), b"before");
    drop(hub);
    let end = tokio::time::timeout(Duration::from_secs(3), j.next())
        .await
        .expect("the joiner is let go");
    assert!(!matches!(end, Some(Ok(Message::Binary(_)))), "{end:?}");
}
