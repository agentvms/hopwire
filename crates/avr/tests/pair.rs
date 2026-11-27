// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Pairing two computers with a short code (`docs/pairing.md`), against a fake hub that implements `docs/mailbox.md`: loopback port 0,
//! fake keys, an injectable clock. Nothing waits for real minutes.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use avr::pair::{self, Kind, PairError, Paired, Timeouts};
use avr::peers;
use common::hub::{Hub, Knobs, Side};
use common::Computer;
use link_core::{Client, ClientConfig, Liveness, Registry, Server};

type Outcome = Result<Paired, PairError>;

/// A opens, B types what A showed (after `typed` has had its way with it). Both outcomes, and the code A showed.
async fn run_pair(
    hub: &Hub,
    a: &Computer,
    b: &Computer,
    typed: impl FnOnce(&str) -> String,
) -> (Outcome, Outcome, String) {
    let (dir, key, opts) = (a.dir.clone(), a.key.clone(), a.opts(&hub.url));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ta = tokio::spawn(async move {
        let mut tx = Some(tx);
        pair::open(&dir, &key, &opts, move |c| {
            if let Some(t) = tx.take() {
                let _ = t.send(c.to_string());
            }
        })
        .await
    });
    let code = rx.await.expect("the opener showed a code");
    let rb = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), &typed(&code)).await;
    (ta.await.unwrap(), rb, code)
}

fn same(c: &str) -> String {
    c.to_string()
}

/// The same mailbox number, a different last word.
fn wrong(c: &str) -> String {
    let (head, last) = c.rsplit_once('-').unwrap();
    format!("{head}-{}", if last == "zebra" { "acorn" } else { "zebra" })
}

fn number(code: &str) -> u32 {
    code.split('-').next().unwrap().parse().unwrap()
}

fn nothing_written(c: &Computer) {
    assert!(
        c.peers().is_empty(),
        "{}: the peer list must be empty",
        c.name
    );
    assert!(
        !c.dir.join("peers").exists(),
        "{}: no peer list was created",
        c.name
    );
    assert!(
        !c.dir.join("peer-secrets").exists(),
        "{}: no secret was stored",
        c.name
    );
}

fn quick() -> Timeouts {
    Timeouts {
        connect: Duration::from_millis(300),
        reply: Duration::from_millis(300),
        step: Duration::from_millis(300),
        run: Duration::from_millis(600),
        courtesy: Duration::from_millis(200),
    }
}

fn patient() -> Liveness {
    Liveness {
        interval: Duration::from_secs(3600),
        timeout: Duration::from_secs(7200),
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---- done-when 1: the fail-first test ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn pair_then_session() {
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, _) = run_pair(&hub, &a, &b, same).await;
    let (pa, pb) = (ra.unwrap(), rb.unwrap());
    assert_eq!((pa.name.as_str(), pa.key), ("bob", b.key.public()));
    assert_eq!((pb.name.as_str(), pb.key), ("alice", a.key.public()));
    assert_eq!(pa.fingerprint, b.key.public().fingerprint());
    assert!(
        pa.notes.is_empty() && pb.notes.is_empty(),
        "{:?} {:?}",
        pa.notes,
        pb.notes
    );

    // A serves a channel to its peers, B dials A: each side's own list lets the other in.
    let reg = Registry::new();
    peers::handle(&reg, &a.dir, "echo", |mut s| {
        tokio::spawn(async move {
            while let Some(m) = s.recv().await {
                let _ = s.send(&m).await;
            }
        });
    });
    let server = Server::bind(0, a.key.clone(), peers::allow(&a.dir), reg, patient())
        .await
        .unwrap();
    assert!(server.local_addr().ip().is_loopback());
    let client = peers::connect(
        &b.dir,
        "alice",
        &format!("ws://{}", server.local_addr()),
        b.key.clone(),
        Registry::new(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), client.wait_online())
        .await
        .expect("B reaches A");
    let mut s = client.open("echo", false).await.unwrap();
    s.send(b"hello over a pairing").await.unwrap();
    assert_eq!(&s.recv().await.unwrap()[..], b"hello over a pairing");
}

// ---- done-when 2a: one guess --------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_wrong_code_fails_on_both_sides_writes_nothing_and_closes_the_mailbox() {
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, code) = run_pair(&hub, &a, &b, wrong).await;
    assert_eq!(ra.unwrap_err().kind, Kind::Mismatch);
    let e = rb.unwrap_err();
    assert_eq!(e.kind, Kind::Mismatch);
    assert!(e.message.contains("Nothing was saved"), "{e}");
    nothing_written(&a);
    nothing_written(&b);
    hub.closed(number(&code)).await;
    // the right code now finds nothing: one guess per code
    let late = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), &code)
        .await
        .unwrap_err();
    assert_eq!(late.kind, Kind::Unknown, "{late}");
    nothing_written(&b);
}

