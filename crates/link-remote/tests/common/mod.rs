#![allow(dead_code)]
// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Both sides on loopback through the fake front door, with the machine's handlers registered.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_core::testkit::FrontDoor;
use link_core::*;

pub const CRED: &str = "test_credential";

pub struct World {
    pub server: Server,
    pub door: FrontDoor,
    pub client: Client,
    pub machine_key: KeyPair,
    pub device_key: KeyPair,
    pub allowed: Arc<Mutex<HashSet<PublicKey>>>,
    pub dir: std::path::PathBuf,
    /// Set to drop every direct-route datagram (the firewall case). Only in a direct world.
    pub block: Option<Arc<std::sync::atomic::AtomicBool>>,
    _direct: Option<link_core::direct::DirectServer>,
}

pub fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("link-remote-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn fast() -> Liveness {
    Liveness {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(600),
    }
}

pub fn client_config(
    url: String,
    device: KeyPair,
    machine: PublicKey,
    live: Liveness,
) -> ClientConfig {
    let mut cc = ClientConfig::new(url, device);
    cc.credential = Some(Secret::new(CRED));
    cc.machine_key = Some(machine);
    cc.liveness = live;
    cc.pool_size = 1;
    cc.backoff_min = Duration::from_millis(20);
    cc.backoff_max = Duration::from_millis(300);
    cc
}

/// Machine side serving every remote channel; computer side registers nothing.
pub async fn world(name: &str, live: Liveness) -> World {
    world_with(name, live, link_remote::serve_all).await
}

/// Like `world`, with the machine's handlers chosen by the test (a hostile machine, one with no handlers).
pub async fn world_with(name: &str, live: Liveness, setup: impl FnOnce(&Registry)) -> World {
    build(name, live, setup, false).await
}

pub fn dcfg() -> link_core::direct::DirectConfig {
    dcfg_live(Liveness {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(1000),
    })
}

/// The direct route for a test whose platform liveness is `live`: the same, but never tighter than `dcfg()`.
pub fn dcfg_for(live: Liveness) -> link_core::direct::DirectConfig {
    dcfg_live(Liveness {
        interval: live.interval,
        timeout: live.timeout.max(Duration::from_millis(1000)),
    })
}

/// The direct route with the given liveness, so a test that picks a liveness for the platform route picks the
/// same for the direct session (a slow runner can starve a 1 s timeout while a channel is still starting).
pub fn dcfg_live(liveness: Liveness) -> link_core::direct::DirectConfig {
    link_core::direct::DirectConfig {
        host_ips: Some(vec!["127.0.0.1".parse().unwrap()]),
        liveness,
        retry_min: Duration::from_millis(100),
        retry_max: Duration::from_millis(500),
        attempt_timeout: Duration::from_secs(4),
        ..Default::default()
    }
}

/// A world whose streams ride the direct route: both sides offer it, and `open` waits until it is up.
pub async fn world_direct(name: &str, live: Liveness) -> World {
    build(name, live, link_remote::serve_all, true).await
}

/// A direct-route world with the machine's handlers chosen by the test.
pub async fn world_direct_with(name: &str, live: Liveness, setup: impl FnOnce(&Registry)) -> World {
    build(name, live, setup, true).await
}

async fn build(name: &str, live: Liveness, setup: impl FnOnce(&Registry), direct: bool) -> World {
    let dir = tmp(name);
    let machine_key = KeyPair::generate();
    let device_key = KeyPair::generate();
    let allowed = Arc::new(Mutex::new(HashSet::from([device_key.public()])));
    let reg = Registry::new();
    setup(&reg);
    let a = allowed.clone();
    let server = Server::bind(
        0,
        machine_key.clone(),
        Arc::new(move |k| a.lock().unwrap().contains(k)),
        reg,
        live,
    )
    .await
    .unwrap();
    let machine_cfg = direct.then(|| dcfg_for(live));
    let block = machine_cfg.as_ref().map(|c| c.block.clone());
    let direct_server = machine_cfg.map(|c| server.enable_direct(c));
    let door = FrontDoor::start(CRED, server.local_addr()).await;
    let mut cc = client_config(door.url(), device_key.clone(), machine_key.public(), live);
    cc.direct = direct.then(|| dcfg_for(live));
    let client = Client::start(cc, Registry::new());
    World {
        server,
        door,
        client,
        machine_key,
        device_key,
        allowed,
        dir,
        block,
        _direct: direct_server,
    }
}

impl World {
    pub async fn open(&self, channel: &str) -> Stream {
        tokio::time::timeout(Duration::from_secs(10), self.client.wait_online())
            .await
            .expect("online");
        if self.block.is_some() {
            let mut rx = self.client.watch_route();
            tokio::time::timeout(
                Duration::from_secs(15),
                rx.wait_for(|i| i.route == Route::Direct),
            )
            .await
            .expect("direct route comes up")
            .unwrap();
        }
        self.client.open(channel, false).await.unwrap()
    }
}

pub mod desktop;
