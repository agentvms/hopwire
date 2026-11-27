// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
use std::io::{BufRead, BufReader};
use std::net::UdpSocket;
use std::process::{Command, Stdio};
use std::time::Duration;

fn start() -> (std::process::Child, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_link-stun"))
        .args(["--bind", "127.0.0.1:0"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, line.trim().rsplit(' ').next().unwrap().to_string())
}

fn ask(server: &str, packet: &[u8]) -> Option<Vec<u8>> {
    let c = UdpSocket::bind("127.0.0.1:0").unwrap();
    c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    c.send_to(packet, server).unwrap();
    let mut buf = [0u8; 512];
    let (n, _) = c.recv_from(&mut buf).ok()?;
    Some(buf[..n].to_vec())
}

/// The requests other clients send, byte for byte: the `stun` command-line tool (RFC 3489, no magic cookie, a
/// CHANGE-REQUEST attribute) and a modern client with SOFTWARE and FINGERPRINT attributes. Each must get an answer.
#[test]
fn answers_what_real_clients_send() {
    let (mut child, server) = start();
    let mut classic = vec![0, 1, 0, 8];
    classic.extend_from_slice(&[0xAB; 16]);
    classic.extend_from_slice(&[0, 3, 0, 4, 0, 0, 0, 0]);
    let mut modern = vec![0, 1, 0, 20, 0x21, 0x12, 0xA4, 0x42];
    modern.extend_from_slice(&[0xCD; 12]);
    modern.extend_from_slice(b"\x80\x22\x00\x08stunc\0\0\0\x80\x28\x00\x04\x01\x02\x03\x04");
    let (a, b) = (ask(&server, &classic), ask(&server, &modern));
    let _ = child.kill();
    let _ = child.wait();
    let a = a.expect("an old-style request is answered");
    assert_eq!(&a[..2], &[1, 1]);
    assert_eq!(&a[4..20], &[0xAB; 16]);
    let b = b.expect("a request with attributes is answered");
    assert_eq!(&b[..2], &[1, 1]);
    assert_eq!(&b[8..20], &[0xCD; 12]);
}

#[test]
fn answers_a_binding_request_with_the_senders_address_and_ignores_junk() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_link-stun"))
        .args(["--bind", "127.0.0.1:0"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let server = line.trim().rsplit(' ').next().unwrap().to_string();
    let c = UdpSocket::bind("127.0.0.1:0").unwrap();
    c.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let mine = c.local_addr().unwrap();
    // junk gets no answer
    c.send_to(b"hello", &server).unwrap();
    let mut buf = [0u8; 512];
    assert!(c.recv_from(&mut buf).is_err());
    // a binding request gets our own address back
    let got = link_core::stun::discover(&c, server.parse().unwrap(), Duration::from_secs(3));
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(got, Some(mine));
}
