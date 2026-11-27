// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Machine side of the direct route: answer an introduction that arrives on the platform
//! session, open one UDP socket for that attempt, and accept the QUIC connection only from the
//! introduced peer. The device must sign in with Noise like on the platform route, and it must be
//! the device that made the introduction.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::sync::{watch, Notify};
use tokio_tungstenite::tungstenite::protocol::Role as WsRole;

use super::diagnose::{diagnose, Evidence, Outcome, Side, Stun};
use super::pin::{self, Fingerprint};
use super::sock::Gate;
use super::{
    binding, endpoint, gather, kind_of, pair_of, parse_fp, parse_token, server_config,
    start_probes, ws_over, Cand, DirectConfig, RouteInfo, Sig, CHANNEL,
};
use crate::error::{Error, Result};
use crate::keys::{KeyPair, PublicKey};
use crate::msg::MsgStream;
use crate::noise;
use crate::registry::Registry;
use crate::server::Allow;
use crate::session::{spawn, Addrs, Params, Role, Route, Stream};
use crate::set::SessionSet;

const SIGNAL_WAIT: Duration = Duration::from_secs(5);
/// Attempts being set up at once, over all devices (each holds one UDP socket for at most the attempt time).
const MAX_PENDING: usize = 4;

struct Ctx {
    registry: Weak<Registry>,
    set: SessionSet,
    key: KeyPair,
    allow: Allow,
    cfg: DirectConfig,
    /// Attempts still being set up, one per device: a new offer from the same device replaces its old one.
    pending: Mutex<HashMap<PublicKey, (u64, Arc<Notify>)>>,
    /// Open connections by id: `Some(how reached)` once one signed in. Closing removes the entry, so a late sign-in finds none and
    /// cannot register. The route is derived from this under its lock.
    routes: Mutex<HashMap<usize, Option<Reached>>>,
    info: watch::Sender<RouteInfo>,
}

/// How a signed-in connection was reached: the kind and the addresses of its pair (`local` is `None` when not known for sure).
/// Ordered by kind first, so the route is the same whichever connection signed in last.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Reached {
    kind: String,
    local: Option<SocketAddr>,
    remote: SocketAddr,
}

/// Handle on the machine's direct route: what it is doing now.
pub struct DirectServer {
    info: watch::Receiver<RouteInfo>,
}

impl DirectServer {
    pub fn route(&self) -> RouteInfo {
        self.info.borrow().clone()
    }

    pub fn watch_route(&self) -> watch::Receiver<RouteInfo> {
        self.info.clone()
    }
}

/// Answer introductions on the `direct` channel of `registry`. Nothing listens until a signed-in
/// device asks for a direct attempt; each attempt opens one UDP socket and closes it again.
pub fn serve(
    registry: &Arc<Registry>,
    set: SessionSet,
    key: KeyPair,
    allow: Allow,
    cfg: DirectConfig,
) -> DirectServer {
    let (info, rx) = watch::channel(RouteInfo::platform());
    let cx = Arc::new(Ctx {
        registry: Arc::downgrade(registry),
        set,
        key,
        allow,
        cfg,
        pending: Mutex::new(HashMap::new()),
        routes: Mutex::new(HashMap::new()),
        info,
    });
    registry.handle(CHANNEL, move |stream| {
        let cx = cx.clone();
        tokio::spawn(async move { attempt(cx, stream).await });
    });
    DirectServer { info: rx }
}

/// Holds a device's place among the attempts being set up; dropped when the connection is up or the attempt ends.
struct Pending {
    cx: Arc<Ctx>,
    device: PublicKey,
    id: u64,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut p = self.cx.pending.lock().unwrap();
        if p.get(&self.device).is_some_and(|(id, _)| *id == self.id) {
            p.remove(&self.device);
        }
    }
}

