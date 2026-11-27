// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Connection-layer tests. Everything goes through the fake front door on loopback.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_core::testkit::{FrontDoor, Mode};
use link_core::*;

const CRED: &str = "test_credential";

struct Rig {
    server: Server,
    door: FrontDoor,
    allowed: Arc<Mutex<HashSet<PublicKey>>>,
    machine_key: KeyPair,
    device_key: KeyPair,
}

fn fast() -> Liveness {
    Liveness {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(500),
    }
}

/// For tests that are not about liveness: a debug build on a loaded or single-CPU runner can starve the
/// heartbeat for longer than `fast()`'s timeout and the connection would be closed under the test.
fn patient() -> Liveness {
    Liveness {
        interval: Duration::from_millis(500),
        timeout: Duration::from_secs(60),
    }
}

async fn rig_with(server_reg: Arc<Registry>) -> Rig {
    rig_live(server_reg, fast()).await
}

async fn rig_live(server_reg: Arc<Registry>, live: Liveness) -> Rig {
    let machine_key = KeyPair::generate();
    let device_key = KeyPair::generate();
    let allowed = Arc::new(Mutex::new(HashSet::from([device_key.public()])));
    let a = allowed.clone();
    let server = Server::bind(
        0,
        machine_key.clone(),
        Arc::new(move |k| a.lock().unwrap().contains(k)),
        server_reg,
        live,
    )
    .await
    .unwrap();
    assert!(server.local_addr().ip().is_loopback());
    let door = FrontDoor::start(CRED, server.local_addr()).await;
    Rig {
        server,
        door,
        allowed,
        machine_key,
        device_key,
    }
}

fn cfg(r: &Rig, key: &KeyPair) -> ClientConfig {
    cfg_live(r, key, fast())
}

fn cfg_live(r: &Rig, key: &KeyPair, live: Liveness) -> ClientConfig {
    let mut c = ClientConfig::new(r.door.url(), key.clone());
    c.credential = Some(Secret::new(CRED));
    c.machine_key = Some(r.machine_key.public());
    c.liveness = live;
    c.backoff_min = Duration::from_millis(20);
    c.backoff_max = Duration::from_millis(200);
    c
}

async fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Echo handler: whatever arrives goes back.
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

async fn online(r: &Rig, key: &KeyPair) -> Client {
    online_live(r, key, fast()).await
}

async fn online_live(r: &Rig, key: &KeyPair, live: Liveness) -> Client {
    let c = Client::start(cfg_live(r, key, live), Registry::new());
    tokio::time::timeout(Duration::from_secs(5), c.wait_online())
        .await
        .expect("online");
    c
}

