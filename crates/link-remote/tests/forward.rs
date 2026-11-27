// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `fwd` / `rfwd`: port forwards both ways through the signed-in link, over the platform route and the direct route.

mod common;
use common::*;
use link_core::msg;
use link_core::{Liveness, Registry};
use link_remote::desktop::Msg as Pipe;
use link_remote::forward::{self, Expose, Forward, LogFn, OpenFn, Refused, Req};
use link_remote::{FWD, RFWD};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const N_CONNS: u8 = 24;
const SIZE: usize = 256 * 1024;
fn patient() -> Liveness {
    Liveness {
        interval: Duration::from_millis(500),
        timeout: Duration::from_secs(10),
    }
}

fn open_fn(w: &Arc<World>) -> OpenFn {
    let w = w.clone();
    Arc::new(move |ch| {
        let w = w.clone();
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(8), async {
                w.client.wait_online().await;
                w.client.open(ch, false).await.map_err(|e| e.to_string())
            })
            .await
            .map_err(|_| "no answer".to_string())?
        })
    })
}

fn log() -> (LogFn, Arc<Mutex<Vec<String>>>) {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let l = lines.clone();
    (Arc::new(move |t| l.lock().unwrap().push(t)), lines)
}

/// A TCP server that echoes every byte until the client half-closes, then says `bye`.
async fn echo_server() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = conns.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = s.write_all(b"bye").await;
            });
        }
    });
    (port, conns)
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    l.local_addr().unwrap().port()
}

/// Send `data`, half-close, and read everything back: it must be the data then `bye`.
async fn echo_roundtrip(mut s: TcpStream, data: Vec<u8>) {
    let (mut r, mut w) = s.split();
    let send = async {
        w.write_all(&data).await.unwrap();
        w.shutdown().await.unwrap();
    };
    let recv = async {
        let mut got = Vec::new();
        r.read_to_end(&mut got).await.unwrap();
        got
    };
    let (_, got) =
        tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(send, recv) })
            .await
            .expect("round trip in time");
    assert_eq!(got.len(), data.len() + 3);
    assert_eq!(&got[..data.len()], &data[..]);
    assert_eq!(&got[data.len()..], b"bye");
}

fn blob(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn listening_on_loopback_only(port: u16) -> bool {
    // /proc/net/tcp: local address hex, state 0A = LISTEN
    let want = format!(":{port:04X}");
    let mut found = false;
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(t) = std::fs::read_to_string(f) else {
            continue;
        };
        for line in t.lines().skip(1) {
            let c: Vec<&str> = line.split_whitespace().collect();
            if c.len() > 3 && c[1].ends_with(&want) && c[3] == "0A" {
                let ip = c[1].split(':').next().unwrap();
                assert!(
                    ip == "0100007F" || ip == "00000000000000000000000001000000",
                    "port {port} listens on {ip}, not loopback"
                );
                found = true;
            }
        }
    }
    found
}

// ---- sign-in -----------------------------------------------------------------------------------

async fn knock(w: &World, cred: Option<&str>, key: link_core::KeyPair, why: &str) {
    let mut c = client_config(w.door.url(), key, w.machine_key.public(), fast());
    c.credential = cred.map(link_core::Secret::new);
    let client = link_core::Client::start(c, Registry::new());
    let (target, conns) = echo_server().await;
    let rport = free_port();
    if tokio::time::timeout(Duration::from_millis(1500), client.wait_online())
        .await
        .is_ok()
    {
        if let Ok(s) = client.open(FWD, false).await {
            let (tx, mut rx) = msg::split(s);
            let _ = tx
                .send(
                    &Req::Connect {
                        host: String::new(),
                        port: target,
                    }
                    .encode(),
                )
                .await;
            let _ = tx.send(&Pipe::Data(b"hello".to_vec()).encode()).await;
            let got = tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await;
            assert!(matches!(got, Ok(None)), "{why}: fwd answered: {got:?}");
        }
        if let Ok(s) = client.open(RFWD, false).await {
            let (tx, mut rx) = msg::split(s);
            let _ = tx.send(&Req::Listen { port: rport }.encode()).await;
            let got = tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await;
            assert!(matches!(got, Ok(None)), "{why}: rfwd answered: {got:?}");
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        conns.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "{why}: reached the target"
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, rport))
            .await
            .is_err(),
        "{why}: the machine listens"
    );
}

#[tokio::test]
async fn a_wrong_or_missing_credential_or_unknown_device_opens_neither_forward() {
    let w = world("fwd-cred", fast()).await;
    knock(
        &w,
        Some("wrong_credential"),
        w.device_key.clone(),
        "wrong credential",
    )
    .await;
    knock(&w, None, w.device_key.clone(), "no credential").await;
    knock(
        &w,
        Some(CRED),
        link_core::KeyPair::generate(),
        "unknown device",
    )
    .await;
}