#[tokio::test]
async fn a_code_this_computer_already_used_is_refused_without_asking_the_hub() {
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (_, rb, code) = run_pair(&hub, &a, &b, wrong).await;
    assert_eq!(rb.unwrap_err().kind, Kind::Mismatch);
    let before = hub.connections();
    let again = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), &wrong(&code))
        .await
        .unwrap_err();
    assert_eq!(again.kind, Kind::Spent);
    assert!(again.message.contains("ask for a new one"));
    assert_eq!(hub.connections(), before, "no connection was made");
    let spent = std::fs::read_to_string(b.dir.join("pair-spent")).unwrap();
    assert!(!spent.contains("zebra"), "only a digest is kept");
}

#[tokio::test]
async fn a_code_that_does_not_parse_is_refused_before_the_hub_is_contacted() {
    let hub = Hub::start().await;
    let b = Computer::new("bob");
    for typed in ["", "7-violit-anchor", "violet-anchor", "7-violet"] {
        let e = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), typed)
            .await
            .unwrap_err();
        assert_eq!(e.kind, Kind::BadCode, "{typed:?}");
    }
    assert_eq!(hub.connections(), 0);
    nothing_written(&b);
}

// ---- done-when 2b: expiry (injected clock) --------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_code_older_than_ten_minutes_fails_and_writes_nothing() {
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (dir, key, opts) = (a.dir.clone(), a.key.clone(), a.opts(&hub.url));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ta = tokio::spawn(async move {
        let mut tx = Some(tx);
        pair::open(&dir, &key, &opts, move |c| {
            let _ = tx.take().map(|t| t.send(c.to_string()));
        })
        .await
    });
    let code = rx.await.unwrap();
    a.clock.advance(Duration::from_secs(601)); // no real waiting
    let rb = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), &code).await;
    let ra = ta.await.unwrap();
    assert_eq!(ra.unwrap_err().kind, Kind::Expired);
    assert!(rb.is_err());
    nothing_written(&a);
    nothing_written(&b);
}

#[tokio::test]
async fn a_hub_that_expires_the_mailbox_ends_both_sides_with_nothing_written() {
    let hub = Hub::with(Knobs {
        expire_on_join: true,
        ..Default::default()
    })
    .await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, _) = run_pair(&hub, &a, &b, same).await;
    assert_eq!(ra.unwrap_err().kind, Kind::Expired);
    assert_eq!(rb.unwrap_err().kind, Kind::Expired);
    nothing_written(&a);
    nothing_written(&b);
}

#[tokio::test]
async fn joining_just_before_the_deadline_leaves_the_opener_nothing_to_write() {
    // B joins at 599 s of A's ten minutes; B's last message reaches A after the deadline.
    let a = Arc::new(Computer::new("alice"));
    let a2 = a.clone();
    let hub = Hub::with(Knobs {
        before_deliver: Some(Arc::new(move |to, k| {
            if to == Side::A && k == 2 {
                a2.clock.advance(Duration::from_secs(5));
            }
        })),
        ..Default::default()
    })
    .await;
    let b = Computer::new("bob");
    let (dir, key, opts) = (a.dir.clone(), a.key.clone(), a.opts(&hub.url));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ta = tokio::spawn(async move {
        let mut tx = Some(tx);
        pair::open(&dir, &key, &opts, move |c| {
            let _ = tx.take().map(|t| t.send(c.to_string()));
        })
        .await
    });
    let code = rx.await.unwrap();
    a.clock.advance(Duration::from_secs(599));
    let rb = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), &code).await;
    let ra = ta.await.unwrap();
    assert_eq!(
        ra.unwrap_err().kind,
        Kind::Expired,
        "A refuses to commit after its deadline"
    );
    nothing_written(&a);
    // B had everything it needed: its side stands, and says the other did not confirm. A half pair is inert.
    let pb = rb.unwrap();
    assert!(
        pb.notes.iter().any(|n| n.contains("did not confirm")),
        "{:?}",
        pb.notes
    );
    assert!(!peers::allowed(&a.dir, &b.key.public()), "A never lists B");
}