#[tokio::test]
async fn many_streams_share_a_small_pool_and_keep_order() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let c = online(&r, &r.device_key).await;
    until("pool of two", 5, || c.sessions().len() == 3).await;
    let mut tasks = vec![];
    for i in 0..40u32 {
        let mut s = c.open("echo", false).await.unwrap();
        tasks.push(tokio::spawn(async move {
            for n in 0..50u32 {
                let msg = format!("{i}:{n}");
                s.send(msg.as_bytes()).await.unwrap();
                let got = s.recv().await.unwrap();
                assert_eq!(&got[..], msg.as_bytes());
            }
            s.close().await;
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
}

#[tokio::test]
async fn close_marker_arrives_after_the_data() {
    let reg = Registry::new();
    let total = Arc::new(AtomicUsize::new(0));
    let t2 = total.clone();
    reg.handle("sink", move |mut s| {
        let t = t2.clone();
        tokio::spawn(async move {
            while let Some(b) = s.recv().await {
                t.fetch_add(b.len(), Ordering::SeqCst);
            }
            t.fetch_add(1_000_000_000, Ordering::SeqCst); // saw the close after all data
        });
    });
    let r = rig_with(reg).await;
    let c = online(&r, &r.device_key).await;
    let s = c.open("sink", false).await.unwrap();
    s.send(&vec![7u8; 1_000_000]).await.unwrap();
    s.close().await;
    until("close marker", 5, || {
        total.load(Ordering::SeqCst) == 1_001_000_000
    })
    .await;
}

/// Control must overtake bulk. Measured in bytes, not time: how much bulk reached the far side between a ping
/// leaving and its reply coming back. Behind a FIFO queue that is about a whole window; with control first it is a
/// few frames. Bytes per round trip do not depend on how fast the runner is (a slow one moves fewer bytes per ms
/// and takes more ms per round trip), so this holds on one CPU. The priority rule itself is also unit-tested in
/// session.rs (`control_frames_jump_the_bulk_queue`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_is_not_delayed_by_saturated_bulk() {
    let delivered = Arc::new(AtomicUsize::new(0));
    let d2 = delivered.clone();
    let reg = Registry::new();
    echo(&reg, "ctl");
    reg.handle("bulk", move |mut s| {
        let d = d2.clone();
        tokio::spawn(async move {
            while let Some(b) = s.recv().await {
                d.fetch_add(b.len(), Ordering::SeqCst);
            }
        });
    });
    // Not about liveness: a starved heartbeat on a slow runner must not close the connection.
    let r = rig_live(reg, patient()).await;
    let c = online_live(&r, &r.device_key, patient()).await;
    // Saturate bulk: a stream running flat out until stopped.
    let bulk = c.open("bulk", false).await.unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let pump = tokio::spawn(async move {
        let block = vec![1u8; 64 * 1024];
        while !stop2.load(Ordering::SeqCst) {
            if bulk.send(&block).await.is_err() {
                break;
            }
        }
    });
    until("bulk is flowing", 30, || {
        delivered.load(Ordering::SeqCst) > link_core::session::WINDOW
    })
    .await;
    let mut ctl = c.open("ctl", true).await.unwrap();
    let mut between = Vec::new();
    for _ in 0..30 {
        let before = delivered.load(Ordering::SeqCst);
        ctl.send(b"ping").await.unwrap();
        // every wait has a deadline; this one only guards against a deadlock
        tokio::time::timeout(Duration::from_secs(30), ctl.recv())
            .await
            .expect("control reply while bulk saturates the link")
            .unwrap();
        between.push(delivered.load(Ordering::SeqCst) - before);
        assert!(
            !pump.is_finished(),
            "bulk must still be running during the measurement"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    between.sort();
    let median = between[between.len() / 2];
    println!(
        "bulk bytes delivered during a control round trip: median {median}, worst {}",
        between[between.len() - 1]
    );
    assert!(
        median < link_core::session::WINDOW / 2,
        "control waited behind about {median} bytes of bulk (window {})",
        link_core::session::WINDOW
    );
    stop.store(true, Ordering::SeqCst);
    pump.abort();
}

// Several threads: with the 4 MiB window a debug build spends longer than the fast liveness timeout encrypting one window on a single thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_reader_pauses_the_sender_with_bounded_memory() {
    let reg = Registry::new();
    let (go_tx, go_rx) = tokio::sync::watch::channel(false);
    let got = Arc::new(AtomicUsize::new(0));
    let g2 = got.clone();
    reg.handle("slow", move |mut s| {
        let mut go = go_rx.clone();
        let g = g2.clone();
        tokio::spawn(async move {
            let _ = go.wait_for(|v| *v).await; // do not read at all until told
            while let Some(b) = s.recv().await {
                g.fetch_add(b.len(), Ordering::SeqCst);
            }
        });
    });
    // Not about liveness: the sender sits blocked for a while and a slow runner must not close the connection.
    let r = rig_live(reg, patient()).await;
    let c = online_live(&r, &r.device_key, patient()).await;
    let s = Arc::new(c.open("slow", false).await.unwrap());
    let sent = Arc::new(AtomicUsize::new(0));
    let (s2, sent2) = (s.clone(), sent.clone());
    let sender = tokio::spawn(async move {
        let block = vec![0u8; 16 * 1024];
        for _ in 0..640 {
            // 10 MB in all
            s2.send(&block).await.unwrap();
            sent2.fetch_add(block.len(), Ordering::SeqCst);
        }
    });
    // The window must fill and then hold; wait for the sender to stop moving rather than for a fixed time.
    let mut last = usize::MAX;
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let now = sent.load(Ordering::SeqCst);
        if now > 0 && now == last {
            break;
        }
        assert!(
            Instant::now() < end,
            "the sender never settled at the window"
        );
        last = now;
    }
    let stuck = sent.load(Ordering::SeqCst);
    assert!(
        stuck <= link_core::session::WINDOW,
        "sender pushed {stuck} bytes at a reader that reads nothing"
    );
    assert!(stuck > 0, "the window should have filled");
    assert!(!sender.is_finished());
    go_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), sender)
        .await
        .expect("sender resumes when the reader reads")
        .unwrap();
    until("all bytes read", 10, || {
        got.load(Ordering::SeqCst) == 640 * 16 * 1024
    })
    .await;
}