#[tokio::test]
async fn a_machine_opening_a_forward_toward_the_computer_is_refused() {
    let w = world("fwd-reverse", fast()).await;
    tokio::time::timeout(Duration::from_secs(5), w.client.wait_online())
        .await
        .unwrap();
    for ch in [FWD, RFWD] {
        let st = w.server.open(ch, false).await.unwrap();
        let (tx, mut rx) = msg::split(st);
        let _ = tx
            .send(
                &Req::Connect {
                    host: String::new(),
                    port: 80,
                }
                .encode(),
            )
            .await;
        let got = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
        assert!(
            matches!(got, Ok(None)),
            "{ch}: the computer answered: {got:?}"
        );
    }
}

#[tokio::test]
async fn an_older_machine_without_the_channels_closes_the_open() {
    let w = Arc::new(world_with("fwd-old", fast(), |_| {}).await);
    match forward::probe(&open_fn(&w)).await {
        Err(Refused::Closed { .. }) => {}
        other => panic!(
            "expected a closed stream, got {:?}",
            other.err().map(|_| "other")
        ),
    }
}

// ---- computer to machine -------------------------------------------------------------------------

async fn fwd_end_to_end(w: Arc<World>) {
    let (port, _) = echo_server().await;
    let (l, lines) = log();
    forward::probe(&open_fn(&w))
        .await
        .ok()
        .expect("machine serves fwd");
    let f = Forward::start(open_fn(&w), String::new(), port, 0, l)
        .await
        .unwrap();
    assert!(f.addr().ip().is_loopback(), "bound to {}", f.addr());
    assert!(listening_on_loopback_only(f.addr().port()));
    let at = f.addr();

    // many at once, a megabyte each, half-close both ways
    let mut jobs = Vec::new();
    for i in 0..N_CONNS {
        jobs.push(tokio::spawn(async move {
            let s = TcpStream::connect(at).await.unwrap();
            echo_roundtrip(s, blob(SIZE + i as usize, i)).await;
        }));
    }
    // a closed machine port fails that connection only
    let dead = Forward::start(open_fn(&w), String::new(), free_port(), 0, log().0)
        .await
        .unwrap();
    let mut s = TcpStream::connect(dead.addr()).await.unwrap();
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf))
        .await
        .expect("closes");
    assert!(n.is_err() || buf.is_empty());
    for j in jobs {
        j.await.unwrap();
    }
    assert!(
        lines.lock().unwrap().is_empty(),
        "{:?}",
        lines.lock().unwrap()
    );
}

#[tokio::test]
async fn computer_to_machine_over_the_platform_route() {
    fwd_end_to_end(Arc::new(world("fwd-platform", patient()).await)).await;
}

#[tokio::test]
async fn computer_to_machine_over_the_direct_route() {
    fwd_end_to_end(Arc::new(world_direct("fwd-direct", patient()).await)).await;
}

#[tokio::test]
async fn the_machine_refuses_port_zero_and_names_a_closed_port() {
    let w = world("fwd-ports", patient()).await;
    for (port, text) in [(0u16, "refused"), (free_port(), "nothing is listening")] {
        let s = w.open(FWD).await;
        let (tx, mut rx) = msg::split(s);
        tx.send(
            &Req::Connect {
                host: String::new(),
                port,
            }
            .encode(),
        )
        .await
        .unwrap();
        let a = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match Pipe::decode(&a) {
            Some(Pipe::Failed(t)) => assert!(t.contains(text), "{t}"),
            o => panic!("{o:?}"),
        }
    }
}

#[tokio::test]
async fn abandoned_half_closed_streams_give_their_slots_back() {
    // a target that takes connections and never answers or closes
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            held.push(s);
        }
    });
    let w = Arc::new(world("fwd-abandon", patient()).await);
    let ask = |w: &Arc<World>| {
        let w = w.clone();
        async move {
            let s = w.open(FWD).await;
            let (tx, mut rx) = msg::split(s);
            tx.send(
                &Req::Connect {
                    host: String::new(),
                    port,
                }
                .encode(),
            )
            .await
            .unwrap();
            let a = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            (Pipe::decode(&a), tx, rx)
        }
    };
    for _ in 0..140 {
        let (a, tx, rx) = ask(&w).await;
        if !matches!(a, Some(Pipe::Ready)) {
            // slots may still be coming back from earlier abandoned streams
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        tx.send(&Pipe::Eof.encode()).await.unwrap();
        tx.close().await;
        drop(rx);
    }
    let mut ready = false;
    for _ in 0..40 {
        let (a, tx, _rx) = ask(&w).await;
        if matches!(a, Some(Pipe::Ready)) {
            ready = true;
            tx.close().await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        ready,
        "abandoned half-closed streams still hold forward slots"
    );
}

#[tokio::test]
async fn the_host_comes_from_the_person_and_defaults_to_the_machines_own_loopback() {
    // a listener on 127.0.0.2 stands for "another host the machine can reach"
    let Ok(other) = TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).await else {
        return;
    };
    let port = other.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = other.accept().await {
            let _ = s.write_all(b"other host").await;
        }
    });
    let w = Arc::new(world("fwd-host", patient()).await);
    let ask = |host: &str| {
        let (w, host) = (w.clone(), host.to_string());
        async move {
            let s = w.open(FWD).await;
            let (tx, mut rx) = msg::split(s);
            tx.send(&Req::Connect { host, port }.encode())
                .await
                .unwrap();
            let a = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            Pipe::decode(&a)
        }
    };
    assert!(
        matches!(ask("").await, Some(Pipe::Failed(_))),
        "empty host must mean 127.0.0.1"
    );
    assert!(matches!(ask("127.0.0.2").await, Some(Pipe::Ready)));
    assert!(matches!(
        ask("no such host.invalid").await,
        Some(Pipe::Failed(_))
    ));
    assert!(matches!(ask("bad\nhost").await, Some(Pipe::Failed(_))));
}

