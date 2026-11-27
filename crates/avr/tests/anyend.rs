// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Any paired computer can be the far end (`docs/anyend.md`): two computers paired through the real hub crate on loopback port 0, each answering the other
//! only with what its owner turned on. The folder is opened through the mount's file layer (`link_mount::vfs`); the real FUSE mount is
//! checked by `scripts/anyend-netns.sh`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use avr::anyend::{self, Asker, Thing};
use avr::app::Target;
use avr::pair;
use avr::peers;
use avr::remote::Conn;
use common::Computer;
use link_core::msg::MsgStream;
use link_core::{Liveness, Server};
use link_files::proto::{Code, Reply, Request, MACHINE_CHANNEL};
use link_hub::{Hub, HubConfig};
use link_mount::vfs::{Config, Vfs};
use link_remote::exec::Ended;
use link_remote::{CP, EXEC, SHELL};

/// A terminal that answers the question with `answer`, or is no terminal at all.
struct Terminal {
    tty: bool,
    answer: &'static str,
    asked: Vec<String>,
}

impl Asker for Terminal {
    fn is_terminal(&self) -> bool {
        self.tty
    }
    fn ask(&mut self, q: &str) -> Option<String> {
        self.asked.push(q.to_string());
        Some(self.answer.to_string())
    }
}

fn yes() -> Terminal {
    Terminal {
        tty: true,
        answer: "y\n",
        asked: vec![],
    }
}

struct World {
    hub: Hub,
    a: Computer, // "alice"
    b: Computer, // "bob"
}

impl World {
    fn base(&self) -> String {
        format!("ws://{}", self.hub.addr())
    }

    /// Alice and bob, paired through the real hub.
    async fn paired() -> World {
        let hub = Hub::start(HubConfig::loopback()).await.unwrap();
        let url = format!("ws://{}/v1/pair", hub.addr());
        let (a, b) = (Computer::new("alice"), Computer::new("bob"));
        let (dir, key, opts) = (a.dir.clone(), a.key.clone(), a.opts(&url));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let ta = tokio::spawn(async move {
            let mut tx = Some(tx);
            pair::open(&dir, &key, &opts, move |c| {
                let _ = tx.take().map(|t| t.send(c.to_string()));
            })
            .await
        });
        let code = rx.await.unwrap();
        pair::claim(&b.dir, &b.key, &b.opts(&url), &code)
            .await
            .unwrap();
        ta.await.unwrap().unwrap();
        World { hub, a, b }
    }

    /// The service of `who`: one waiting connection per peer, a short tick for what open streams may do.
    fn host(&self, who: &Computer, tick: Duration) -> Server {
        anyend::start_host(
            &who.dir,
            who.key.clone(),
            &self.base(),
            tick,
            Liveness {
                interval: Duration::from_millis(200),
                timeout: Duration::from_secs(5),
            },
        )
    }

    /// `from` reaches `to` the way the commands do.
    fn dial(&self, from: &Computer, to: &Computer) -> Arc<Conn> {
        let base = self.base();
        Arc::new(Conn::dial(
            from.key.clone(),
            Target {
                url: base.clone(),
                machine_key: to.key.public(),
                credential: None,
                relay: Some(base),
                peers_dir: Some(from.dir.clone()),
            },
            &from.dir,
        ))
    }
}

/// The folder a computer shares: beside its settings, never inside them.
fn shared_path(who: &Computer) -> PathBuf {
    let mut n = who.dir.file_name().unwrap().to_os_string();
    n.push("-shared");
    who.dir.with_file_name(n)
}

fn shared_folder(who: &Computer, files: &[(&str, &str)]) -> PathBuf {
    let d = shared_path(who);
    std::fs::create_dir_all(&d).unwrap();
    for (n, c) in files {
        std::fs::write(d.join(n), c).unwrap();
    }
    d
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never happened: {what}");
}