#[tokio::test]
async fn reconnects_and_reregisters_on_both_sides() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let server_hooks = Arc::new(AtomicUsize::new(0));
    let sh = server_hooks.clone();
    reg.on_session(move |_| {
        sh.fetch_add(1, Ordering::SeqCst);
    });
    let r = rig_with(reg).await;
    let client_reg = Registry::new();
    echo(&client_reg, "echo-back"); // the computer also serves a channel
    let client_hooks = Arc::new(AtomicUsize::new(0));
    let ch = client_hooks.clone();
    client_reg.on_session(move |_| {
        ch.fetch_add(1, Ordering::SeqCst);
    });
    let mut c = Client::start(cfg(&r, &r.device_key), client_reg);
    c.wait_online().await;
    until("pool", 5, || c.sessions().len() == 3).await;
    let (h1, k1) = (
        server_hooks.load(Ordering::SeqCst),
        client_hooks.load(Ordering::SeqCst),
    );
    assert_eq!((h1, k1), (3, 3));
    r.door.kill_connections();
    until("sessions notice", 5, || {
        c.sessions().is_empty() || c.sessions().sessions().iter().all(|s| s.is_closed())
    })
    .await;
    until("back to a full pool", 10, || c.sessions().len() == 3).await;
    assert!(
        server_hooks.load(Ordering::SeqCst) >= 6,
        "hooks run again on the machine side"
    );
    assert!(
        client_hooks.load(Ordering::SeqCst) >= 6,
        "hooks run again on the computer side"
    );
    // handlers registered once still work after the reconnect, in both directions
    let mut s = c.open("echo", false).await.unwrap();
    s.send(b"hi").await.unwrap();
    assert_eq!(&s.recv().await.unwrap()[..], b"hi");
    let mut back = r.server.open("echo-back", false).await.unwrap();
    back.send(b"yo").await.unwrap();
    assert_eq!(&back.recv().await.unwrap()[..], b"yo");
    let _ = &mut c;
}

#[tokio::test]
async fn only_one_connection_attempt_at_a_time() {
    let r = rig_with(Registry::new()).await;
    r.door.set_mode(Mode::BlackHole);
    let c = Client::start(cfg(&r, &r.device_key), Registry::new());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(r.door.attempts() >= 1);
    assert_eq!(
        r.door.peak_pending(),
        1,
        "a second attempt started while one was open"
    );
    // the first attempt is still open; nothing connected
    assert!(c.sessions().is_empty());
}

#[tokio::test]
async fn backoff_spaces_out_attempts_and_recovers_when_the_path_returns() {
    let r = rig_with(Registry::new()).await;
    r.door.set_mode(Mode::Unavailable(0));
    let mut conf = cfg(&r, &r.device_key);
    conf.unavailable_attempts = 1000;
    let c = Client::start(conf, Registry::new());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let n = r.door.attempts();
    assert!(
        (2..=40).contains(&n),
        "attempts in 1 s with 20..200 ms backoff: {n}"
    );
    r.door.set_mode(Mode::Forward);
    tokio::time::timeout(Duration::from_secs(5), c.wait_online())
        .await
        .expect("recovers with nothing restarted");
}