async fn attempt(cx: Arc<Ctx>, sig: Stream) {
    let device = sig.remote_key();
    let mut m = MsgStream::new(sig);
    let Ok(Some(raw)) = tokio::time::timeout(SIGNAL_WAIT, m.recv()).await else {
        return;
    };
    let Ok(Sig::Offer {
        cert, token, cands, ..
    }) = serde_json::from_slice::<Sig>(&raw)
    else {
        return;
    };
    let (Some(peer_fp), Some(peer_token)) = (parse_fp(&cert), parse_token(&token)) else {
        return;
    };
    let cancel = Arc::new(Notify::new());
    let id = u64::from_be_bytes(super::random());
    let full = {
        let mut p = cx.pending.lock().unwrap();
        match p.insert(device, (id, cancel.clone())) {
            Some((_, old)) => {
                old.notify_one(); // the same device asks again: its earlier attempt is over
                false
            }
            None if p.len() > MAX_PENDING => {
                p.remove(&device);
                true
            }
            None => false,
        }
    };
    if full {
        let _ = m.send(&no("busy")).await;
        return;
    }
    let pending = Pending {
        cx: cx.clone(),
        device,
        id,
    };
    if let Err(e) = run(
        &cx,
        device,
        &m,
        (peer_fp, peer_token, cands),
        (&cancel, pending),
    )
    .await
    {
        tracing::debug!("direct attempt ended: {e}");
    }
}

fn no(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&Sig::No {
        reason: reason.into(),
    })
    .unwrap_or_default()
}

async fn run(
    cx: &Arc<Ctx>,
    device: PublicKey,
    m: &MsgStream,
    (peer_fp, peer_token, cands): (Fingerprint, [u8; 16], Vec<Cand>),
    (cancel, pending): (&Notify, Pending),
) -> Result<()> {
    let local = match gather(&cx.cfg).await {
        Ok(l) => l,
        Err(e) => {
            // Say so (a closed stream reads as "the program has no direct route"); the computer retries on its backoff.
            let _ = m.send(&no("no-port")).await;
            return Err(e);
        }
    };
    let gate = Gate::new(
        cands.iter().map(|c| c.addr),
        local.token,
        cx.cfg.block.clone(),
    );
    let server = server_config(&local.cert, peer_fp, cx.cfg.liveness)?;
    let ep = endpoint(&local, gate.clone(), Some(server))?;
    let answer = Sig::Answer {
        attempt: 0,
        cert: pin::hex(&local.cert.fingerprint),
        token: pin::hex(&local.token),
        cands: local.cands.clone(),
    };
    m.send(&serde_json::to_vec(&answer).map_err(|_| Error::Closed)?)
        .await?;
    let probes = start_probes(
        &local.std_sock,
        peer_token,
        cands.iter().map(|c| c.addr).collect(),
        cx.cfg.block.clone(),
    )?;
    let wait = cx.cfg.attempt_timeout;
    let conn = async {
        let incoming = ep.accept().await.ok_or(Error::Closed)?;
        incoming.await.map_err(|e| Error::Connect(e.to_string()))
    };
    // Nothing connected: say why on the machine's own status (unless a direct route is up).
    let started = std::time::Instant::now();
    let say_why = || {
        let stun = if cx.cfg.stun.is_none() {
            Stun::NotSet
        } else if local.cands.iter().any(|c| c.kind == "srflx") {
            Stun::Answered
        } else {
            Stun::NoAnswer
        };
        let why = diagnose(&Evidence {
            side: Side::Machine,
            own: &local.cands,
            peer: &cands,
            stun,
            probes_seen: gate.learned.load(Ordering::Relaxed),
            mapping: super::Mapping::Unknown,
            outcome: Outcome::TimedOut,
        });
        cx.info.send_if_modified(|cur| {
            let new = RouteInfo::platform_why(why);
            let fresh = cur.route == Route::Platform && *cur != new;
            if fresh {
                *cur = new;
            }
            fresh
        });
    };
    let conn = tokio::select! {
        r = tokio::time::timeout(wait, conn) => match r {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                say_why();
                return Err(Error::Timeout);
            }
        },
        _ = cancel.notified() => {
            // The computer asked again before this attempt ran out: it has been waiting long enough to say why.
            if started.elapsed() >= wait / 2 {
                say_why();
            }
            return Err(Error::Closed);
        }
    };
    probes.stop();
    drop(pending);
    let kind = kind_of(&cands, conn.remote_address());
    let (ours, theirs) = pair_of(&conn, &local, &kind);
    let reached = Reached {
        kind,
        local: ours,
        remote: theirs,
    };
    let extra = binding(&peer_fp, &local.cert.fingerprint);
    let live = Arc::new(AtomicUsize::new(0));

    // Close the connection when nothing signed in within the attempt time.
    let (c, l) = (conn.clone(), live.clone());
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        if l.load(Ordering::SeqCst) == 0 {
            c.close(1u8.into(), b"nobody signed in");
        }
    });

    let conn_id = conn.stable_id();
    open(cx, conn_id);
    loop {
        let (send, recv) = tokio::select! {
            r = conn.accept_bi() => match r { Ok(x) => x, Err(_) => break },
            _ = conn.closed() => break,
        };
        let (cx2, conn2, live2, extra2, reached2) = (
            cx.clone(),
            conn.clone(),
            live.clone(),
            extra.clone(),
            reached.clone(),
        );
        tokio::spawn(async move {
            let mut ws = ws_over(recv, send, WsRole::Server).await;
            let allow = cx2.allow.clone();
            let ok = move |k: &PublicKey| *k == device && allow(k);
            let Ok(est) = noise::respond_bound(&mut ws, &cx2.key, &ok, &extra2).await else {
                return; // wrong or unintroduced device: nothing opens
            };
            let allow = cx2.allow.clone();
            let remote = est.remote;
            let Some(reg) = cx2.registry.upgrade() else {
                return;
            };
            let session = spawn(
                ws,
                Params {
                    transport: est.transport,
                    role: Role::Responder,
                    route: Route::Direct,
                    remote,
                    registry: reg.clone(),
                    liveness: cx2.cfg.liveness,
                    keep: Some(Arc::new(move || allow(&remote))),
                    on_close: None,
                    addrs: Addrs {
                        local: reached2.local,
                        remote: Some(reached2.remote),
                    },
                },
            );
            live2.fetch_add(1, Ordering::SeqCst);
            cx2.set.add(session.clone());
            announce(&cx2, conn_id, reached2);
            reg.run_hooks(&session);
            let s2 = session.clone();
            tokio::spawn(async move {
                s2.closed().await;
                if live2.fetch_sub(1, Ordering::SeqCst) == 1 {
                    conn2.close(0u8.into(), b"done");
                }
            });
        });
    }
    conn.closed().await;
    withdraw(cx, conn_id);
    ep.close(0u8.into(), b"");
    let _ = tokio::time::timeout(Duration::from_secs(1), ep.wait_idle()).await;
    Ok(())
}