#[tokio::test]
async fn waiting_for_the_storage_lock_cannot_carry_a_commit_past_the_deadline() {
    // B's last check before the commit passes; then the lock is busy, the code's ten minutes run out while B waits, and B writes nothing.
    let b = Arc::new(Computer::new("bob"));
    let (b2, held) = (b.clone(), std::sync::Mutex::new(Some(())));
    let hub = Hub::with(Knobs {
        before_deliver: Some(Arc::new(move |to, k| {
            if to == Side::B && k == 2 && held.lock().unwrap().take().is_some() {
                let (dir, clock) = (b2.dir.clone(), b2.clock.clone());
                let guard = peers::lock(&dir).unwrap();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(250));
                    clock.advance(Duration::from_secs(601));
                    std::thread::sleep(Duration::from_millis(250));
                    drop(guard);
                });
            }
        })),
        ..Default::default()
    })
    .await;
    let a = Computer::new("alice");
    let (_, rb, _) = run_pair(&hub, &a, &b, same).await;
    assert_eq!(rb.unwrap_err().kind, Kind::Expired);
    nothing_written(&b);
}

#[tokio::test]
async fn a_hub_reporting_a_huge_ttl_cannot_extend_the_claimer_past_ten_minutes() {
    let b = Arc::new(Computer::new("bob"));
    let b2 = b.clone();
    let hub = Hub::with(Knobs {
        ttl_s: Some(u32::MAX),
        before_deliver: Some(Arc::new(move |to, k| {
            if to == Side::B && k == 2 {
                b2.clock.advance(Duration::from_secs(601));
            }
        })),
        ..Default::default()
    })
    .await;
    let a = Computer::new("alice");
    let (_, rb, _) = run_pair(&hub, &a, &b, same).await;
    assert_eq!(rb.unwrap_err().kind, Kind::Expired);
    nothing_written(&b);
}

// ---- done-when 2c: the hub learns nothing ---------------------------------------------------------------------------------------------

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn the_hub_sees_no_key_material_no_secret_and_no_code() {
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, code) = run_pair(&hub, &a, &b, same).await;
    ra.unwrap();
    rb.unwrap();
    let seen = hub.bytes();
    assert!(seen.len() > 300, "the hub relayed the whole exchange");
    let secret = peers::secret_for(&a.dir, &b.key.public()).expect("A stored the pair secret");
    assert_eq!(
        peers::secret_for(&b.dir, &a.key.public()),
        Some(secret),
        "both derived the same secret"
    );
    let mut needles: Vec<(&str, Vec<u8>)> = vec![
        ("A's key", a.key.public().0.to_vec()),
        ("B's key", b.key.public().0.to_vec()),
        ("A's key in hex", a.key.public().to_hex().into_bytes()),
        ("B's key in hex", b.key.public().to_hex().into_bytes()),
        ("the pair secret", secret.to_vec()),
        ("the code", code.clone().into_bytes()),
        ("A's name", b"alice".to_vec()),
        ("B's name", b"bob".to_vec()),
    ];
    for w in code.split('-').skip(1) {
        needles.push(("a word of the code", w.as_bytes().to_vec()));
    }
    for (what, n) in needles {
        assert!(!contains(&seen, &n), "the hub saw {what}");
    }
}

// ---- the hub's own answers and silences ---------------------------------------------------------------------------------------------------

#[tokio::test]
async fn every_hub_error_gives_its_own_plain_message_on_either_side() {
    for (r, kind, words) in [
        (1u8, Kind::Unknown, "no such code"),
        (2, Kind::Full, "in use by someone else"),
        (3, Kind::Expired, "expired"),
        (5, Kind::NotAHub, "not a mailbox hub"),
        (6, Kind::Busy, "busy"),
    ] {
        let hub = Hub::with(Knobs {
            err_first: Some(r),
            ..Default::default()
        })
        .await;
        let (a, b) = (Computer::new("alice"), Computer::new("bob"));
        let e = pair::open(&a.dir, &a.key, &a.opts(&hub.url), |_| {})
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.contains(words)),
            (kind, true),
            "open, reason {r}: {e}"
        );
        let e = pair::claim(&b.dir, &b.key, &b.opts(&hub.url), "7-violet-anchor")
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.contains(words)),
            (kind, true),
            "claim, reason {r}: {e}"
        );
        nothing_written(&a);
        nothing_written(&b);
    }
}