#[tokio::test]
async fn stopped_machine_is_not_woken_in_a_loop() {
    let r = rig_with(Registry::new()).await;
    r.door.set_mode(Mode::Unavailable(0));
    let mut conf = cfg(&r, &r.device_key);
    conf.unavailable_attempts = 3;
    conf.unavailable_pause = Duration::from_secs(3600);
    let c = Client::start(conf, Registry::new());
    until("machine stopped state", 5, || {
        c.state() == LinkState::Unavailable
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let n = r.door.attempts();
    assert_eq!(
        n, 3,
        "after {n} requests the client must park, not keep waking the machine"
    );
    r.door.set_mode(Mode::Forward);
    c.kick();
    tokio::time::timeout(Duration::from_secs(5), c.wait_online())
        .await
        .expect("kick retries at once");
}

#[tokio::test]
async fn liveness_detects_a_dead_peer_on_both_sides() {
    let r = rig_with(Registry::new()).await;
    let c = online(&r, &r.device_key).await;
    until("server side up", 5, || !r.server.sessions().is_empty()).await;
    let sessions = c.sessions().sessions();
    let theirs = r.server.sessions().sessions();
    r.door.pause(true); // traffic vanishes, no close, no reset
    let t = Instant::now();
    for s in sessions.iter().chain(theirs.iter()) {
        tokio::time::timeout(Duration::from_secs(3), s.closed())
            .await
            .expect("a silent peer is detected");
    }
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn going_away_is_a_clean_goodbye() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let c = online(&r, &r.device_key).await;
    until("server side up", 5, || !r.server.sessions().is_empty()).await;
    let theirs = r.server.sessions().sessions();
    let mut s = c.open("echo", false).await.unwrap();
    s.send(b"x").await.unwrap();
    s.recv().await.unwrap();
    c.shutdown().await;
    for t in &theirs {
        tokio::time::timeout(Duration::from_secs(3), t.closed())
            .await
            .unwrap();
        assert!(
            t.peer_left_on_purpose(),
            "the machine saw a goodbye, not a fault"
        );
    }
    assert!(
        s.recv().await.is_none(),
        "streams end when the session does"
    );
}

// ---- sign-in and keys (D2) ----

async fn nothing_served(r: &Rig, c: &Client) {
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(c.sessions().is_empty(), "no channel may open");
    assert!(
        r.server.sessions().is_empty(),
        "the machine must hold no session"
    );
    assert!(c.open("echo", false).await.is_err());
    assert_ne!(c.state(), LinkState::Online);
}

#[tokio::test]
async fn missing_platform_credential_gets_nothing() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let mut conf = cfg(&r, &r.device_key);
    conf.credential = None;
    let c = Client::start(conf, Registry::new());
    nothing_served(&r, &c).await;
    assert_eq!(c.state(), LinkState::Refused);
}

#[tokio::test]
async fn invalid_platform_credential_gets_nothing() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let mut conf = cfg(&r, &r.device_key);
    conf.credential = Some(Secret::new("wrong_credential"));
    let c = Client::start(conf, Registry::new());
    nothing_served(&r, &c).await;
}

#[tokio::test]
async fn unknown_device_key_gets_nothing() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let stranger = KeyPair::generate(); // has the platform credential but is not on the machine's list
    let c = Client::start(cfg(&r, &stranger), Registry::new());
    nothing_served(&r, &c).await;
}

#[tokio::test]
async fn wrong_machine_key_is_refused_by_the_device() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let mut conf = cfg(&r, &r.device_key);
    conf.machine_key = Some(KeyPair::generate().public()); // pinned something else
    let c = Client::start(conf, Registry::new());
    nothing_served(&r, &c).await;
}

#[tokio::test]
async fn garbage_instead_of_a_handshake_is_dropped() {
    let r = rig_with(Registry::new()).await;
    use tokio_tungstenite::tungstenite::Message;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}", r.server.local_addr()))
        .await
        .unwrap();
    use futures_util::SinkExt;
    ws.send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.server.sessions().is_empty());
}

