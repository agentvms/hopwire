// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `shell` over the fake front door: keys in, output back, resize, shell choice, several at once.

mod common;
use common::*;
use link_remote::exec::Ended;
use link_remote::shell::{run, Event};
use link_remote::SHELL;
use tokio::sync::mpsc;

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

fn keys(s: &str) -> Event {
    Event::Input(s.as_bytes().to_vec())
}

#[tokio::test]
async fn keys_go_in_output_comes_back_and_the_exit_status_is_the_shells() {
    let w = world("shell-basic", fast()).await;
    let (e, out) = session(
        &w,
        "/bin/sh",
        (24, 80),
        vec![keys("echo hello-$((6*7))\n"), keys("exit 3\n")],
    )
    .await;
    assert_eq!(e, Ended::Exit(3), "{out}");
    assert!(out.contains("hello-42"), "{out}");
}

#[tokio::test]
async fn resize_changes_the_size_the_shell_sees() {
    let w = world("shell-resize", fast()).await;
    let s = w.open(SHELL).await;
    let (tx, rx) = mpsc::channel(16);
    let script = tokio::spawn(async move {
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(400));
        tx.send(keys("stty size\n")).await.unwrap();
        pause().await;
        tx.send(Event::Resize {
            rows: 40,
            cols: 120,
        })
        .await
        .unwrap();
        pause().await;
        tx.send(keys("stty size\n")).await.unwrap();
        pause().await;
        tx.send(keys("exit\n")).await.unwrap();
        tx
    });
    let mut out = Vec::new();
    let e = run(s, "/bin/sh".into(), "xterm".into(), (24, 80), rx, &mut out).await;
    let _ = script.await;
    let out = String::from_utf8_lossy(&out).to_string();
    assert_eq!(e, Ended::Exit(0), "{out}");
    assert!(out.contains("24 80"), "{out}");
    assert!(out.contains("40 120"), "{out}");
}

#[tokio::test]
async fn a_shell_not_in_etc_shells_is_refused_and_nothing_runs() {
    let w = world("shell-refused", fast()).await;
    let marker = w.dir.join("ran");
    let evil = format!("/bin/sh -c 'touch {}'", marker.display());
    for name in ["/not/in/etc/shells", evil.as_str()] {
        let (e, _) = session(&w, name, (24, 80), vec![]).await;
        match e {
            Ended::Failed { code, text } => {
                assert_eq!(code, 126);
                assert!(text.contains("/etc/shells"), "{text}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(!marker.exists());
}

#[tokio::test]
async fn two_shells_at_once_are_independent() {
    let w = world("shell-two", fast()).await;
    let a = session(
        &w,
        "/bin/sh",
        (24, 80),
        vec![keys("echo alpha-$$\n"), keys("exit 4\n")],
    );
    let b = session(
        &w,
        "/bin/sh",
        (24, 80),
        vec![keys("echo beta-$$\n"), keys("exit 5\n")],
    );
    let ((ea, oa), (eb, ob)) = tokio::join!(a, b);
    assert_eq!(ea, Ended::Exit(4), "{oa}");
    assert_eq!(eb, Ended::Exit(5), "{ob}");
    assert!(oa.contains("alpha-") && !oa.contains("beta-"));
    assert!(ob.contains("beta-") && !ob.contains("alpha-"));
}