/// A connection was accepted: it can now sign in, until it closes.
fn open(cx: &Ctx, id: usize) {
    cx.routes.lock().unwrap().insert(id, None);
}

/// A connection signed in: record it (once) and publish the route, both under the lock. A closed connection is gone from the
/// map, so a sign-in that finishes after closure changes nothing.
fn announce(cx: &Ctx, id: usize, reached: Reached) {
    let mut routes = cx.routes.lock().unwrap();
    if let Some(slot) = routes.get_mut(&id) {
        slot.get_or_insert(reached);
        publish(cx, &routes);
    }
}

/// A connection closed: forget it for good; one that never signed in changes no route.
fn withdraw(cx: &Ctx, id: usize) {
    let mut routes = cx.routes.lock().unwrap();
    if let Some(Some(_)) = routes.remove(&id) {
        publish(cx, &routes);
    }
}

fn publish(cx: &Ctx, routes: &HashMap<usize, Option<Reached>>) {
    let info = match routes.values().flatten().min() {
        Some(r) => RouteInfo::direct(r.kind.clone(), r.local, Some(r.remote)),
        None => RouteInfo::platform(),
    };
    let _ = cx.info.send(info);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reached(kind: &str) -> Reached {
        Reached {
            kind: kind.into(),
            local: Some("10.0.0.2:5000".parse().unwrap()),
            remote: "203.0.113.5:4000".parse().unwrap(),
        }
    }

    fn ctx() -> Ctx {
        Ctx {
            registry: Weak::new(),
            set: SessionSet::default(),
            key: KeyPair::generate(),
            allow: Arc::new(|_| true),
            cfg: DirectConfig::default(),
            pending: Mutex::new(HashMap::new()),
            routes: Mutex::new(HashMap::new()),
            info: watch::channel(RouteInfo::platform()).0,
        }
    }

    #[test]
    fn a_connection_that_never_signed_in_cannot_withdraw_another() {
        let cx = ctx();
        let rx = cx.info.subscribe();
        open(&cx, 1);
        open(&cx, 2);
        announce(&cx, 1, reached("host"));
        assert_eq!(
            rx.borrow().describe(),
            "direct (host) 10.0.0.2:5000 -> 203.0.113.5:4000"
        );
        withdraw(&cx, 2); // pinned QUIC that closed without a Noise sign-in
        assert_eq!(
            rx.borrow().describe(),
            "direct (host) 10.0.0.2:5000 -> 203.0.113.5:4000"
        );
        withdraw(&cx, 1);
        assert_eq!(rx.borrow().describe(), "platform");
    }

    #[test]
    fn a_later_sign_in_announces_even_if_an_earlier_stream_failed() {
        let cx = ctx();
        let rx = cx.info.subscribe();
        open(&cx, 7);
        withdraw(&cx, 8); // nothing announced yet: no change
        assert_eq!(rx.borrow().describe(), "platform");
        announce(&cx, 7, reached("srflx"));
        announce(&cx, 7, reached("srflx")); // second session on the same connection counts once
        assert_eq!(
            rx.borrow().describe(),
            "direct (srflx) 10.0.0.2:5000 -> 203.0.113.5:4000"
        );
        withdraw(&cx, 7);
        assert_eq!(rx.borrow().describe(), "platform");
    }

    #[test]
    fn a_sign_in_finishing_after_the_connection_closed_cannot_register() {
        let cx = ctx();
        let rx = cx.info.subscribe();
        open(&cx, 3);
        withdraw(&cx, 3); // closed while the sign-in task was paused
        announce(&cx, 3, reached("host"));
        assert_eq!(rx.borrow().describe(), "platform");
        assert!(cx.routes.lock().unwrap().is_empty());
        // an open, signed-in connection: a second delayed sign-in after its closure changes nothing either
        open(&cx, 4);
        announce(&cx, 4, reached("host"));
        withdraw(&cx, 4);
        announce(&cx, 4, reached("host"));
        assert_eq!(rx.borrow().describe(), "platform");
    }
}

