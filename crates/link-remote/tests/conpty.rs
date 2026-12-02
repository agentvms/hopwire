// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The Windows shell layer (`conpty`) with a stand-in for the pseudo console: the same session code the Windows build runs, over the fake front
//! door, on every system. What is left to a real Windows computer is the handful of system calls in `conpty_win.rs`.

mod common;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::*;
use link_remote::conpty::{self, Console, Session, Spec, Timeouts};
use link_remote::exec::Ended;
use link_remote::shell::{run, Event};
use link_remote::SHELL;
use tokio::sync::mpsc;

#[derive(Default)]
struct State {
    out: VecDeque<Vec<u8>>,
    line: Vec<u8>,
    keys: Vec<u8>,
    exit: Option<u32>,
    closed: bool,
    killed: bool,
    resizes: Vec<(u16, u16)>,
    /// Bytes the shell has taken from `write`.
    taken: usize,
}

/// A shell made of a script: a line ending in `\r` is answered `got:<line>`, `exit N` ends it with code N.
struct FakeSession {
    s: Mutex<State>,
    cv: Condvar,
    /// The output never ends, even when the console is closed (a console that hangs on close).
    stuck: bool,
    /// `write` does not return until the shell is killed or the console closed (a shell that reads no input).
    block_writes: bool,
}

impl Session for FakeSession {
    fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut g = self.s.lock().unwrap();
        loop {
            if let Some(c) = g.out.pop_front() {
                let n = c.len().min(buf.len());
                buf[..n].copy_from_slice(&c[..n]);
                return Ok(n);
            }
            if g.closed && !self.stuck {
                return Ok(0);
            }
            g = self
                .cv
                .wait_timeout(g, Duration::from_millis(20))
                .unwrap()
                .0;
        }
    }

    fn write(&self, data: &[u8]) -> std::io::Result<()> {
        let mut g = self.s.lock().unwrap();
        while self.block_writes && !g.killed && !g.closed {
            g = self
                .cv
                .wait_timeout(g, Duration::from_millis(20))
                .unwrap()
                .0;
        }
        g.taken += data.len();
        g.keys.extend_from_slice(data);
        for &b in data {
            if b != b'\r' {
                g.line.push(b);
                continue;
            }
            let line = String::from_utf8_lossy(&std::mem::take(&mut g.line)).to_string();
            if let Some(n) = line.strip_prefix("exit ") {
                g.out.push_back(b"bye\r\n".to_vec());
                g.exit = Some(n.trim().parse().unwrap_or(0));
            } else {
                g.out.push_back(format!("got:{line}\r\n").into_bytes());
            }
        }
        self.cv.notify_all();
        Ok(())
    }

    fn resize(&self, rows: u16, cols: u16) -> std::io::Result<()> {
        self.s.lock().unwrap().resizes.push((rows, cols));
        Ok(())
    }

    fn wait(&self, wait: Duration) -> std::io::Result<Option<u32>> {
        let g = self.s.lock().unwrap();
        if g.exit.is_some() {
            return Ok(g.exit);
        }
        let g = self.cv.wait_timeout(g, wait).unwrap().0;
        Ok(g.exit)
    }

    fn kill(&self) {
        let mut g = self.s.lock().unwrap();
        g.killed = true;
        g.exit.get_or_insert(1);
        self.cv.notify_all();
    }

    fn close(&self) {
        self.s.lock().unwrap().closed = true;
        self.cv.notify_all();
    }
}

#[derive(Default)]
struct Fake {
    started: Mutex<Vec<(Spec, Arc<FakeSession>)>>,
    fail_start: bool,
    stuck: bool,
    block_writes: bool,
    /// Output queued before the shell is handed over, in pieces of 64 KiB.
    flood: usize,
    /// `start` takes this long (a start that hangs).
    start_takes: Duration,
}

impl Console for Fake {
    fn choose(&self, asked: &str) -> Result<(PathBuf, Vec<String>), String> {
        if asked == "refuse-me" {
            return Err("refuse-me is not a shell this computer offers".into());
        }
        Ok((PathBuf::from(r"C:\fake\shell.exe"), vec!["-x".into()]))
    }

