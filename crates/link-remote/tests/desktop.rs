// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `desktop`: the machine's desktop in a browser on the computer, through the signed-in link, over the
//! platform route and the direct route.

mod common;
use common::desktop::*;
use common::*;
use futures_util::{SinkExt, StreamExt};
use link_core::{Liveness, Registry};
use link_remote::desktop::{DesktopConfig, Msg, DESKTOP};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn patient() -> Liveness {
    Liveness {
        interval: Duration::from_millis(500),
        timeout: Duration::from_secs(10),
    }
}

// ---- 1. channel and sign-in -------------------------------------------------------------------

/// Knock on `desktop` through `client` with a request that would reach the fake desktop if it were served.
async fn knock(client: &link_core::Client, fake: &FakeDesktop, why: &str) {
    let online = tokio::time::timeout(Duration::from_millis(1500), client.wait_online()).await;
    if online.is_ok() {
        if let Ok(s) = client.open(DESKTOP, false).await {
            let (tx, mut rx) = link_core::msg::split(s);
            let _ = tx.send(&Msg::OpenHttp.encode()).await;
            let _ = tx
                .send(&Msg::Data(b"GET /hello HTTP/1.1\r\n\r\n".to_vec()).encode())
                .await;
            let got = tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await;
            assert!(matches!(got, Ok(None)), "{why}: got bytes back: {got:?}");
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        fake.conns.load(Ordering::SeqCst),
        0,
        "{why}: bytes reached the desktop"
    );
}

fn client(w: &World, cred: Option<&str>, key: link_core::KeyPair) -> link_core::Client {
    let mut c = client_config(w.door.url(), key, w.machine_key.public(), fast());
    c.credential = cred.map(link_core::Secret::new);
    link_core::Client::start(c, Registry::new())
}

#[tokio::test]
async fn a_wrong_or_missing_credential_reaches_no_desktop() {
    let s = setup("desk-cred", false, fast()).await;
    knock(
        &client(&s.w, Some("wrong_credential"), s.w.device_key.clone()),
        &s.fake,
        "wrong credential",
    )
    .await;
    knock(
        &client(&s.w, None, s.w.device_key.clone()),
        &s.fake,
        "no credential",
    )
    .await;
}

#[tokio::test]
async fn an_unknown_device_key_reaches_no_desktop() {
    let s = setup("desk-device", false, fast()).await;
    knock(
        &client(&s.w, Some(CRED), link_core::KeyPair::generate()),
        &s.fake,
        "unknown device",
    )
    .await;
}

#[tokio::test]
async fn a_machine_opening_desktop_toward_the_computer_is_refused() {
    let s = setup("desk-reverse", false, fast()).await;
    tokio::time::timeout(Duration::from_secs(5), s.w.client.wait_online())
        .await
        .unwrap();
    let st = s.w.server.open(DESKTOP, false).await.unwrap();
    let (tx, mut rx) = link_core::msg::split(st);
    let _ = tx.send(&Msg::OpenHttp.encode()).await;
    let got = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
    assert!(matches!(got, Ok(None)), "the computer answered: {got:?}");
}

// ---- 2. the machine decides every target ------------------------------------------------------

async fn open_raw(
    w: &World,
    first: Msg,
) -> (link_core::msg::MsgSender, link_core::msg::MsgReceiver) {
    let st = w.open(DESKTOP).await;
    let (tx, rx) = link_core::msg::split(st);
    tx.send(&first.encode()).await.unwrap();
    (tx, rx)
}

async fn answer(rx: &mut link_core::msg::MsgReceiver) -> Option<Msg> {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("an answer")
        .and_then(|m| Msg::decode(&m))
}

#[tokio::test]
async fn media_outside_the_machines_range_is_refused_and_http_goes_only_to_its_own_port() {
    let s = setup("desk-targets", false, fast()).await;
    let range_port = s.fake.udp.port();
    for port in [
        range_port.wrapping_add(1),
        range_port.wrapping_sub(1),
        1,
        22,
        0,
        65535,
    ] {
        if port == range_port {
            continue;
        }
        let (_tx, mut rx) = open_raw(&s.w, Msg::OpenMedia { port }).await;
        assert!(
            matches!(answer(&mut rx).await, Some(Msg::Failed(t)) if t.contains("outside")),
            "port {port}"
        );
    }
    assert_eq!(s.fake.datagrams.load(Ordering::SeqCst), 0);
    // inside the range: served, and the desktop sees a peer on loopback
    let (tx, mut rx) = open_raw(&s.w, Msg::OpenMedia { port: range_port }).await;
    assert_eq!(answer(&mut rx).await, Some(Msg::Ready));
    tx.send(&Msg::Data(b"ping".to_vec()).encode())
        .await
        .unwrap();
    assert_eq!(answer(&mut rx).await, Some(Msg::Data(b"ping".to_vec())));
    assert!(s
        .fake
        .peers
        .lock()
        .unwrap()
        .iter()
        .all(|p| p.ip() == IpAddr::from([127, 0, 0, 1])));
    // HTTP: the request has no address field at all; it always lands on the configured port
    let (tx, mut rx) = open_raw(&s.w, Msg::OpenHttp).await;
    assert_eq!(answer(&mut rx).await, Some(Msg::Ready));
    tx.send(&Msg::Data(b"GET /hello HTTP/1.1\r\nHost: x\r\n\r\n".to_vec()).encode())
        .await
        .unwrap();
    assert!(matches!(answer(&mut rx).await, Some(Msg::Data(d)) if d.starts_with(b"HTTP/1.1 200")));
    assert_eq!(s.fake.conns.load(Ordering::SeqCst), 1);
    // garbage and unknown requests are refused
    for bad in [vec![9u8], vec![2u8, 1], vec![]] {
        let st = s.w.open(DESKTOP).await;
        let (tx, mut rx) = link_core::msg::split(st);
        tx.send(&bad).await.unwrap();
        assert!(matches!(answer(&mut rx).await, Some(Msg::Failed(_)) | None));
    }
}

#[tokio::test]
async fn a_machine_with_nothing_on_the_desktop_port_says_so() {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = dead.local_addr().unwrap().port();
    drop(dead);
    let w = Arc::new(
        world_with("desk-none", fast(), move |r| {
            link_remote::serve_all_with(
                r,
                DesktopConfig {
                    http_port: port,
                    ..Default::default()
                },
            )
        })
        .await,
    );
    let open = open_fn(&w);
    let err = link_remote::desktop::local::probe(&open).await.unwrap_err();
    assert!(err.contains("no desktop"), "{err}");
}

#[tokio::test]
async fn an_older_machine_without_the_channel_is_named_as_too_old() {
    let w = Arc::new(world_with("desk-old", fast(), |_r| {}).await);
    let open = open_fn(&w);
    let err = link_remote::desktop::local::probe(&open).await.unwrap_err();
    assert!(err.contains("too old for desktop"), "{err}");
}

// ---- 3. HTTP and WebSocket, byte-exact --------------------------------------------------------

async fn http_and_websocket(s: Setup) {
    let port = s.local.port();
    let cookie = sign_in(&s.local).await;
    let ck = format!("Cookie: {cookie}\r\n");

    let r = raw(port, &get(port, "/hello", &ck)).await;
    assert_eq!(status(&r), 200);
    assert_eq!(body(&r), b"hello from the desktop");

    let big = pattern(2 * 1024 * 1024 + 123);
    let mut req = format!(
        "POST /echo HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{ck}Content-Length: {}\r\n\r\n",
        big.len()
    )
    .into_bytes();
    req.extend_from_slice(&big);
    let r = raw(port, &req).await;
    assert_eq!(status(&r), 200);
    assert!(body(&r) == big.as_slice(), "POST echo differs");

    let r = raw(port, &get(port, "/big", &ck)).await;
    assert!(
        body(&r) == pattern(3 * 1024 * 1024).as_slice(),
        "GET /big differs"
    );

    // the desktop never sees the guard cookie
    assert!(s
        .fake
        .heads
        .lock()
        .unwrap()
        .iter()
        .all(|h| !h.contains(&cookie)));

    // WebSocket echo through the same listener
    let mut req = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("Cookie", cookie.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("websocket upgrade");
    let msgs: Vec<Vec<u8>> = vec![b"one".to_vec(), pattern(100_000), vec![0, 1, 2, 255]];
    for m in &msgs {
        ws.send(tokio_tungstenite::tungstenite::Message::Binary(
            m.clone().into(),
        ))
        .await
        .unwrap();
        let got = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(got.into_data().to_vec(), *m);
    }
}

#[tokio::test]
async fn http_and_websocket_pass_byte_exact_over_the_platform_route() {
    http_and_websocket(setup("desk-http-p", false, patient()).await).await;
}

#[tokio::test]
async fn http_and_websocket_pass_byte_exact_over_the_direct_route() {
    http_and_websocket(setup("desk-http-d", true, patient()).await).await;
}

// ---- 4. media relay and the answer rewrite ----------------------------------------------------

async fn media(s: Setup) {
    let port = s.local.port();
    let cookie = sign_in(&s.local).await;
    let ck = format!("Cookie: {cookie}\r\n");
    let offer = serde_json::json!({"type": "offer", "sdp": "v=0\r\n"}).to_string();
    let post = format!(
        "POST /offer HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{ck}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{offer}",
        offer.len()
    );
    let r = raw(port, post.as_bytes()).await;
    assert_eq!(status(&r), 200, "{}", String::from_utf8_lossy(&r));
    let answer: serde_json::Value = serde_json::from_slice(body(&r)).unwrap();
    let sdp = answer["sdp"].as_str().unwrap();
    assert!(
        !sdp.contains(PUBLIC),
        "a public address reached the browser: {sdp}"
    );
    assert!(
        !sdp.contains(&s.fake.udp.port().to_string()),
        "the machine's port reached the browser"
    );
    for keep in [
        "a=ice-ufrag:UF",
        "a=ice-pwd:PWPWPWPWPWPWPWPWPWPWPW",
        "a=fingerprint:sha-256 AA:BB",
    ] {
        assert!(sdp.contains(keep), "{keep}");
    }
    let cands: Vec<&str> = sdp
        .lines()
        .filter(|l| l.starts_with("a=candidate:"))
        .collect();
    assert_eq!(cands.len(), 1, "{sdp}");
    let local_port: u16 = cands[0].split_whitespace().nth(5).unwrap().parse().unwrap();
    assert!(cands[0].contains(" 127.0.0.1 "), "{}", cands[0]);
    assert!(s.local.sockets().iter().any(|a| a.port() == local_port));

    // datagrams both ways: the "browser" is a loopback socket aiming at the candidate
    let browser = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = SocketAddr::from(([127, 0, 0, 1], local_port));
    for i in 0..20u8 {
        let d = [vec![i], pattern(1200)].concat();
        browser.send_to(&d, target).await.unwrap();
        let mut buf = vec![0u8; 2000];
        let (n, from) = tokio::time::timeout(Duration::from_secs(10), browser.recv_from(&mut buf))
            .await
            .expect("the datagram came back")
            .unwrap();
        assert_eq!(&buf[..n], d.as_slice());
        assert_eq!(from, target);
    }
    // a second offer replaces the first viewer: new socket, old one closed
    let r2 = raw(port, post.as_bytes()).await;
    assert_eq!(status(&r2), 200);
    let a2: serde_json::Value = serde_json::from_slice(body(&r2)).unwrap();
    let p2: u16 = a2["sdp"]
        .as_str()
        .unwrap()
        .lines()
        .find(|l| l.starts_with("a=candidate:"))
        .unwrap()
        .split_whitespace()
        .nth(5)
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(p2, local_port);
    let b2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    b2.send_to(b"hi", SocketAddr::from(([127, 0, 0, 1], p2)))
        .await
        .unwrap();
    let mut buf = [0u8; 16];
    let (n, _) = tokio::time::timeout(Duration::from_secs(10), b2.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n], b"hi");
    // the replaced viewer's socket is really closed: its port can be bound again
    port_frees_up(local_port).await;
    // many reloads keep one viewer: replaced relays release their media permits (the limit is 4)
    let mut p2 = p2;
    for _ in 0..6 {
        let r = raw(port, post.as_bytes()).await;
        assert_eq!(status(&r), 200, "{}", String::from_utf8_lossy(&r));
        let a: serde_json::Value = serde_json::from_slice(body(&r)).unwrap();
        let next = a["sdp"]
            .as_str()
            .unwrap()
            .lines()
            .find(|l| l.starts_with("a=candidate:"))
            .unwrap()
            .split_whitespace()
            .nth(5)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        port_frees_up(p2).await;
        p2 = next;
    }
    // every UDP source the desktop ever saw was loopback, and every socket here is bound to loopback
    assert!(s
        .fake
        .peers
        .lock()
        .unwrap()
        .iter()
        .all(|p| p.ip().is_loopback()));
    assert!(s
        .local
        .sockets()
        .iter()
        .all(|a| a.ip() == IpAddr::from([127, 0, 0, 1])));
    // dropping Local closes the current viewer's socket too
    let Setup { local, .. } = s;
    drop(local);
    port_frees_up(p2).await;
}

/// Wait (bounded) until a loopback UDP port can be bound: nothing keeps the old socket open.
async fn port_frees_up(port: u16) {
    for _ in 0..100 {
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("UDP port {port} is still held");
}

#[tokio::test]
async fn media_and_the_rewritten_answer_work_over_the_platform_route() {
    media(setup("desk-media-p", false, patient()).await).await;
}

#[tokio::test]
async fn media_and_the_rewritten_answer_work_over_the_direct_route() {
    media(setup("desk-media-d", true, patient()).await).await;
}

#[tokio::test]
async fn an_answer_with_no_usable_candidate_is_refused_not_passed_on() {
    // a desktop whose answer names only TCP: the browser gets a 502 page, never the raw answer
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hp = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut b = vec![0u8; 4096];
                let _ = s.read(&mut b).await;
                let body = r#"{"sdp":"v=0\r\na=candidate:1 1 tcp 1 203.0.113.7 9 typ host\r\n"}"#;
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    let w = Arc::new(
        world_with("desk-oddsdp", fast(), move |r| {
            link_remote::serve_all_with(
                r,
                DesktopConfig {
                    http_port: hp,
                    ..Default::default()
                },
            )
        })
        .await,
    );
    let (local, _log) = local_for(&w).await;
    let port = local.port();
    let cookie = sign_in(&local).await;
    let req = format!("POST /offer HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nContent-Length: 2\r\n\r\n{{}}");
    let r = raw(port, req.as_bytes()).await;
    assert_eq!(status(&r), 502);
    assert!(!String::from_utf8_lossy(&r).contains("203.0.113.7"));
}

// ---- 6. the local guard -----------------------------------------------------------------------

#[tokio::test]
async fn the_local_guard_forwards_nothing_without_the_cookie_the_host_and_the_secret() {
    let s = setup("desk-guard", false, patient()).await;
    let port = s.local.port();
    let entry = format!(
        "{}{}",
        link_remote::desktop::local::ENTRY,
        s.local.entry_secret()
    );

    // no cookie
    assert_eq!(status(&raw(port, &get(port, "/hello", "")).await), 403);
    assert_eq!(
        status(&raw(port, &get(port, "/hello", "Cookie: avrdesk=wrong\r\n")).await),
        403
    );
    // wrong secret in the entry address
    assert_eq!(
        status(&raw(port, &get(port, "/avr-desktop/nope", "")).await),
        403
    );
    // wrong Host, even with the right secret (DNS rebinding)
    for host in [
        "evil.example",
        "localhost",
        "127.0.0.1",
        "127.0.0.1:1",
        "[::1]",
    ] {
        let r = raw(
            port,
            format!("GET {entry} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes(),
        )
        .await;
        assert_eq!(status(&r), 403, "Host {host}");
    }
    // the secret was not spent by the refused attempts
    let cookie = sign_in(&s.local).await;
    // one-time: a second use of the address is refused
    assert_eq!(status(&raw(port, &get(port, &entry, "")).await), 403);
    // right cookie, wrong Host or a foreign Origin: refused
    let ck = format!("Cookie: {cookie}\r\n");
    let r = raw(
        port,
        format!("GET /hello HTTP/1.1\r\nHost: evil.example:{port}\r\n{ck}\r\n").as_bytes(),
    )
    .await;
    assert_eq!(status(&r), 403);
    let r = raw(
        port,
        &get(
            port,
            "/hello",
            &format!("{ck}Origin: http://evil.example\r\n"),
        ),
    )
    .await;
    assert_eq!(status(&r), 403);
    // nothing so far reached the desktop
    assert_eq!(s.fake.conns.load(Ordering::SeqCst), 0);
    // the right cookie works
    let r = raw(port, &get(port, "/hello", &ck)).await;
    assert_eq!(status(&r), 200);
    assert_eq!(s.fake.conns.load(Ordering::SeqCst), 1);
    // not-HTTP is closed without ceremony
    let r = raw(port, b"\x16\x03\x01garbage\r\n\r\n").await;
    assert!(status(&r) == 400 || r.is_empty());
    assert_eq!(s.fake.conns.load(Ordering::SeqCst), 1);
}

// ---- 7. deadlines -----------------------------------------------------------------------------

#[tokio::test]
async fn a_machine_that_goes_away_ends_open_requests_in_words_and_avr_recovers() {
    let s = setup("desk-away", false, patient()).await;
    let port = s.local.port();
    let cookie = sign_in(&s.local).await;
    let ck = format!("Cookie: {cookie}\r\n");
    assert_eq!(status(&raw(port, &get(port, "/hello", &ck)).await), 200);

    // a request in flight when the machine says goodbye
    let inflight = {
        let req = get(port, "/hang", &ck);
        tokio::spawn(async move { raw(port, &req).await })
    };
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while s.fake.heads.lock().unwrap().len() < 2 {
        assert!(std::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let said: Vec<_> =
        s.w.server
            .sessions()
            .sessions()
            .into_iter()
            .map(|x| tokio::spawn(async move { x.going_away().await }))
            .collect();
    let r = tokio::time::timeout(Duration::from_secs(10), inflight)
        .await
        .expect("the request ended")
        .unwrap();
    let _ = r; // whatever arrived before the goodbye; the point is that it ended
    for h in said {
        let _ = h.await;
    }
    let end = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let said_it = s
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("the machine went away"));
        if said_it {
            break;
        }
        assert!(
            std::time::Instant::now() < end,
            "never said the machine went away: {:?}",
            s.log.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // the machine is gone for good: a new request gets a 502 page within the deadline, not a hang
    s.w.door.set_mode(link_core::testkit::Mode::BlackHole);
    let t = std::time::Instant::now();
    let r = raw(port, &get(port, "/hello", &ck)).await;
    assert_eq!(status(&r), 502, "{}", String::from_utf8_lossy(&r));
    assert!(t.elapsed() < Duration::from_secs(25));

    // and when the machine is back, the next request just works
    s.w.door.set_mode(link_core::testkit::Mode::Forward);
    s.w.client.kick();
    let end = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let r = raw(port, &get(port, "/hello", &ck)).await;
        if status(&r) == 200 {
            break;
        }
        assert!(std::time::Instant::now() < end, "avr never recovered");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// ---- 5. loopback only -------------------------------------------------------------------------

#[tokio::test]
async fn every_socket_the_computer_side_opens_is_on_loopback() {
    let s = setup("desk-loopback", false, patient()).await;
    let cookie = sign_in(&s.local).await;
    let port = s.local.port();
    let offer = "{}";
    let post = format!("POST /offer HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nContent-Length: 2\r\n\r\n{offer}");
    assert_eq!(status(&raw(port, post.as_bytes()).await), 200);
    let socks = s.local.sockets();
    assert!(
        socks.len() >= 2,
        "a TCP listener and a UDP socket: {socks:?}"
    );
    assert!(
        socks.iter().all(|a| a.ip() == IpAddr::from([127, 0, 0, 1])),
        "{socks:?}"
    );
}