/// The machine's direct answer to real pinned QUIC peers: who gets a session and who does not.
#[cfg(test)]
mod signin_tests {
    use super::*;
    use crate::direct::{client_config, pin, Cand};
    use crate::noise;
    use crate::session::Route;
    use crate::testkit::FrontDoor;
    use crate::{Client, ClientConfig, Liveness, Secret, Server};
    use std::collections::HashSet;

    const CRED: &str = "fake";

    struct Env {
        server: Server,
        direct: DirectServer,
        door: FrontDoor,
        key: KeyPair,
        cfg: DirectConfig,
        allowed: Arc<Mutex<HashSet<PublicKey>>>,
    }

    async fn env(allowed: &[&KeyPair]) -> Env {
        let cfg = DirectConfig {
            host_ips: Some(vec!["127.0.0.1".parse().unwrap()]),
            attempt_timeout: Duration::from_secs(2),
            ..DirectConfig::default()
        };
        let key = KeyPair::generate();
        let set: HashSet<PublicKey> = allowed.iter().map(|k| k.public()).collect();
        let allowed = Arc::new(Mutex::new(set));
        let a = allowed.clone();
        let server = Server::bind(
            0,
            key.clone(),
            Arc::new(move |k| a.lock().unwrap().contains(k)),
            Registry::new(),
            Liveness::default(),
        )
        .await
        .unwrap();
        let direct = server.enable_direct(cfg.clone());
        let door = FrontDoor::start(CRED, server.local_addr()).await;
        Env {
            server,
            direct,
            door,
            key,
            cfg,
            allowed,
        }
    }

    fn client(e: &Env, device: &KeyPair, direct: bool) -> Client {
        let mut c = ClientConfig::new(e.door.url(), device.clone());
        c.credential = Some(Secret::new(CRED));
        c.machine_key = Some(e.key.public());
        c.direct = direct.then(|| e.cfg.clone());
        Client::start(c, Registry::new())
    }

    async fn direct_up(c: &Client) {
        let mut rx = c.watch_route();
        tokio::time::timeout(
            Duration::from_secs(5),
            rx.wait_for(|r| r.route == Route::Direct),
        )
        .await
        .expect("direct route")
        .unwrap();
    }

    /// What a pinned QUIC peer holds after a real introduction through `via`.
    struct Peer {
        _ep: quinn::Endpoint,
        _sig: MsgStream,
        conn: quinn::Connection,
        extra: Vec<u8>,
    }