    fn home(&self) -> Option<PathBuf> {
        Some(PathBuf::from(r"C:\Users\Ann"))
    }

    fn start(&self, spec: &Spec) -> std::io::Result<Arc<dyn Session>> {
        std::thread::sleep(self.start_takes);
        if self.fail_start {
            return Err(std::io::Error::other("cannot start"));
        }
        let s = Arc::new(FakeSession {
            s: Mutex::new(State::default()),
            cv: Condvar::new(),
            stuck: self.stuck,
            block_writes: self.block_writes,
        });
        {
            let mut g = s.s.lock().unwrap();
            g.out.push_back(b"PS> ".to_vec());
            for _ in 0..self.flood / 65536 {
                g.out.push_back(vec![b'x'; 65536]);
            }
        }
        self.started.lock().unwrap().push((spec.clone(), s.clone()));
        Ok(s)
    }
}

fn quick() -> Timeouts {
    Timeouts {
        first: Duration::from_millis(300),
        idle: Duration::from_millis(50),
        drain: Duration::from_millis(600),
        last: Duration::from_secs(2),
        poll: Duration::from_millis(20),
        start: Duration::from_millis(400),
    }
}

async fn machine(name: &str, console: Fake) -> (World, Arc<Fake>) {
    let console = Arc::new(console);
    let c = console.clone();
    let w = world_with(name, fast(), move |r| conpty::serve_with(r, c, quick())).await;
    (w, console)
}

fn keys(s: &str) -> Event {
    Event::Input(s.as_bytes().to_vec())
}

async fn session(w: &World, shell: &str, size: (u16, u16), script: Vec<Event>) -> (Ended, String) {
    let s = w.open(SHELL).await;
    let (tx, rx) = mpsc::channel(16);
    for ev in script {
        tx.send(ev).await.unwrap();
    }
    let mut out = Vec::new();
    let ended = run(s, shell.into(), "xterm".into(), size, rx, &mut out).await;
    drop(tx);
    (ended, String::from_utf8_lossy(&out).to_string())
}

#[tokio::test]
async fn keys_go_in_output_comes_back_and_the_exit_code_is_the_shells() {
    let (w, console) = machine("conpty-basic", Fake::default()).await;
    let (e, out) = session(&w, "", (24, 80), vec![keys("hello\r"), keys("exit 7\r")]).await;
    assert_eq!(e, Ended::Exit(7), "{out}");
    assert!(out.starts_with("PS> "), "{out}");
    assert!(out.contains("got:hello"), "{out}");
    assert!(out.contains("bye"), "{out}");
    let started = console.started.lock().unwrap();
    assert_eq!(started.len(), 1);
    let (spec, s) = &started[0];
    assert_eq!(spec.program, PathBuf::from(r"C:\fake\shell.exe"));
    assert_eq!(spec.args, vec!["-x".to_string()]);
    assert_eq!((spec.rows, spec.cols), (24, 80));
    assert_eq!(spec.cwd, Some(PathBuf::from(r"C:\Users\Ann")));
    let st = s.s.lock().unwrap();
    assert_eq!(String::from_utf8_lossy(&st.keys), "hello\rexit 7\r");
    assert!(st.closed, "the console is closed at the end");
}

#[tokio::test]
async fn a_large_exit_code_passes_through_as_the_same_32_bits() {
    let (w, _c) = machine("conpty-bigcode", Fake::default()).await;
    let (e, _) = session(&w, "", (24, 80), vec![keys("exit 3221225786\r")]).await; // 0xC000013A, what Ctrl-C gives
    assert_eq!(e, Ended::Exit(0xC000_013Au32 as i32));
}