#[tokio::test]
async fn a_unix_socket_on_the_computer_is_a_reverse_target() {
    let w = Arc::new(world("rfwd-unix", patient()).await);
    let sock = w.dir.join("svc.sock");
    let l = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let _ = s.write_all(b"from the socket").await;
        }
    });
    let rport = free_port();
    let _e = Expose::start(
        open_fn(&w),
        rport,
        format!("unix:{}", sock.display()),
        log().0,
    )
    .await
    .ok()
    .unwrap();
    let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, rport))
        .await
        .unwrap();
    let mut buf = vec![0u8; 15];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"from the socket");
}

// ---- machine to computer -------------------------------------------------------------------------

async fn rfwd_end_to_end(w: Arc<World>) {
    let (target, hits) = echo_server().await;
    let rport = free_port();
    let (l, lines) = log();
    let mut e = Expose::start(open_fn(&w), rport, format!("127.0.0.1:{target}"), l)
        .await
        .ok()
        .expect("listening");
    assert!(listening_on_loopback_only(rport));
    // a non-loopback address of this machine does not answer
    if let Some(ip) = own_ip() {
        assert!(
            TcpStream::connect((ip, rport)).await.is_err(),
            "reachable on {ip}"
        );
    }
    let mut jobs = Vec::new();
    for i in 0..N_CONNS {
        jobs.push(tokio::spawn(async move {
            let s = TcpStream::connect((Ipv4Addr::LOCALHOST, rport))
                .await
                .unwrap();
            echo_roundtrip(s, blob(SIZE + i as usize, i)).await;
        }));
    }
    for j in jobs {
        j.await.unwrap();
    }
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        N_CONNS as usize
    );
    assert!(
        lines.lock().unwrap().is_empty(),
        "{:?}",
        lines.lock().unwrap()
    );
    // the person's command ends: the machine stops listening
    let _ = tokio::time::timeout(Duration::from_millis(1), e.ended()).await;
    drop(e);
    let mut closed = false;
    for _ in 0..50 {
        if TcpStream::connect((Ipv4Addr::LOCALHOST, rport))
            .await
            .is_err()
        {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(closed, "the machine still listens after the command ended");
}

fn own_ip() -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(a) if !a.is_loopback() && !a.is_unspecified() => Some(a),
        _ => None,
    }
}

#[tokio::test]
async fn machine_to_computer_over_the_platform_route() {
    rfwd_end_to_end(Arc::new(world("rfwd-platform", patient()).await)).await;
}

#[tokio::test]
async fn machine_to_computer_over_the_direct_route() {
    rfwd_end_to_end(Arc::new(world_direct("rfwd-direct", patient()).await)).await;
}

#[tokio::test]
async fn the_machine_refuses_low_ports_and_ports_in_use_and_binds_nothing() {
    let w = Arc::new(world("rfwd-refuse", patient()).await);
    for port in [0u16, 22, 80, 1023] {
        match Expose::start(open_fn(&w), port, "127.0.0.1:1".into(), log().0).await {
            Err(Refused::Failed(t)) => assert!(t.contains("refused"), "{t}"),
            _ => panic!("port {port} was accepted"),
        }
    }
    let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let p = busy.local_addr().unwrap().port();
    match Expose::start(open_fn(&w), p, "127.0.0.1:1".into(), log().0).await {
        Err(Refused::Failed(t)) => assert!(t.contains("already in use"), "{t}"),
        _ => panic!("a busy port was accepted"),
    }
}

#[tokio::test]
async fn a_target_that_is_down_closes_that_connection_and_says_so() {
    let w = Arc::new(world("rfwd-down", patient()).await);
    let rport = free_port();
    let (l, lines) = log();
    let _e = Expose::start(open_fn(&w), rport, format!("127.0.0.1:{}", free_port()), l)
        .await
        .ok()
        .unwrap();
    let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, rport))
        .await
        .unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut buf))
        .await
        .expect("closed");
    assert!(buf.is_empty());
    assert!(lines
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("nothing answers")));
}

#[tokio::test]
async fn an_unknown_connection_id_is_refused() {
    let w = world("rfwd-id", patient()).await;
    let s = w.open(RFWD).await;
    let (tx, mut rx) = msg::split(s);
    tx.send(&Req::Accept { id: 42 }.encode()).await.unwrap();
    let a = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(Pipe::decode(&a), Some(Pipe::Failed(_))));
    let _ = SocketAddr::from(([127, 0, 0, 1], 0));
}
