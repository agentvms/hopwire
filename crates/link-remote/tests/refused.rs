// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Nothing runs, nothing is written and no bytes come back for a computer that is not signed in twice,
//! on each of the three channels; and the machine cannot ask the computer to run or write anything.

mod common;
use common::*;
use link_core::{Client, KeyPair, Registry, Secret, Stream};
use link_remote::proto::Msg;
use link_remote::{CP, EXEC, SHELL};
use std::time::Duration;

const CHANNELS: [&str; 3] = [EXEC, SHELL, CP];

/// The first message each channel acts on, built to create `marker` if it were ever served.
fn bait(channel: &str, marker: &std::path::Path) -> Vec<Vec<u8>> {
    match channel {
        EXEC => vec![Msg::Run {
            argv: vec!["touch".into(), marker.display().to_string()],
        }
        .encode()],
        SHELL => vec![
            Msg::ShellOpen {
                shell: "/bin/sh".into(),
                term: "xterm".into(),
                rows: 24,
                cols: 80,
            }
            .encode(),
            Msg::Input(format!("touch {}\n", marker.display()).into_bytes()).encode(),
        ],
        _ => vec![
            Msg::CpPut {
                dest: marker.display().to_string(),
                tops: 1,
            }
            .encode(),
            Msg::CpFile {
                rel: "x".into(),
                size: 1,
                mode: 0o644,
            }
            .encode(),
            Msg::CpData(vec![1]).encode(),
            Msg::CpFileEnd { sha256: [0; 32] }.encode(),
            Msg::CpEnd.encode(),
        ],
    }
}

/// Try every channel through `client`. Whatever happens, no bytes may come back and the marker must not appear.
async fn knock(client: &Client, dir: &std::path::Path, why: &str) {
    for ch in CHANNELS {
        let marker = dir.join(format!("{ch}-{}-marker", why.replace(' ', "-")));
        let online = tokio::time::timeout(Duration::from_millis(1500), client.wait_online()).await;
        let stream: Option<Stream> = if online.is_ok() {
            client.open(ch, false).await.ok()
        } else {
            None
        };
        if let Some(s) = stream {
            let (tx, mut rx) = link_core::msg::split(s);
            for m in bait(ch, &marker) {
                let _ = tx.send(&m).await;
            }
            let got = tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await;
            assert!(
                matches!(got, Ok(None)),
                "{why}/{ch}: got bytes back or no refusal: {got:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !marker.exists(),
            "{why}/{ch}: the machine ran what it was told"
        );
    }
}

fn cfg(w: &World, cred: Option<&str>, key: KeyPair, pin: link_core::PublicKey) -> Client {
    let mut c = client_config(w.door.url(), key, pin, fast());
    c.credential = cred.map(Secret::new);
    Client::start(c, Registry::new())
}

#[tokio::test]
async fn a_wrong_or_missing_front_door_credential_gets_nothing_on_any_channel() {
    let w = world("refused-cred", fast()).await;
    let pin = w.machine_key.public();
    let bad = cfg(&w, Some("wrong_credential"), w.device_key.clone(), pin);
    knock(&bad, &w.dir, "wrong credential").await;
    let none = cfg(&w, None, w.device_key.clone(), pin);
    knock(&none, &w.dir, "no credential").await;
}

#[tokio::test]
async fn an_unknown_device_key_gets_nothing_on_any_channel() {
    let w = world("refused-device", fast()).await;
    let stranger = cfg(&w, Some(CRED), KeyPair::generate(), w.machine_key.public());
    knock(&stranger, &w.dir, "unknown device").await;
}

#[tokio::test]
async fn a_computer_that_pins_another_machine_never_sends_anything() {
    let w = world("refused-pin", fast()).await;
    let wrong = cfg(
        &w,
        Some(CRED),
        w.device_key.clone(),
        KeyPair::generate().public(),
    );
    knock(&wrong, &w.dir, "wrong machine key").await;
}

#[tokio::test]
async fn a_removed_device_gets_nothing_on_any_channel() {
    let w = world("refused-removed", fast()).await;
    let ok = cfg(&w, Some(CRED), w.device_key.clone(), w.machine_key.public());
    tokio::time::timeout(Duration::from_secs(5), ok.wait_online())
        .await
        .unwrap();
    w.allowed.lock().unwrap().remove(&w.device_key.public());
    // the machine closes its sessions within a liveness tick
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while !w.server.sessions().is_empty() {
        assert!(
            std::time::Instant::now() < end,
            "removed device still connected"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    knock(&ok, &w.dir, "removed device").await;
}

#[tokio::test]
async fn the_machine_cannot_ask_the_computer_to_run_or_write_anything() {
    let w = world("refused-reverse", fast()).await;
    tokio::time::timeout(Duration::from_secs(5), w.client.wait_online())
        .await
        .unwrap();
    for ch in CHANNELS {
        let marker = w.dir.join(format!("{ch}-reverse-marker"));
        let s = w.server.open(ch, false).await.unwrap();
        let (tx, mut rx) = link_core::msg::split(s);
        for m in bait(ch, &marker) {
            let _ = tx.send(&m).await;
        }
        let got = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
        assert!(
            matches!(got, Ok(None)),
            "{ch}: the computer answered: {got:?}"
        );
        assert!(
            !marker.exists(),
            "{ch}: the computer ran something the machine sent"
        );
    }
}
