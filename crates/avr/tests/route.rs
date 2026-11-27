// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The direct route between two paired computers (`docs/direct.md`, "Between paired computers"): the real `link-hub` crate on loopback port 0
//! as the relay, two computers paired through it, and the same stream carried over UDP/QUIC when it passes, over the relay when it does
//! not or when `direct` is off. Every address is loopback; the real routers are `scripts/route-netns.sh`.

mod common;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use avr::anyend::{self, Asker, Thing};
use avr::app::Target;
use avr::pair;
use avr::remote::Conn;
use common::Computer;
use link_core::direct::DirectConfig;
use link_core::{Liveness, Route, Server};
use link_hub::{Hub, HubConfig};
use link_remote::exec::Ended;
use link_remote::EXEC;

struct Yes;

impl Asker for Yes {
    fn is_terminal(&self) -> bool {
        true
    }
    fn ask(&mut self, _: &str) -> Option<String> {
        Some("y\n".into())
    }
}

/// Direct settings for loopback: no STUN, only the host address, quick retries, short attempts.
fn dcfg() -> DirectConfig {
    DirectConfig {
        host_ips: Some(vec!["127.0.0.1".parse().unwrap()]),
        liveness: Liveness {
            interval: Duration::from_millis(100),
            timeout: Duration::from_millis(1500),
        },
        retry_min: Duration::from_millis(100),
        retry_max: Duration::from_millis(400),
        attempt_timeout: Duration::from_secs(3),
        ..DirectConfig::default()
    }
}

struct World {
    hub: Hub,
    a: Computer, // "alice", the host
    b: Computer, // "bob", who reaches out
}

impl World {
    fn base(&self) -> String {
        format!("ws://{}", self.hub.addr())
    }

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
        // alice lets bob run commands
        anyend::allow(&a.dir, "bob", Thing::Shell, &mut Yes).unwrap();
        World { hub, a, b }
    }

    /// Alice's service, with `direct` as its direct-route settings.
    fn host(&self, direct: Option<DirectConfig>) -> Server {
        anyend::start_host_with(
            &self.a.dir,
            self.a.key.clone(),
            &self.base(),
            Duration::from_secs(10),
            Liveness {
                interval: Duration::from_millis(200),
                timeout: Duration::from_secs(5),
            },
            direct,
        )
    }

    /// Bob reaches alice the way the commands do, with `direct` as the settings of his side.
    fn dial(&self, direct: Option<DirectConfig>) -> Conn {
        let base = self.base();
        Conn::dial_with(
            self.b.key.clone(),
            Target {
                url: base.clone(),
                machine_key: self.a.key.public(),
                credential: None,
                relay: Some(base),
                peers_dir: Some(self.b.dir.clone()),
            },
            &self.b.dir,
            move |cfg| cfg.direct = direct,
        )
    }
}

/// Run `echo <word>` on the far computer over `conn`; the route of the stream it ran on.
async fn echo_there(conn: &Conn, word: &str) -> Route {
    let s = conn.open(EXEC).await.expect("the stream opens");
    let route = s.route();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let ended = link_remote::exec::run(
        s,
        vec!["echo".into(), word.into()],
        None,
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(ended, Ended::Exit(0), "{}", String::from_utf8_lossy(&err));
    assert_eq!(String::from_utf8_lossy(&out).trim(), word);
    route
}

#[tokio::test(flavor = "multi_thread")]
async fn two_paired_computers_go_direct_when_udp_passes() {
    let w = World::paired().await;
    let _host = w.host(Some(dcfg()));
    let conn = w.dial(Some(dcfg()));
    assert_eq!(echo_there(&conn, "direct-hello").await, Route::Direct);
    let info = conn.client.route();
    assert_eq!(info.route, Route::Direct, "{}", info.describe());
    assert!(
        info.local.is_some() && info.remote.is_some(),
        "the pair in use is named: {}",
        info.describe()
    );
    // the direct sessions know their addresses too
    let direct: Vec<_> = conn
        .client
        .sessions()
        .sessions()
        .into_iter()
        .filter(|s| s.route() == Route::Direct)
        .collect();
    assert!(!direct.is_empty());
    assert!(direct.iter().all(|s| s.addrs().remote == info.remote));
    conn.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_off_keeps_every_stream_on_the_relay() {
    let w = World::paired().await;
    let _host = w.host(Some(dcfg())); // the far end would answer; this side does not ask
    let conn = w.dial(None);
    assert_eq!(echo_there(&conn, "relay-hello").await, Route::Platform);
    // and it stays there: nothing was ever offered
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(echo_there(&conn, "still-relay").await, Route::Platform);
    assert_eq!(conn.client.route().route, Route::Platform);
    conn.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_does_not_know_the_direct_route_is_still_reached_over_the_relay() {
    let w = World::paired().await;
    let _host = w.host(None); // an older program, or direct=off here: it refuses the `direct` channel
    let conn = w.dial(Some(dcfg()));
    assert_eq!(echo_there(&conn, "plain-hello").await, Route::Platform);
    conn.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_udp_falls_back_to_the_relay_and_comes_back_when_it_passes() {
    let w = World::paired().await;
    let _host = w.host(Some(dcfg()));
    let mine = dcfg();
    mine.block.store(true, Ordering::Relaxed); // a firewall on this side drops every UDP datagram
    let block = mine.block.clone();
    let conn = Arc::new(w.dial(Some(mine)));
    assert_eq!(echo_there(&conn, "blocked-hello").await, Route::Platform);
    assert_eq!(conn.client.route().route, Route::Platform);
    // the firewall opens: the next attempt goes direct, new streams follow, nothing was restarted
    block.store(false, Ordering::Relaxed);
    let mut route = conn.client.watch_route();
    tokio::time::timeout(Duration::from_secs(15), async {
        while route.borrow().route != Route::Direct {
            route.changed().await.unwrap();
        }
    })
    .await
    .expect("direct came up once UDP passed");
    assert_eq!(echo_there(&conn, "back-hello").await, Route::Direct);
}