#[tokio::test]
async fn removing_one_device_stops_it_and_no_other() {
    let reg = Registry::new();
    echo(&reg, "echo");
    let r = rig_live(reg, patient()).await;
    let key_b = KeyPair::generate();
    r.allowed.lock().unwrap().insert(key_b.public());
    let a = online_live(&r, &r.device_key, patient()).await;
    let b = online_live(&r, &key_b, patient()).await;
    until("both attached", 5, || r.server.sessions().len() >= 6).await;
    r.allowed.lock().unwrap().remove(&r.device_key.public());
    // A's open sessions are closed by the machine, and A cannot come back
    until("A dropped", 5, || a.sessions().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(a.sessions().is_empty(), "A stays out");
    assert!(a.open("echo", false).await.is_err());
    // B keeps working, untouched
    assert_eq!(b.sessions().len(), 3);
    let mut s = b.open("echo", false).await.unwrap();
    s.send(b"still here").await.unwrap();
    assert_eq!(&s.recv().await.unwrap()[..], b"still here");
}

#[tokio::test]
async fn a_dead_session_releases_its_tasks_and_state() {
    let r = rig_with(Registry::new()).await;
    let c = online(&r, &r.device_key).await;
    until("server side up", 5, || !r.server.sessions().is_empty()).await;
    let mine: Vec<Session> = c
        .sessions()
        .sessions()
        .into_iter()
        .chain(r.server.sessions().sessions())
        .collect();
    r.door.pause(true); // silent peer: no close frame, no reset
    for s in &mine {
        tokio::time::timeout(Duration::from_secs(3), s.closed())
            .await
            .expect("a silent peer is detected");
    }
    // the writer is idle on its queue; it must be stopped, not left holding the session alive
    let n = mine.len();
    until("writer, reader and ticker released", 3, || {
        mine.iter().all(|s| s.live_refs() <= 2)
    })
    .await;
    assert!(n > 0);
}

// ---- what a machine's address can answer: each has its own state; none says "gone" by itself ----

#[tokio::test]
async fn a_refused_sign_in_an_unknown_address_a_login_redirect_a_stopped_machine_and_no_answer_are_five_states(
) {
    async fn state_for(mode: Mode) -> LinkState {
        let r = rig_with(Registry::new()).await;
        r.door.set_mode(mode);
        let c = Client::start(cfg(&r, &r.device_key), Registry::new());
        tokio::time::sleep(Duration::from_millis(700)).await;
        c.state()
    }
    for code in [401u16, 403] {
        assert_eq!(
            state_for(Mode::Status(code)).await,
            LinkState::Refused,
            "HTTP {code}"
        );
    }
    assert_eq!(
        state_for(Mode::Status(404)).await,
        LinkState::AddressUnknown,
        "HTTP 404"
    );
    assert_eq!(
        state_for(Mode::Status(302)).await,
        LinkState::Redirected,
        "HTTP 302"
    );
    assert_eq!(
        state_for(Mode::Unavailable(30)).await,
        LinkState::Unavailable,
        "HTTP 503"
    );
    let r = rig_with(Registry::new()).await;
    r.door.set_mode(Mode::BlackHole);
    let mut conf = cfg(&r, &r.device_key);
    conf.connect_timeout = Duration::from_millis(300);
    let c = Client::start(conf, Registry::new());
    until("no answer", 5, || c.state() == LinkState::NoAnswer).await;
}

/// `Stream::closer`: ends one stream from another task. The holder's reads end and its sends fail, the other side sees the close, and the
/// session and its other streams go on.
#[tokio::test]
async fn a_closer_ends_one_stream_and_leaves_the_session_and_the_others() {
    let reg = Registry::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Stream, StreamCloser)>();
    reg.handle("held", move |s| {
        let c = s.closer();
        let _ = tx.send((s, c));
    });
    echo(&reg, "echo");
    let r = rig_with(reg).await;
    let c = online(&r, &r.device_key).await;
    let mut a = c.open("held", false).await.unwrap();
    let mut other = c.open("echo", false).await.unwrap();
    a.send(b"hello").await.unwrap();
    let (mut held, closer) = rx.recv().await.unwrap();
    assert_eq!(&held.recv().await.unwrap()[..], b"hello");
    assert!(closer.is_open());
    closer.close().await;
    assert!(!closer.is_open());
    // the holder: reads end, sends fail
    assert!(held.recv().await.is_none());
    assert!(held.send(b"late").await.is_err());
    // the other side was told
    assert!(tokio::time::timeout(Duration::from_secs(5), a.recv())
        .await
        .unwrap()
        .is_none());
    // closing twice is nothing; the session and its other streams are fine
    closer.close().await;
    other.send(b"still here").await.unwrap();
    assert_eq!(&other.recv().await.unwrap()[..], b"still here");
}