#[tokio::test]
async fn the_size_is_kept_within_bounds_and_a_resize_is_passed_on() {
    let (w, console) = machine("conpty-size", Fake::default()).await;
    let s = w.open(SHELL).await;
    let (tx, rx) = mpsc::channel(16);
    tx.send(Event::Resize {
        rows: 40,
        cols: 120,
    })
    .await
    .unwrap();
    tx.send(Event::Resize {
        rows: 0,
        cols: 9999,
    })
    .await
    .unwrap();
    tx.send(keys("exit 0\r")).await.unwrap();
    let mut out = Vec::new();
    let e = run(s, String::new(), "xterm".into(), (0, 5000), rx, &mut out).await;
    assert_eq!(e, Ended::Exit(0));
    let started = console.started.lock().unwrap();
    let (spec, s) = &started[0];
    assert_eq!((spec.rows, spec.cols), (1, 1000));
    assert_eq!(s.s.lock().unwrap().resizes, vec![(40, 120), (1, 1000)]);
}

#[tokio::test]
async fn a_shell_the_console_refuses_is_failed_and_nothing_starts() {
    let (w, console) = machine("conpty-refused", Fake::default()).await;
    let (e, _) = session(&w, "refuse-me", (24, 80), vec![]).await;
    match e {
        Ended::Failed { code, text } => {
            assert_eq!(code, 126);
            assert!(text.contains("not a shell"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    assert!(console.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_shell_that_cannot_start_is_failed_with_the_program_named() {
    let (w, _c) = machine(
        "conpty-nostart",
        Fake {
            fail_start: true,
            ..Fake::default()
        },
    )
    .await;
    let (e, _) = session(&w, "", (24, 80), vec![]).await;
    match e {
        Ended::Failed { code, text } => {
            assert_eq!(code, 126);
            assert!(
                text.contains("shell.exe") && text.contains("cannot start"),
                "{text}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_peer_that_opens_the_channel_and_says_nothing_is_let_go_and_nothing_starts() {
    let (w, console) = machine("conpty-silent", Fake::default()).await;
    let s = w.open(SHELL).await;
    let (_tx, mut rx) = link_core::msg::split(s);
    let begun = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await;
    assert!(
        matches!(r, Ok(None)),
        "the stream is closed by the machine: {r:?}"
    );
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "{:?}",
        begun.elapsed()
    );
    assert!(console.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn output_that_never_ends_after_the_shell_exits_does_not_hold_the_session() {
    let (w, console) = machine(
        "conpty-stuck",
        Fake {
            stuck: true,
            ..Fake::default()
        },
    )
    .await;
    let begun = Instant::now();
    let (e, out) = session(&w, "", (24, 80), vec![keys("exit 5\r")]).await;
    assert_eq!(e, Ended::Exit(5), "{out}");
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
    assert!(
        console.started.lock().unwrap()[0]
            .1
            .s
            .lock()
            .unwrap()
            .closed
    );
}

#[tokio::test]
async fn a_computer_that_goes_away_has_its_shell_ended() {
    let (w, console) = machine("conpty-gone", Fake::default()).await;
    let s = w.open(SHELL).await;
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        let mut out = Vec::new();
        run(s, String::new(), "xterm".into(), (24, 80), rx, &mut out).await
    });
    let session = loop {
        if let Some((_, s)) = console.started.lock().unwrap().first() {
            break s.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    task.abort();
    let _ = task.await;
    drop(tx);
    let begun = Instant::now();
    while !session.s.lock().unwrap().killed {
        assert!(
            begun.elapsed() < Duration::from_secs(5),
            "the shell was never ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(session.s.lock().unwrap().closed);
}

#[tokio::test]
async fn several_shells_at_once_do_not_mix() {
    let (w, console) = machine("conpty-many", Fake::default()).await;
    let (a, b) = tokio::join!(
        session(&w, "", (24, 80), vec![keys("one\r"), keys("exit 1\r")]),
        session(&w, "", (24, 80), vec![keys("two\r"), keys("exit 2\r")]),
    );
    assert_eq!(a.0, Ended::Exit(1));
    assert_eq!(b.0, Ended::Exit(2));
    assert!(
        a.1.contains("got:one") && !a.1.contains("got:two"),
        "{}",
        a.1
    );
    assert!(
        b.1.contains("got:two") && !b.1.contains("got:one"),
        "{}",
        b.1
    );
    assert_eq!(console.started.lock().unwrap().len(), 2);
}

/// Open a shell as a peer that does its own reading: `Started` is read, then the caller decides what to read.
async fn raw_peer(w: &World) -> (link_core::msg::MsgSender, link_core::msg::MsgReceiver) {
    use link_remote::proto::Msg;
    let (tx, mut rx) = link_core::msg::split(w.open(SHELL).await);
    tx.send(
        &Msg::ShellOpen {
            shell: String::new(),
            term: "xterm".into(),
            rows: 24,
            cols: 80,
        }
        .encode(),
    )
    .await
    .unwrap();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("Started in time")
            .expect("stream open");
        if matches!(Msg::decode(&m), Some(Msg::Started)) {
            break;
        }
    }
    (tx, rx)
}

async fn first_session(console: &Fake) -> Arc<FakeSession> {
    let begun = Instant::now();
    loop {
        if let Some((_, s)) = console.started.lock().unwrap().first() {
            return s.clone();
        }
        assert!(begun.elapsed() < Duration::from_secs(5), "no shell started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_peer_that_stops_reading_cannot_keep_a_finished_shell_and_its_console_open() {
    use link_remote::proto::Msg;
    let (w, console) = machine(
        "conpty-backpressure",
        Fake {
            flood: 25 * 1024 * 1024,
            ..Fake::default()
        },
    )
    .await;
    let (tx, _rx_never_read) = raw_peer(&w).await;
    let shell = first_session(&console).await;
    // the stream window (4 MiB) fills with output the peer never takes
    tokio::time::sleep(Duration::from_millis(400)).await;
    tx.send(&Msg::Input(b"exit 0\r".to_vec()).encode())
        .await
        .unwrap();
    let begun = Instant::now();
    while !shell.s.lock().unwrap().closed {
        assert!(
            begun.elapsed() < Duration::from_millis(1800),
            "the console of an exited shell stayed open behind a peer that does not read"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn input_a_shell_does_not_read_is_not_taken_without_limit() {
    use link_remote::proto::Msg;
    let (w, console) = machine(
        "conpty-input-credit",
        Fake {
            block_writes: true,
            ..Fake::default()
        },
    )
    .await;
    let (tx, rx) = raw_peer(&w).await;
    let shell = first_session(&console).await;
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pump = {
        let sent = sent.clone();
        tokio::spawn(async move {
            for _ in 0..(16 * 1024 * 1024 / 65536) {
                if tx
                    .send(&Msg::Input(vec![b'k'; 65536]).encode())
                    .await
                    .is_err()
                {
                    return;
                }
                sent.fetch_add(65536, std::sync::atomic::Ordering::SeqCst);
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(800)).await;
    let got = sent.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        got <= link_core::session::WINDOW + 2 * 65536,
        "{got} bytes of input were taken from a peer for a shell that reads none"
    );
    assert!(got > 0);
    assert_eq!(shell.s.lock().unwrap().taken, 0, "the shell read nothing");
    // the shell is ended: the rest of the input is let through and dropped, and nothing is left waiting
    shell.kill();
    shell.close();
    pump.abort();
    drop(rx);
}

#[tokio::test]
async fn a_start_that_hangs_is_given_up_and_a_shell_that_comes_late_is_ended() {
    let (w, console) = machine(
        "conpty-hung-start",
        Fake {
            start_takes: Duration::from_millis(1200),
            ..Fake::default()
        },
    )
    .await;
    let begun = Instant::now();
    let (e, _) = session(&w, "", (24, 80), vec![]).await;
    match e {
        Ended::Failed { code, text } => {
            assert_eq!(code, 126);
            assert!(text.contains("did not start in time"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        begun.elapsed() < Duration::from_millis(1100),
        "{:?}",
        begun.elapsed()
    );
    let late = first_session(&console).await;
    let waited = Instant::now();
    while !(late.s.lock().unwrap().killed && late.s.lock().unwrap().closed) {
        assert!(
            waited.elapsed() < Duration::from_secs(3),
            "the late shell was left running"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