/// Everything `from` may do toward `to`, once the owner of `to` has shared a folder and allowed a shell.
async fn use_it(w: &World, from: &Computer, to: &Computer) {
    let conn = w.dial(from, to);
    // the folder, through the mount's file layer
    let mut cfg = Config::new(from.dir.join("cache"));
    cfg.channel = MACHINE_CHANNEL;
    let vfs = Vfs::start(cfg, conn.client.sessions().clone(), &conn.client.registry).unwrap();
    until("listed", || vfs.getattr("hello.txt").is_some()).await;
    assert_eq!(
        vfs.read("hello.txt", 0, 100).await.unwrap(),
        format!("hello from {}", to.name).into_bytes()
    );
    vfs.create("made.txt", 0o644).unwrap();
    vfs.write("made.txt", 0, b"written by the other end")
        .await
        .unwrap();
    vfs.flush("made.txt").await.unwrap();
    let on_disk = shared_path(to).join("made.txt");
    until("the write reached the disk", || {
        std::fs::read(&on_disk).is_ok_and(|b| b == b"written by the other end")
    })
    .await;
    // run a command
    let s = conn.open(EXEC).await.unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let ended = link_remote::exec::run(
        s,
        vec!["echo".into(), "ran-there".into()],
        None,
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(ended, Ended::Exit(0));
    assert_eq!(String::from_utf8_lossy(&out).trim(), "ran-there");
    // a shell
    let s = conn.open(SHELL).await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tx.send(link_remote::shell::Event::Input(
        b"echo shell-$((6*7))\nexit 5\n".to_vec(),
    ))
    .await
    .unwrap();
    let mut shell_out = Vec::new();
    let ended = link_remote::shell::run(
        s,
        "/bin/sh".into(),
        "xterm".into(),
        (24, 80),
        rx,
        &mut shell_out,
    )
    .await;
    assert_eq!(
        ended,
        Ended::Exit(5),
        "{}",
        String::from_utf8_lossy(&shell_out)
    );
    assert!(String::from_utf8_lossy(&shell_out).contains("shell-42"));
}

/// Fail-first: on the base commit there is no `share`/`allow` and this does not build.
#[tokio::test(flavor = "multi_thread")]
async fn any_end_both_ways() {
    let w = World::paired().await;
    for c in [&w.a, &w.b] {
        shared_folder(c, &[("hello.txt", &format!("hello from {}", c.name))]);
    }
    let other = |c: &Computer| if c.name == "alice" { "bob" } else { "alice" };
    for c in [&w.a, &w.b] {
        let msg = anyend::share_with(&c.dir, other(c), &shared_path(c), false).unwrap();
        assert!(msg.contains("read and write"), "{msg}");
        let (changed, _) = anyend::allow(&c.dir, other(c), Thing::Shell, &mut yes()).unwrap();
        assert!(changed);
    }
    let (_ha, _hb) = (
        w.host(&w.a, Duration::from_millis(300)),
        w.host(&w.b, Duration::from_millis(300)),
    );
    // bob reaches alice, then alice reaches bob
    use_it(&w, &w.b, &w.a).await;
    use_it(&w, &w.a, &w.b).await;
}

/// Every channel, opened by `from`: does the stream come back closed with no byte?
/// The stream must open (the session is up); the far end must then close it unanswered.
async fn refused(conn: &Conn, channel: &'static str) -> bool {
    let s = conn
        .open(channel)
        .await
        .expect("the session is up, the stream opens");
    refused_stream(s).await
}

/// Like [`refused`], when the session itself may be gone (an unpaired computer): not being able to open is a refusal too.
async fn refused_or_gone(conn: &Conn, channel: &'static str) -> bool {
    match conn.open(channel).await {
        Ok(s) => refused_stream(s).await,
        Err(_) => true,
    }
}

async fn refused_stream(s: link_core::Stream) -> bool {
    let mut m = MsgStream::new(s);
    let _ = m.send(b"x").await;
    matches!(
        tokio::time::timeout(Duration::from_secs(3), m.recv()).await,
        Ok(None)
    )
}

const CHANNELS: [&str; 6] = [
    MACHINE_CHANNEL,
    EXEC,
    SHELL,
    CP,
    link_remote::FWD,
    link_remote::RFWD,
];

#[tokio::test(flavor = "multi_thread")]
async fn every_permission_is_off_right_after_pairing() {
    let w = World::paired().await;
    let _ha = w.host(&w.a, Duration::from_secs(10));
    let conn = w.dial(&w.b, &w.a);
    for ch in CHANNELS {
        assert!(
            refused(&conn, ch).await,
            "{ch} was answered by a computer that allowed nothing"
        );
    }
    assert_eq!(
        peers::grant_of(&w.a.dir, &w.b.key.public()).describe(),
        "nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_asks_at_a_terminal_and_changes_nothing_without_one_or_without_a_yes() {
    let w = World::paired().await;
    let grant = || peers::grant_of(&w.a.dir, &w.b.key.public());
    // no terminal: refused, nothing asked, nothing changed
    let mut none = Terminal {
        tty: false,
        answer: "y\n",
        asked: vec![],
    };
    let e = anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut none).unwrap_err();
    assert!(e.contains("terminal") && none.asked.is_empty(), "{e}");
    assert!(grant().is_none());
    // anything but y
    for a in ["n\n", "\n", "yep\n", "maybe\n"] {
        let mut t = Terminal {
            tty: true,
            answer: a,
            asked: vec![],
        };
        let (changed, _) = anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut t).unwrap();
        assert!(!changed && grant().is_none(), "{a:?}");
        let user = std::env::var("USER").ok();
        assert!(
            t.asked[0].starts_with("Let bob open a shell on this computer as "),
            "{:?}",
            t.asked
        );
        assert!(t.asked[0].ends_with("? (y/N)"));
        let _ = user;
    }
    // y
    let (changed, _) = anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut yes()).unwrap();
    assert!(changed && grant().shell && !grant().ports);
    // an unknown name is said before anything is asked; a folder is shared, not allowed
    let mut t = yes();
    assert!(anyend::allow(&w.a.dir, "carol", Thing::Shell, &mut t)
        .unwrap_err()
        .contains("paired with: bob"));
    assert!(t.asked.is_empty());
    assert!(anyend::allow(&w.a.dir, "bob", Thing::Folder, &mut t)
        .unwrap_err()
        .contains("share"));
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_refuses_new_opens_at_once_and_ends_an_open_shell_at_the_next_tick() {
    let w = World::paired().await;
    anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut yes()).unwrap();
    let _ha = w.host(&w.a, Duration::from_millis(400));
    let conn = w.dial(&w.b, &w.a);
    // a shell that stays open
    let s = conn.open(SHELL).await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tx.send(link_remote::shell::Event::Input(b"echo up\n".to_vec()))
        .await
        .unwrap();
    let shell = tokio::spawn(async move {
        let mut out = Vec::new();
        link_remote::shell::run(s, "/bin/sh".into(), "xterm".into(), (24, 80), rx, &mut out).await
    });
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!shell.is_finished(), "an allowed shell stays open");
    anyend::deny(&w.a.dir, "bob", Thing::Shell).unwrap();
    // new opens: refused at once (the grant is read again at every open)
    assert!(refused(&conn, SHELL).await && refused(&conn, EXEC).await && refused(&conn, CP).await);
    // ...and a real command is not run: it would, if only the tick refused it, since the tick has not come yet
    let marker = w.b.dir.join("ran-after-deny");
    let s = conn.open(EXEC).await.unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let argv = vec!["touch".to_string(), marker.display().to_string()];
    let ended = link_remote::exec::run(s, argv, None, &mut out, &mut err).await;
    assert!(
        matches!(ended, Ended::Closed { started: false, .. }),
        "{ended:?}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!marker.exists(), "a denied computer ran a command");
    // the open one ends within a tick or two, and the session is not closed for the others
    let ended = tokio::time::timeout(Duration::from_secs(4), shell)
        .await
        .expect("the open shell ended")
        .unwrap();
    assert!(matches!(ended, Ended::Closed { .. }), "{ended:?}");
    drop(tx);
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_refuses_writes_creates_renames_and_deletes_and_reads_work() {
    let w = World::paired().await;
    let dir = shared_folder(&w.a, &[("keep.txt", "original")]);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    anyend::share_with(&w.a.dir, "bob", &dir, true).unwrap();
    let _ha = w.host(&w.a, Duration::from_secs(10));
    let conn = w.dial(&w.b, &w.a);
    let ask = |r: Request| {
        let conn = conn.clone();
        async move {
            let mut m = MsgStream::new(conn.open(MACHINE_CHANNEL).await.unwrap());
            m.send(&r.encode()).await.unwrap();
            if let Request::Put { .. } = r {
                // a writer sends the body too; a read-only host answers before it
                let _ = m.send(&Reply::Data(b"changed".to_vec()).encode()).await;
                let _ = m.send(&Reply::End.encode()).await;
            }
            let first = tokio::time::timeout(Duration::from_secs(5), m.recv())
                .await
                .unwrap();
            first.and_then(|b| Reply::decode(&b))
        }
    };
    let denied = |r: Option<Reply>| matches!(r, Some(Reply::Err(Code::Denied)));
    assert!(denied(
        ask(Request::Put {
            path: "keep.txt".into(),
            base: None,
            mode: 0o644
        })
        .await
    ));
    assert!(denied(
        ask(Request::Put {
            path: "new.txt".into(),
            base: None,
            mode: 0o644
        })
        .await
    ));
    assert!(denied(
        ask(Request::Mkdir {
            path: "made".into()
        })
        .await
    ));
    assert!(denied(
        ask(Request::Rename {
            from: "keep.txt".into(),
            to: "moved.txt".into()
        })
        .await
    ));
    assert!(denied(
        ask(Request::Remove {
            path: "keep.txt".into()
        })
        .await
    ));
    assert_eq!(
        std::fs::read_to_string(dir.join("keep.txt")).unwrap(),
        "original"
    );
    assert!(
        !dir.join("new.txt").exists()
            && !dir.join("made").exists()
            && !dir.join("moved.txt").exists()
    );
    // reads and listings work
    assert!(matches!(ask(Request::Tree).await, Some(Reply::Batch(_))));
    let r = ask(Request::Read {
        path: "keep.txt".into(),
        offset: 0,
        len: 100,
    })
    .await;
    assert!(matches!(r, Some(Reply::Data(d)) if d == b"original"));
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// A folder stream is only a request away from writing, so `deny` and read-only must reach streams already open: one that has asked
/// nothing yet, and an upload begun and left unfinished. Neither may write after the permission went, and no temp file stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_stream_open_before_deny_or_read_only_cannot_write_or_finish_an_upload() {
    for deny in [true, false] {
        let w = World::paired().await;
        let dir = shared_folder(&w.a, &[("keep.txt", "original")]);
        anyend::share_with(&w.a.dir, "bob", &dir, false).unwrap();
        let _ha = w.host(&w.a, Duration::from_millis(300));
        let conn = w.dial(&w.b, &w.a);
        let put = |p: &str| {
            Request::Put {
                path: p.into(),
                base: None,
                mode: 0o644,
            }
            .encode()
        };
        // one stream that has not asked anything yet, one with an upload half sent
        let mut idle = MsgStream::new(conn.open(MACHINE_CHANNEL).await.unwrap());
        let mut stalled = MsgStream::new(conn.open(MACHINE_CHANNEL).await.unwrap());
        stalled.send(&put("stalled.txt")).await.unwrap();
        stalled
            .send(&Reply::Data(b"half".to_vec()).encode())
            .await
            .unwrap();
        until("the half upload has a temp file", || names(&dir).len() > 1).await;
        if deny {
            anyend::deny(&w.a.dir, "bob", Thing::Folder).unwrap();
        } else {
            anyend::share_with(&w.a.dir, "bob", &dir, true).unwrap();
        }
        // well past the tick
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = idle.send(&put("late.txt")).await;
        let _ = idle.send(&Reply::Data(b"late".to_vec()).encode()).await;
        let _ = idle.send(&Reply::End.encode()).await;
        let _ = stalled.send(&Reply::End.encode()).await;
        for m in [&mut idle, &mut stalled] {
            let r = tokio::time::timeout(Duration::from_secs(5), m.recv())
                .await
                .expect("answered or closed");
            assert!(
                !matches!(r.and_then(|b| Reply::decode(&b)), Some(Reply::Put { .. })),
                "a write finished after the permission was taken back (deny: {deny})"
            );
        }
        assert_eq!(names(&dir), ["keep.txt"], "deny: {deny}");
        assert_eq!(
            std::fs::read_to_string(dir.join("keep.txt")).unwrap(),
            "original"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ports_stay_refused_until_allowed_and_deny_closes_them_again() {
    let w = World::paired().await;
    let _ha = w.host(&w.a, Duration::from_millis(300));
    let conn = w.dial(&w.b, &w.a);
    let open: link_remote::forward::OpenFn = {
        let conn = conn.clone();
        Arc::new(move |ch| {
            let conn = conn.clone();
            Box::pin(async move { conn.open(ch).await })
        })
    };
    assert!(
        link_remote::forward::probe(&open).await.is_err(),
        "off by default"
    );
    // shell alone does not give ports
    anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut yes()).unwrap();
    assert!(link_remote::forward::probe(&open).await.is_err());
    anyend::allow(&w.a.dir, "bob", Thing::Ports, &mut yes()).unwrap();
    assert!(link_remote::forward::probe(&open).await.is_ok(), "allowed");
    anyend::deny(&w.a.dir, "bob", Thing::Ports).unwrap();
    assert!(
        link_remote::forward::probe(&open).await.is_err(),
        "taken back"
    );
    assert!(
        peers::grant_of(&w.a.dir, &w.b.key.public()).shell,
        "only ports were taken back"
    );
}

/// Deny ports with a forward and a reverse forward carrying bytes: both end on the tick, the reverse listener goes, and nothing new opens.
#[tokio::test(flavor = "multi_thread")]
async fn deny_ports_ends_live_forwards_both_ways_and_refuses_new_ones() {
    use link_remote::forward::{self, Expose, Forward, LogFn, OpenFn};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    let w = World::paired().await;
    anyend::allow(&w.a.dir, "bob", Thing::Ports, &mut yes()).unwrap();
    let _ha = w.host(&w.a, Duration::from_millis(300));
    let conn = w.dial(&w.b, &w.a);
    let open: OpenFn = {
        let conn = conn.clone();
        Arc::new(move |ch| {
            let conn = conn.clone();
            Box::pin(async move { conn.open(ch).await })
        })
    };
    let log: LogFn = Arc::new(|_| {});
    // something that echoes, on this machine's loopback: the target of both directions
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let echo = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut b = [0u8; 1024];
                while let Ok(n) = s.read(&mut b).await {
                    if n == 0 || s.write_all(&b[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let free = || {
        std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let fwd = Forward::start(open.clone(), String::new(), echo, 0, log.clone())
        .await
        .unwrap();
    let rport = free();
    let mut exp = Expose::start(
        open.clone(),
        rport,
        format!("127.0.0.1:{echo}"),
        log.clone(),
    )
    .await
    .ok()
    .expect("the reverse listener opens while ports are allowed");
    let mut live = vec![
        TcpStream::connect(fwd.addr()).await.unwrap(),
        TcpStream::connect(("127.0.0.1", rport)).await.unwrap(),
    ];
    for s in &mut live {
        s.write_all(b"ping").await.unwrap();
        let mut b = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut b))
            .await
            .expect("bytes flow")
            .unwrap();
        assert_eq!(&b, b"ping");
    }
    anyend::deny(&w.a.dir, "bob", Thing::Ports).unwrap();
    for s in &mut live {
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            let mut b = [0u8; 16];
            while matches!(s.read(&mut b).await, Ok(n) if n > 0) {}
        })
        .await;
        assert!(ended.is_ok(), "a live forward kept running after deny");
    }
    tokio::time::timeout(Duration::from_secs(5), exp.ended())
        .await
        .expect("the reverse forward ended");
    assert!(
        forward::probe(&open).await.is_err(),
        "new opens are refused"
    );
    assert!(
        Expose::start(
            open.clone(),
            free(),
            format!("127.0.0.1:{echo}"),
            log.clone()
        )
        .await
        .is_err(),
        "a new reverse listener is refused"
    );
    // the machine's listener is gone, not just idle
    let mut closed = false;
    for _ in 0..40 {
        if TcpStream::connect(("127.0.0.1", rport)).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(closed, "the reverse listener still answers");
}

/// Unpairing on this computer ends what is open toward that one (a running command stands for any stream, the mount's included, since
/// all of them ride its sessions) and refuses every new open.
#[tokio::test(flavor = "multi_thread")]
async fn unpairing_here_ends_open_streams_and_refuses_new_ones_toward_that_computer() {
    let w = World::paired().await;
    anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut yes()).unwrap();
    let _ha = w.host(&w.a, Duration::from_secs(3600));
    let conn = w.dial(&w.b, &w.a);
    let s = conn.open(EXEC).await.unwrap();
    let long = tokio::spawn(async move {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        link_remote::exec::run(s, vec!["sleep".into(), "30".into()], None, &mut o, &mut e).await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!long.is_finished(), "the command runs");
    peers::remove(&w.b.dir, "alice").unwrap();
    assert_eq!(conn.open(EXEC).await.err().unwrap(), "not paired");
    assert_eq!(conn.open(SHELL).await.err().unwrap(), "not paired");
    let ended = tokio::time::timeout(Duration::from_secs(8), long)
        .await
        .expect("the open command ended within the watch tick")
        .unwrap();
    assert!(matches!(ended, Ended::Closed { .. }), "{ended:?}");
}

/// The callbacks `avr forward` and `avr desktop` use for every later connection go through the same check: after unpairing here they
/// refuse at once (before the watch tick), and nothing is opened toward the peer.
#[tokio::test(flavor = "multi_thread")]
async fn forward_callbacks_refuse_a_computer_unpaired_here() {
    let w = World::paired().await;
    anyend::allow(&w.a.dir, "bob", Thing::Ports, &mut yes()).unwrap();
    let _ha = w.host(&w.a, Duration::from_secs(3600));
    let conn = w.dial(&w.b, &w.a);
    let later = avr::remote::forward_open(&conn, false);
    let first = avr::remote::forward_open(&conn, true);
    assert!(
        later(link_remote::forward::FWD).await.is_ok(),
        "open while paired"
    );
    peers::remove(&w.b.dir, "alice").unwrap();
    assert_eq!(
        later(link_remote::forward::FWD).await.err().unwrap(),
        "not paired"
    );
    assert_eq!(
        first(link_remote::forward::FWD).await.err().unwrap(),
        "not paired"
    );
}

/// A folder opened from a computer that was unpaired since stays known to `unmount` while its state is there: with the files a Mac
/// leaves (`mount.point`) and with the ones Linux leaves (`mount.pid`, `mount.status`).
#[test]
fn an_unpaired_computers_open_folder_stays_in_the_list_unmount_reads() {
    for (layout, files) in [
        ("mac", &["mount.point"][..]),
        ("linux", &["mount.pid", "mount.status"][..]),
    ] {
        let d = std::env::temp_dir().join(format!(
            "avr-unpaired-mount-{layout}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let key = link_core::KeyPair::generate().public();
        peers::add(
            &d,
            &link_core::KeyPair::generate().public(),
            &key,
            "alice",
            &[1; 32],
        )
        .unwrap();
        let before = anyend::entries(&d);
        assert_eq!(before.len(), 1);
        let (id, state) = (before[0].id.clone(), before[0].dir.clone());
        std::fs::create_dir_all(&state).unwrap();
        for f in files {
            std::fs::write(state.join(f), "1\n").unwrap();
        }
        // another state folder with nothing mounted is not a mount
        std::fs::create_dir_all(d.join("peers.d").join("0123456789ab")).unwrap();
        peers::remove(&d, "alice").unwrap();
        let after = anyend::entries(&d);
        assert_eq!(
            after.len(),
            1,
            "{layout}: {:?}",
            after.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
        assert_eq!(after[0].id, id);
        assert_eq!(after[0].name, format!("unpaired-{id}"));
        assert_eq!(after[0].dir, state);
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn status_lists_each_peer_and_what_it_may_do() {
    let w = World::paired().await;
    let dir = shared_folder(&w.a, &[]);
    let none = avr::service::NoService;
    let text = anyend::status_text(&w.a.dir, &none).unwrap();
    assert!(
        text.contains("bob") && text.contains("may: nothing"),
        "{text}"
    );
    anyend::share_with(&w.a.dir, "bob", &dir, true).unwrap();
    anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut yes()).unwrap();
    anyend::allow(&w.a.dir, "bob", Thing::Ports, &mut yes()).unwrap();
    let text = anyend::status_text(&w.a.dir, &none).unwrap();
    assert!(
        text.contains("folder ")
            && text.contains("(read-only)")
            && text.contains("shell")
            && text.contains("ports"),
        "{text}"
    );
    // a computer with no peers adds nothing to status
    let lonely = Computer::new("lonely");
    assert!(anyend::status_text(&lonely.dir, &none).is_none());
    // unpairing takes everything with it
    peers::remove(&w.a.dir, "bob").unwrap();
    assert!(!std::fs::read_to_string(w.a.dir.join("grants"))
        .unwrap_or_default()
        .contains(&w.b.key.public().to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpaired_computer_is_refused_every_channel_even_with_a_session_open() {
    let w = World::paired().await;
    let dir = shared_folder(&w.a, &[("f.txt", "x")]);
    anyend::share_with(&w.a.dir, "bob", &dir, false).unwrap();
    anyend::allow(&w.a.dir, "bob", Thing::Shell, &mut yes()).unwrap();
    anyend::allow(&w.a.dir, "bob", Thing::Ports, &mut yes()).unwrap();
    let _ha = w.host(&w.a, Duration::from_secs(3600)); // only the per-open check and the session's own tick can act
    let conn = w.dial(&w.b, &w.a);
    // everything works while paired
    let s = conn.open(EXEC).await.unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        link_remote::exec::run(s, vec!["true".into()], None, &mut out, &mut err).await,
        Ended::Exit(0)
    );
    // an open shell, then alice unpairs bob
    let s = conn.open(SHELL).await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let shell = tokio::spawn(async move {
        let mut out = Vec::new();
        link_remote::shell::run(s, "/bin/sh".into(), "xterm".into(), (24, 80), rx, &mut out).await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    peers::remove(&w.a.dir, "bob").unwrap();
    for ch in CHANNELS {
        assert!(refused_or_gone(&conn, ch).await, "{ch}");
    }
    let ended = tokio::time::timeout(Duration::from_secs(5), shell)
        .await
        .expect("the open shell ended")
        .unwrap();
    assert!(matches!(ended, Ended::Closed { .. }), "{ended:?}");
    drop(tx);
    // and a new connection never gets past the handshake
    let fresh = w.dial(&w.b, &w.a);
    let online = tokio::time::timeout(Duration::from_secs(2), fresh.client.wait_online()).await;
    assert!(online.is_err(), "an unpaired computer signed in");
    let _ = Path::new("");
}
