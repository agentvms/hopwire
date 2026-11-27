// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Nothing is written to disk: the real program runs with empty working, home and temp folders and a file-size limit of zero
//! (a write to a file would end it), carries a relayed pair, a pairing mailbox and a STUN request, and the folders stay empty.

mod common;
use common::*;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

fn empty_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("link-hub-disk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn count(d: &std::path::Path) -> usize {
    std::fs::read_dir(d).unwrap().count()
}

#[tokio::test]
async fn the_program_writes_nothing_to_disk_while_it_relays_pairs_mailboxes_and_answers_stun() {
    let (cwd, home, tmp) = (empty_dir("cwd"), empty_dir("home"), empty_dir("tmp"));
    // The shell here only sets the limit and starts the program: fixed words, nothing from anywhere else.
    let mut child = Command::new("sh")
        .args(["-c", "ulimit -f 0; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_link-hub"))
        .args([
            "--plain",
            "--bind",
            "127.0.0.1:0",
            "--stun-bind",
            "127.0.0.1:0",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap());
    let (mut relay, mut stun) = (None, None);
    while relay.is_none() || stun.is_none() {
        let mut l = String::new();
        assert!(
            lines.read_line(&mut l).unwrap() > 0,
            "the program ended early"
        );
        let addr = |l: &str| {
            l.split(" on ")
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
                .map(str::to_string)
        };
        if l.contains("relay and mailbox on") {
            relay = addr(&l);
        } else if l.contains("STUN on") {
            stun = addr(&l);
        }
    }
    // keep reading its messages so a full pipe never stops it
    std::thread::spawn(move || {
        let mut s = String::new();
        while lines.read_line(&mut s).unwrap_or(0) > 0 {
            s.clear();
        }
    });
    let (relay, stun) = (relay.unwrap(), stun.unwrap());

    // a relayed pair, 2 MB
    let url = |p: &str| format!("ws://{relay}{p}");
    let (mut h, _) = tokio_tungstenite::connect_async(url(&format!("/relay/{}/host", id(1))))
        .await
        .unwrap();
    let (mut j, _) = tokio_tungstenite::connect_async(url(&format!("/relay/{}/join", id(1))))
        .await
        .unwrap();
    for _ in 0..20 {
        send(&mut j, &vec![3u8; 100_000]).await;
        assert_eq!(next_binary(&mut h, 5).await.unwrap().len(), 100_000);
    }
    // a mailbox
    let (mut a, _) = tokio_tungstenite::connect_async(url("/v1/pair"))
        .await
        .unwrap();
    send(&mut a, &[1]).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap()[0], 2);
    // STUN
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let me = sock.local_addr().unwrap();
    let server: std::net::SocketAddr = stun.parse().unwrap();
    let got = tokio::task::spawn_blocking(move || {
        link_core::stun::discover(&sock, server, Duration::from_secs(3))
    })
    .await
    .unwrap();
    assert_eq!(got, Some(me));

    // it is still running (a write to a file would have ended it), and holds no file open
    assert!(child.try_wait().unwrap().is_none(), "the program ended");
    for e in std::fs::read_dir(format!("/proc/{}/fd", child.id())).unwrap() {
        let target = std::fs::read_link(e.unwrap().path())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let ok = [
            "socket:",
            "pipe:",
            "anon_inode:",
            "/dev/null",
            "/dev/urandom",
            "/dev/random",
        ]
        .iter()
        .any(|p| target.starts_with(p));
        assert!(ok, "the program holds {target} open");
    }
    child.kill().unwrap();
    child.wait().unwrap();
    for d in [&cwd, &home, &tmp] {
        assert_eq!(count(d), 0, "{} is not empty", d.display());
    }
}
