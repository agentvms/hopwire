// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A stand-in for the platform's front door, for local runs and measurements.
//! `cargo run -p link-core --features testkit --example fake-front-door -- <fake credential> <machine sync port | host:port> [<listen addr:port>]`
//! Prints `url=ws://<listen addr>:<port>` and runs until killed. By default it listens on loopback and forwards to
//! 127.0.0.1:<port>; the network-namespace test gives both addresses. The credential is a made-up test value.

use std::net::SocketAddr;

use link_core::testkit::FrontDoor;

#[tokio::main]
async fn main() {
    let mut a = std::env::args().skip(1);
    let (Some(cred), Some(to)) = (a.next(), a.next()) else {
        eprintln!("usage: fake-front-door <fake credential> <machine sync port | host:port> [<listen addr:port>]");
        std::process::exit(2);
    };
    let backend: SocketAddr = match to.parse::<u16>() {
        Ok(port) => ([127, 0, 0, 1], port).into(),
        Err(_) => to.parse().expect("backend must be a port or addr:port"),
    };
    let bind: SocketAddr = match a.next() {
        Some(b) => b.parse().expect("listen address must be addr:port"),
        None => ([127, 0, 0, 1], 0).into(),
    };
    let door = FrontDoor::start_on(bind, &cred, backend).await;
    println!("url={}", door.url());
    std::future::pending::<()>().await;
}
