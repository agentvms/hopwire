// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Two programs that know the same pair keys meet through a local hub and run a full link session over the relayed pipe.
//! (Fail-first for the brief's first done-when: on the base commit there is no hub, no host mode and no relay dialer.)

mod common;
use common::*;
use link_remote::cp::{download, upload};
use link_remote::CP;
use std::sync::Arc;
use std::time::Duration;

fn machine_registry() -> Arc<link_core::Registry> {
    let reg = link_core::Registry::new();
    link_remote::serve_all(&reg);
    echo(&reg);
    reg
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("link-hub-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn two_clients_with_the_same_pair_keys_meet_through_the_hub_and_copy_a_file() {
    let hub = hub().await;
    // an eavesdropper between both programs and the hub: it sees whatever the hub sees
    let (tap_addr, seen, _tap) = tap(hub.addr(), 64 * 1024 * 1024).await;
    let url = format!("ws://{tap_addr}");
    let p = pair();
    let (_server, _) = host_at(&url, &p, machine_registry(), false);
    let client = client_at(&url, &p, false);
    tokio::time::timeout(Duration::from_secs(10), client.wait_online())
        .await
        .expect("online through the hub");

    let dir = tmp("copy");
    let marker = b"PLAINTEXT-MARKER-0123456789-abcdefghijklmnop\n";
    let body: Vec<u8> = marker.iter().cycle().take(3_000_000).copied().collect();
    let src = dir.join("note.txt");
    std::fs::write(&src, &body).unwrap();
    let on_machine = dir.join("machine");
    std::fs::create_dir_all(&on_machine).unwrap();

    let s = client.open(CP, false).await.unwrap();
    let up = upload(
        s,
        vec![src.clone()],
        format!("{}/", on_machine.display()),
        false,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!((up.files, up.bytes), (1, body.len() as u64));
    assert_eq!(std::fs::read(on_machine.join("note.txt")).unwrap(), body);

    let back = dir.join("back");
    std::fs::create_dir_all(&back).unwrap();
    let s = client.open(CP, false).await.unwrap();
    let down = download(
        s,
        vec![on_machine.join("note.txt").display().to_string()],
        back.clone(),
        true,
        false,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(down.files, 1);
    assert_eq!(std::fs::read(back.join("note.txt")).unwrap(), body);

    // the hub carried it, and saw only ciphertext: the marker is nowhere in what passed it
    assert!(hub.stats().forwarded > 6_000_000, "{:?}", hub.stats());
    let seen = seen.lock().unwrap().clone();
    assert!(seen.len() > 6_000_000, "the tap saw {} bytes", seen.len());
    assert!(
        !seen.windows(16).any(|w| w == &marker[..16]),
        "plaintext crossed the hub"
    );
    assert!(!seen.windows(16).any(|w| w == &body[..16]));
}

#[tokio::test]
async fn a_shell_command_runs_over_the_relayed_pipe_with_its_exit_code() {
    let hub = hub().await;
    let url = format!("ws://{}", hub.addr());
    let p = pair();
    let (_server, _) = host_at(&url, &p, machine_registry(), false);
    let client = client_at(&url, &p, false);
    tokio::time::timeout(Duration::from_secs(10), client.wait_online())
        .await
        .expect("online");
    let s = client.open(link_remote::EXEC, false).await.unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let ended = link_remote::exec::run(
        s,
        vec!["sh".into(), "-c".into(), "echo via-the-hub; exit 5".into()],
        None,
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(ended, link_remote::exec::Ended::Exit(5));
    assert_eq!(out, b"via-the-hub\n");
}

#[tokio::test]
async fn the_direct_route_comes_up_from_a_session_the_hub_relays() {
    let hub = hub().await;
    let url = format!("ws://{}", hub.addr());
    let p = pair();
    let (_server, _direct) = host_at(&url, &p, machine_registry(), true);
    let client = client_at(&url, &p, true);
    tokio::time::timeout(Duration::from_secs(10), client.wait_online())
        .await
        .expect("online");
    let mut rx = client.watch_route();
    tokio::time::timeout(
        Duration::from_secs(15),
        rx.wait_for(|i| i.route == link_core::Route::Direct),
    )
    .await
    .expect("the direct route is introduced inside the relayed session and comes up")
    .unwrap();
    let mut s = client.open("echo", false).await.unwrap();
    s.send(b"over the direct route").await.unwrap();
    assert_eq!(&s.recv().await.unwrap()[..], b"over the direct route");
}

#[tokio::test]
async fn a_client_with_another_machines_key_is_refused_by_the_handshake_not_by_the_hub() {
    let hub = hub().await;
    let url = format!("ws://{}", hub.addr());
    let p = pair();
    let (_server, _) = host_at(&url, &p, machine_registry(), false);
    // a stranger who learned the id (say, from a log) but is not an allowed device
    let stranger = link_core::KeyPair::generate();
    let bad = Pair {
        machine: p.machine.clone(),
        device: stranger,
        id: p.id.clone(),
    };
    let client = client_at(&url, &bad, false);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        client.sessions().is_empty(),
        "no session for a device the machine does not list"
    );
    assert_ne!(client.state(), link_core::LinkState::Online);
}