#[tokio::test]
async fn a_second_claimer_gets_full_and_does_not_disturb_the_first() {
    let hub = Hub::with(Knobs {
        silent_after_joined: true,
        ..Default::default()
    })
    .await;
    let (a, b, c) = (
        Computer::new("alice"),
        Computer::new("bob"),
        Computer::new("carol"),
    );
    let (dir, key, mut opts) = (a.dir.clone(), a.key.clone(), a.opts(&hub.url));
    opts.timeouts = quick();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ta = tokio::spawn(async move {
        let mut tx = Some(tx);
        pair::open(&dir, &key, &opts, move |c| {
            let _ = tx.take().map(|t| t.send(c.to_string()));
        })
        .await
    });
    let code = rx.await.unwrap();
    let (bd, bk, mut bo) = (b.dir.clone(), b.key.clone(), b.opts(&hub.url));
    bo.timeouts = quick();
    let c1 = code.clone();
    let tb = tokio::spawn(async move { pair::claim(&bd, &bk, &bo, &c1).await });
    until("B joined", || {
        hub.log().iter().any(|r| r.frame.first() == Some(&3))
    })
    .await;
    let e = pair::claim(&c.dir, &c.key, &c.opts(&hub.url), &code)
        .await
        .unwrap_err();
    assert_eq!(e.kind, Kind::Full);
    nothing_written(&c);
    let _ = (ta.await, tb.await);
}

#[tokio::test]
async fn a_hub_that_never_answers_ends_each_attempt_within_its_deadline() {
    let hub = Hub::with(Knobs {
        never_answer: true,
        ..Default::default()
    })
    .await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let mut oa = a.opts(&hub.url);
    oa.timeouts = quick();
    let t = Instant::now();
    let e = pair::open(&a.dir, &a.key, &oa, |_| {}).await.unwrap_err();
    assert_eq!(e.kind, Kind::Timeout, "{e}");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    let mut ob = b.opts(&hub.url);
    ob.timeouts = quick();
    let t = Instant::now();
    let e = pair::claim(&b.dir, &b.key, &ob, "7-violet-anchor")
        .await
        .unwrap_err();
    assert_eq!(e.kind, Kind::Timeout, "{e}");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    nothing_written(&a);
    nothing_written(&b);
}

#[tokio::test]
async fn a_hub_that_goes_silent_after_joining_ends_both_sides_within_the_run_deadline() {
    let hub = Hub::with(Knobs {
        silent_after_joined: true,
        ..Default::default()
    })
    .await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (dir, key, mut opts) = (a.dir.clone(), a.key.clone(), a.opts(&hub.url));
    opts.timeouts = quick();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ta = tokio::spawn(async move {
        let mut tx = Some(tx);
        pair::open(&dir, &key, &opts, move |c| {
            let _ = tx.take().map(|t| t.send(c.to_string()));
        })
        .await
    });
    let code = rx.await.unwrap();
    let mut ob = b.opts(&hub.url);
    ob.timeouts = quick();
    let t = Instant::now();
    let rb = pair::claim(&b.dir, &b.key, &ob, &code).await;
    let ra = ta.await.unwrap();
    assert_eq!(rb.unwrap_err().kind, Kind::Timeout);
    assert_eq!(ra.unwrap_err().kind, Kind::Timeout);
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    nothing_written(&a);
    nothing_written(&b);
}

#[tokio::test]
async fn messages_that_arrive_back_to_back_are_used_in_order() {
    let hub = Hub::with(Knobs {
        batch_to_claimer: true,
        ..Default::default()
    })
    .await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, _) = run_pair(&hub, &a, &b, same).await;
    ra.unwrap();
    rb.unwrap();
    assert_eq!(a.peers().len() + b.peers().len(), 2);
}