    async fn introduce(e: &Env, via: &Client) -> Peer {
        via.wait_online().await;
        let local = gather(&e.cfg).await.unwrap();
        let mut sig = MsgStream::new(via.open(CHANNEL, true).await.unwrap());
        let offer = Sig::Offer {
            attempt: 1,
            cert: pin::hex(&local.cert.fingerprint),
            token: pin::hex(&local.token),
            cands: local.cands.clone(),
        };
        sig.send(&serde_json::to_vec(&offer).unwrap())
            .await
            .unwrap();
        let raw = tokio::time::timeout(Duration::from_secs(2), sig.recv())
            .await
            .unwrap()
            .unwrap();
        let Sig::Answer { cert, cands, .. } = serde_json::from_slice(&raw).unwrap() else {
            panic!("answer")
        };
        let cands: Vec<Cand> = cands;
        let machine_fp = parse_fp(&cert).unwrap();
        let gate = Gate::new(
            cands.iter().map(|c| c.addr),
            local.token,
            e.cfg.block.clone(),
        );
        let ep = endpoint(&local, gate, None).unwrap();
        let cc = client_config(&local.cert, machine_fp, e.cfg.liveness).unwrap();
        let conn = tokio::time::timeout(
            Duration::from_secs(2),
            ep.connect_with(cc, cands[0].addr, pin::SERVER_NAME)
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        Peer {
            extra: binding(&local.cert.fingerprint, &machine_fp),
            _ep: ep,
            _sig: sig,
            conn,
        }
    }

    async fn sign_in(p: &Peer, key: &KeyPair, machine: PublicKey) -> Result<noise::Established> {
        let (send, recv) = p
            .conn
            .open_bi()
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut ws = ws_over(recv, send, WsRole::Client).await;
        noise::initiate_bound(&mut ws, key, Some(machine), &p.extra).await
    }

    async fn no_direct_session(e: &Env) {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let n = e
            .server
            .sessions()
            .sessions()
            .iter()
            .filter(|s| s.route() == Route::Direct)
            .count();
        assert_eq!(n, 0, "a direct session was exposed");
        assert_eq!(e.direct.route().route, Route::Platform);
    }

    #[tokio::test]
    async fn a_device_the_machine_does_not_know_gets_no_session() {
        let b = KeyPair::generate();
        let e = env(&[&b]).await;
        let via = client(&e, &b, false);
        let p = introduce(&e, &via).await;
        let stranger = KeyPair::generate();
        assert!(sign_in(&p, &stranger, e.key.public()).await.is_err());
        no_direct_session(&e).await;
    }

    #[tokio::test]
    async fn an_allowed_device_other_than_the_introducer_gets_no_session() {
        let (b, c) = (KeyPair::generate(), KeyPair::generate());
        let e = env(&[&b, &c]).await;
        let via = client(&e, &b, false);
        let p = introduce(&e, &via).await;
        assert!(sign_in(&p, &c, e.key.public()).await.is_err());
        no_direct_session(&e).await;
        // the introduced device itself still gets in
        assert!(sign_in(&p, &b, e.key.public()).await.is_ok());
    }

    #[tokio::test]
    async fn a_wrong_machine_key_is_refused_by_the_device_and_opens_nothing() {
        let b = KeyPair::generate();
        let e = env(&[&b]).await;
        let via = client(&e, &b, false);
        let p = introduce(&e, &via).await;
        let other = KeyPair::generate().public();
        assert!(matches!(
            sign_in(&p, &b, other).await,
            Err(Error::WrongMachine)
        ));
        no_direct_session(&e).await;
    }

    #[tokio::test]
    async fn a_connection_that_never_signs_in_does_not_change_another_devices_route() {
        let (a, b) = (KeyPair::generate(), KeyPair::generate());
        let e = env(&[&a, &b]).await;
        let ca = client(&e, &a, true);
        direct_up(&ca).await;
        let cb = client(&e, &b, false);
        let p = introduce(&e, &cb).await;
        // B never signs in; the machine closes it after the attempt time.
        tokio::time::timeout(Duration::from_secs(5), p.conn.closed())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(e.server.sessions().route(), Route::Direct);
        assert_eq!(e.direct.route().route, Route::Direct);
        let _ = &e.allowed;
    }

    #[tokio::test]
    async fn a_failed_first_sign_in_then_a_valid_one_announces_direct() {
        let b = KeyPair::generate();
        let e = env(&[&b]).await;
        let via = client(&e, &b, false);
        let p = introduce(&e, &via).await;
        assert!(sign_in(&p, &KeyPair::generate(), e.key.public())
            .await
            .is_err());
        assert_eq!(e.direct.route().route, Route::Platform);
        let est = sign_in(&p, &b, e.key.public()).await.unwrap();
        let _keep = est;
        let mut rx = e.direct.watch_route();
        tokio::time::timeout(
            Duration::from_secs(3),
            rx.wait_for(|r| r.route == Route::Direct),
        )
        .await
        .expect("announced")
        .unwrap();
    }
}
