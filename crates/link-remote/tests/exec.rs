// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `exec` over the fake front door: separate streams, exit codes, stdin, big output, literal argv.

mod common;
use common::*;
use link_core::Liveness;
use link_remote::exec::{feed, run, Ended};
use link_remote::EXEC;
use std::time::Duration;

async fn go(w: &World, argv: &[&str], stdin: Option<Vec<u8>>) -> (Ended, Vec<u8>, Vec<u8>) {
    let s = w.open(EXEC).await;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let inp = stdin.map(|b| feed(std::io::Cursor::new(b)));
    let ended = run(
        s,
        argv.iter().map(|a| a.to_string()).collect(),
        inp,
        &mut out,
        &mut err,
    )
    .await;
    (ended, out, err)
}

#[tokio::test]
async fn stdout_and_stderr_come_back_separately_with_the_exit_code() {
    let w = world("exec-basic", fast()).await;
    let (e, out, err) = go(&w, &["sh", "-c", "echo out; echo err >&2; exit 7"], None).await;
    assert_eq!(e, Ended::Exit(7));
    assert_eq!(out, b"out\n");
    assert_eq!(err, b"err\n");
}

#[tokio::test]
async fn fifty_megabytes_on_stdout_arrive_whole_while_stderr_still_flows() {
    let w = world("exec-big", Liveness::default()).await;
    let script = "head -c 52428800 /dev/zero | tr '\\0' 'a'; i=0; while [ $i -lt 2000 ]; do echo line$i >&2; i=$((i+1)); done";
    let (e, out, err) = go(&w, &["sh", "-c", script], None).await;
    assert_eq!(e, Ended::Exit(0));
    assert_eq!(out.len(), 52_428_800);
    assert!(out.iter().all(|b| *b == b'a'));
    let lines: Vec<&str> = std::str::from_utf8(&err).unwrap().lines().collect();
    assert_eq!(lines.len(), 2000);
    assert_eq!(lines[1999], "line1999");
}

#[tokio::test]
async fn big_stdout_and_stderr_at_the_same_time_keep_their_framing() {
    let w = world("exec-both", Liveness::default()).await;
    let script = "(head -c 8388608 /dev/zero | tr '\\0' 'o') & (head -c 8388608 /dev/zero | tr '\\0' 'e' >&2) & wait; exit 3";
    let (e, out, err) = go(&w, &["sh", "-c", script], None).await;
    assert_eq!(e, Ended::Exit(3));
    assert_eq!(out.len(), 8_388_608);
    assert!(out.iter().all(|b| *b == b'o'));
    assert_eq!(err.len(), 8_388_608);
    assert!(err.iter().all(|b| *b == b'e'));
}

#[tokio::test]
async fn stdin_passes_through_and_closes() {
    let w = world("exec-stdin", fast()).await;
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let (e, out, _) = go(&w, &["cat"], Some(data.clone())).await;
    assert_eq!(e, Ended::Exit(0));
    assert_eq!(out, data);
    // no stdin given: the program sees end of input at once, nothing prompts
    let (e, out, _) = go(&w, &["sh", "-c", "cat; echo done"], None).await;
    assert_eq!(e, Ended::Exit(0));
    assert_eq!(out, b"done\n");
}

#[tokio::test]
async fn missing_program_is_127_and_a_signal_is_128_plus_n() {
    let w = world("exec-codes", fast()).await;
    let (e, _, _) = go(&w, &["definitely-not-a-program-xyz"], None).await;
    match e {
        Ended::Failed { code, text } => {
            assert_eq!(code, 127);
            assert!(text.contains("not found"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    let (e, _, _) = go(&w, &["/etc/passwd"], None).await;
    assert!(matches!(e, Ended::Failed { code: 126, .. }), "{e:?}");
    let (e, _, _) = go(&w, &["sh", "-c", "kill -TERM $$"], None).await;
    assert_eq!(e, Ended::Exit(128 + 15));
}

#[tokio::test]
async fn argv_reaches_the_program_as_literal_arguments() {
    let w = world("exec-literal", fast()).await;
    let marker = w.dir.join("pwned");
    let nasty = [
        "a b".to_string(),
        "it's \"quoted\"".to_string(),
        format!("x; touch {}", marker.display()),
        format!("$(touch {})", marker.display()),
        "`id`".to_string(),
        "*".to_string(),
    ];
    let mut argv = vec!["printf", "[%s]\n"];
    let refs: Vec<&str> = nasty.iter().map(String::as_str).collect();
    argv.extend(refs);
    let (e, out, _) = go(&w, &argv, None).await;
    assert_eq!(e, Ended::Exit(0));
    let want: String = nasty.iter().map(|a| format!("[{a}]\n")).collect();
    assert_eq!(String::from_utf8(out).unwrap(), want);
    assert!(!marker.exists(), "an argument was interpreted by a shell");
}

#[tokio::test]
async fn closing_the_stream_kills_a_program_that_is_not_reading_its_input() {
    use link_remote::proto::Msg;
    let w = world("exec-stdin-cancel", Liveness::default()).await;
    let marker = w.dir.join("marker");
    let s = w.open(EXEC).await;
    let (tx, rx) = link_core::msg::split(s);
    let script = format!("sleep 2; touch {}", marker.display());
    tx.send(
        &Msg::Run {
            argv: vec!["sh".into(), "-c".into(), script],
        }
        .encode(),
    )
    .await
    .unwrap();
    // more than a pipe holds, so the machine's write to the program blocks
    let send_all = async {
        for _ in 0..16 {
            if tx
                .send(&Msg::Stdin(vec![7u8; 65536]).encode())
                .await
                .is_err()
            {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(800), send_all).await;
    tx.close().await;
    drop(rx);
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(
        !marker.exists(),
        "the program kept running after the disconnect"
    );
}

#[tokio::test]
async fn a_program_that_never_reads_stalls_the_sender_and_a_disconnect_still_kills_it() {
    use link_remote::proto::Msg;
    let w = world("exec-stdin-bound", Liveness::default()).await;
    let marker = w.dir.join("marker");
    let s = w.open(EXEC).await;
    let (tx, rx) = link_core::msg::split(s);
    let script = format!("sleep 3; touch {}", marker.display());
    tx.send(
        &Msg::Run {
            argv: vec!["sh".into(), "-c".into(), script],
        }
        .encode(),
    )
    .await
    .unwrap();
    // 256 MB offered to a program that reads nothing: the machine must not take it all in
    let send_all = async {
        for _ in 0..4096 {
            if tx
                .send(&Msg::Stdin(vec![7u8; 65536]).encode())
                .await
                .is_err()
            {
                return true;
            }
        }
        true
    };
    let finished = tokio::time::timeout(Duration::from_millis(1500), send_all).await;
    assert!(
        finished.is_err(),
        "the machine accepted 256 MB for a program that reads nothing"
    );
    tx.close().await;
    drop(rx);
    tokio::time::sleep(Duration::from_millis(4500)).await;
    assert!(
        !marker.exists(),
        "the program kept running after the disconnect"
    );
}