#[tokio::test]
async fn a_hub_that_splits_the_pair_and_ignores_every_close_gets_nothing_and_each_side_stops_sending(
) {
    // Its own claimer against the real opener with one guess, its own opener against the real claimer with another.
    let hub = Hub::with(Knobs {
        split: Some(("7-acorn-amber".into(), "7-zebra-zenith".into())),
        ignore_close: true,
        ..Default::default()
    })
    .await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, code) = run_pair(&hub, &a, &b, same).await;
    assert_eq!(number(&code), 7);
    assert_eq!(ra.unwrap_err().kind, Kind::Mismatch);
    assert_eq!(rb.unwrap_err().kind, Kind::Mismatch);
    nothing_written(&a);
    nothing_written(&b);
    until("both attackers ended", || hub.attacks().len() == 2).await;
    assert!(
        hub.attacks().iter().all(|(_, r)| r.is_err()),
        "{:?}",
        hub.attacks()
    );
    let last = |side: Side| {
        hub.log()
            .iter()
            .rfind(|r| r.side == side)
            .map(|r| r.frame[0])
    };
    until("both sides said goodbye", || {
        last(Side::A) == Some(7) && last(Side::B) == Some(7)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await; // and then nothing more arrives
                                                          // What each side sent: its opening frame, its two messages, one Close, and nothing after the failure.
    let types = |side: Side| -> Vec<u8> {
        hub.log()
            .iter()
            .filter(|r| r.side == side)
            .map(|r| r.frame[0])
            .collect()
    };
    assert_eq!(
        types(Side::A),
        vec![1, 6, 6, 7],
        "opener: Open, pake, confirm, Close"
    );
    assert_eq!(
        types(Side::B),
        vec![3, 6, 6, 7],
        "claimer: Claim, pake, confirm, Close"
    );
}

// ---- done-when 2f: the peer list keeps its format -------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_peer_list_keeps_the_device_list_format_and_0600() {
    use std::os::unix::fs::PermissionsExt;
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let old = link_core::KeyPair::generate().public();
    let seeded = format!("{old} old friend\n");
    link_core::keys::write_private(&a.dir.join("peers"), seeded.as_bytes(), false).unwrap();
    let (ra, rb, _) = run_pair(&hub, &a, &b, same).await;
    ra.unwrap();
    rb.unwrap();
    // link-host's own reader parses what pairing wrote, existing lines untouched
    let list = link_host::devices::read(&a.dir.join("peers"));
    assert_eq!(
        list,
        vec![
            (old, "old friend".to_string()),
            (b.key.public(), "bob".to_string())
        ]
    );
    let text = std::fs::read_to_string(a.dir.join("peers")).unwrap();
    assert!(
        text.starts_with(&seeded),
        "the first line is as it was: {text:?}"
    );
    for l in text.lines() {
        let (k, n) = l.split_once(' ').unwrap();
        assert!(
            k.len() == 64 && k.bytes().all(|c| c.is_ascii_hexdigit()) && !n.is_empty(),
            "{l:?}"
        );
    }
    for (c, f) in [
        (&a, "peers"),
        (&a, "peer-secrets"),
        (&b, "peers"),
        (&b, "peer-secrets"),
        (&b, "pair-spent"),
    ] {
        assert_eq!(
            std::fs::metadata(c.dir.join(f))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "{} {f}",
            c.name
        );
    }
    assert!(
        !text.contains(&hex(&peers::secret_for(&a.dir, &b.key.public()).unwrap())),
        "the secret is not in the list"
    );
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[tokio::test]
async fn a_hostile_name_cannot_add_a_line_or_a_path() {
    let hub = Hub::start().await;
    let (a, mut b) = (Computer::new("alice"), Computer::new("bob"));
    b.name = "evil\nffff name/../../etc".into();
    let (ra, rb, _) = run_pair(&hub, &a, &b, same).await;
    let pa = ra.unwrap();
    rb.unwrap();
    assert!(
        pa.name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        "{}",
        pa.name
    );
    assert_eq!(a.peers().len(), 1);
    assert_eq!(
        std::fs::read_to_string(a.dir.join("peers"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

// ---- done-when 2d, 2e: unpair and the unpaired -------------------------------------------------------------------------------------------

struct Pair {
    a: Computer,
    b: Computer,
    server: Server,
    client: Client,
    hits: Arc<AtomicUsize>,
}

/// A and B paired; A serves `echo` behind its peer list with a one-hour liveness tick, B is connected to it, and B serves `echo-b`
/// behind its own list for A to open. Nothing here can notice a change of the list except the per-open checks.
async fn paired_and_serving() -> Pair {
    let hub = Hub::start().await;
    let (a, b) = (Computer::new("alice"), Computer::new("bob"));
    let (ra, rb, _) = run_pair(&hub, &a, &b, same).await;
    ra.unwrap();
    rb.unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let echo = |hits: Arc<AtomicUsize>| {
        move |mut s: link_core::Stream| {
            hits.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                while let Some(m) = s.recv().await {
                    let _ = s.send(&m).await;
                }
            });
        }
    };
    let reg = Registry::new();
    peers::handle(&reg, &a.dir, "echo", echo(hits.clone()));
    let server = Server::bind(0, a.key.clone(), peers::allow(&a.dir), reg, patient())
        .await
        .unwrap();
    let reg_b = Registry::new();
    peers::handle(&reg_b, &b.dir, "echo-b", echo(hits.clone()));
    let mut cfg = ClientConfig::new(format!("ws://{}", server.local_addr()), b.key.clone());
    cfg.machine_key = Some(a.key.public());
    cfg.pool_size = 1;
    cfg.liveness = patient();
    let client = Client::start(cfg, reg_b);
    tokio::time::timeout(Duration::from_secs(5), client.wait_online())
        .await
        .expect("online");
    // traffic flows both ways before anything is removed
    let mut s = client.open("echo", false).await.unwrap();
    s.send(b"one").await.unwrap();
    assert_eq!(&s.recv().await.unwrap()[..], b"one");
    let mut s = server.open("echo-b", false).await.unwrap();
    s.send(b"two").await.unwrap();
    assert_eq!(&s.recv().await.unwrap()[..], b"two");
    drop(hub);
    Pair {
        a,
        b,
        server,
        client,
        hits,
    }
}

#[tokio::test]
async fn a_unpairing_b_refuses_every_channel_at_once_without_a_restart() {
    let p = paired_and_serving().await;
    let before = p.hits.load(Ordering::SeqCst);
    let gone = peers::remove(&p.a.dir, "bob").unwrap();
    assert_eq!(gone.key, p.b.key.public());
    // B's session is up and B still lists A; the next channel it opens is refused and the session ends
    let mut s = p.client.open("echo", false).await.unwrap();
    let _ = s.send(b"anyone there?").await;
    let got = tokio::time::timeout(Duration::from_secs(5), s.recv())
        .await
        .expect("answered by a refusal, not silence");
    assert!(got.is_none(), "no echo for an unpaired computer");
    until("A's session to B is gone", || {
        p.server.sessions().is_empty()
    })
    .await;
    assert_eq!(p.hits.load(Ordering::SeqCst), before, "no handler ran");
    // and a fresh handshake is refused too
    let mut cfg = ClientConfig::new(format!("ws://{}", p.server.local_addr()), p.b.key.clone());
    cfg.machine_key = Some(p.a.key.public());
    cfg.pool_size = 1;
    let again = Client::start(cfg, Registry::new());
    assert!(
        tokio::time::timeout(Duration::from_millis(800), again.wait_online())
            .await
            .is_err()
    );
    assert!(p.server.sessions().is_empty());
}

#[tokio::test]
async fn b_unpairing_a_refuses_every_channel_at_once_without_a_restart() {
    let p = paired_and_serving().await;
    let before = p.hits.load(Ordering::SeqCst);
    peers::remove(&p.b.dir, "alice").unwrap();
    // A's side is untouched and still lists B; what A opens on B's session is refused by B's own list
    let mut s = p.server.open("echo-b", false).await.unwrap();
    let _ = s.send(b"anyone there?").await;
    let got = tokio::time::timeout(Duration::from_secs(5), s.recv())
        .await
        .expect("answered by a refusal, not silence");
    assert!(got.is_none());
    until("B's session is gone", || p.client.sessions().is_empty()).await;
    assert_eq!(p.hits.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn opening_toward_a_peer_that_was_removed_says_not_paired_and_ends_the_session() {
    let p = paired_and_serving().await;
    let session = p.client.sessions().sessions().remove(0);
    assert!(peers::open(&p.b.dir, &session, "echo", false).await.is_ok());
    peers::remove(&p.b.dir, "alice").unwrap();
    assert_eq!(
        peers::open(&p.b.dir, &session, "echo", false)
            .await
            .err()
            .unwrap(),
        "not paired"
    );
    assert!(session.is_closed());
    assert_eq!(
        peers::connect(
            &p.b.dir,
            "alice",
            "ws://127.0.0.1:9",
            p.b.key.clone(),
            Registry::new()
        )
        .err()
        .unwrap(),
        "not paired"
    );
}

#[tokio::test]
async fn unpairing_in_the_same_process_ends_the_session_at_once() {
    let p = paired_and_serving().await;
    let gone = peers::remove(&p.a.dir, "bob").unwrap();
    let live = p.server.sessions().sessions();
    assert_eq!(live.len(), 1);
    peers::close_sessions(&gone.key, &live);
    assert!(
        live[0].is_closed(),
        "closed on the spot, no tick, no next request"
    );
}

#[tokio::test]
async fn a_computer_that_was_never_paired_is_refused_every_channel() {
    let p = paired_and_serving().await;
    let stranger = Computer::new("carol");
    let before = p.hits.load(Ordering::SeqCst);
    let mut cfg = ClientConfig::new(
        format!("ws://{}", p.server.local_addr()),
        stranger.key.clone(),
    );
    cfg.machine_key = Some(p.a.key.public());
    cfg.pool_size = 1;
    let c = Client::start(cfg, Registry::new());
    assert!(
        tokio::time::timeout(Duration::from_millis(800), c.wait_online())
            .await
            .is_err(),
        "no session for a stranger"
    );
    assert!(c.open("echo", false).await.is_err());
    assert_eq!(p.server.sessions().len(), 1, "only B is connected");
    assert_eq!(p.hits.load(Ordering::SeqCst), before);
    // and a computer with an empty peer list lets nobody in
    let nobody = Computer::new("dave");
    let allow = peers::allow(&nobody.dir);
    assert!(!allow(&p.a.key.public()) && !allow(&stranger.key.public()));
}

// ---- the unpair notice (library only in step 3) ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_unpair_notice_removes_only_the_sender_and_a_forged_one_removes_nothing() {
    let hub = Hub::start().await;
    let (a, b, c) = (
        Computer::new("alice"),
        Computer::new("bob"),
        Computer::new("carol"),
    );
    for peer in [&b, &c] {
        let (ra, rb, _) = run_pair(&hub, &a, peer, same).await;
        ra.unwrap();
        rb.unwrap();
    }
    assert_eq!(a.peers().len(), 2);
    let reg = Registry::new();
    peers::serve_notice(&reg, &a.dir, a.key.public());
    let server = Server::bind(0, a.key.clone(), peers::allow(&a.dir), reg, patient())
        .await
        .unwrap();
    let dial = |c: &Computer| {
        let mut cfg = ClientConfig::new(format!("ws://{}", server.local_addr()), c.key.clone());
        cfg.machine_key = Some(a.key.public());
        cfg.pool_size = 1;
        Client::start(cfg, Registry::new())
    };
    let (cb, cc) = (dial(&b), dial(&c));
    for cl in [&cb, &cc] {
        tokio::time::timeout(Duration::from_secs(5), cl.wait_online())
            .await
            .unwrap();
    }
    // C signs with B's secret (it cannot know it, but suppose it tried with some other): nothing is removed
    let b_secret = peers::secret_for(&b.dir, &a.key.public()).unwrap();
    let forged = peers::send_notice(&cc.sessions().sessions()[0], &c.key.public(), &b_secret).await;
    assert!(forged.is_err());
    assert_eq!(
        a.peers().len(),
        2,
        "a notice that does not verify removes nothing"
    );
    // B's own notice, signed with the secret it removed: only B goes
    let gone = peers::remove(&b.dir, "alice").unwrap();
    peers::send_notice(
        &cb.sessions().sessions()[0],
        &b.key.public(),
        &gone.secret.unwrap(),
    )
    .await
    .unwrap();
    until("A dropped B", || !peers::allowed(&a.dir, &b.key.public())).await;
    assert!(peers::allowed(&a.dir, &c.key.public()), "C stays");
    assert_eq!(peers::secret_for(&a.dir, &b.key.public()), None);
    assert!(peers::secret_for(&a.dir, &c.key.public()).is_some());
}
