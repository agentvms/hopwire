// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Computer side of the direct route: while the platform route is up, keep trying to bring up a
//! direct one, and say which route new streams take. Retries back off while on the platform route.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{join_all, select_ok};
use rand::RngExt;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::protocol::Role as WsRole;

use super::diagnose::{diagnose, Evidence, Mapping, Outcome, Side, Stun, Why};
use super::pin;
use super::sock::Gate;
use super::{
    binding, client_config, endpoint, gather, kind_of, pair_of, parse_fp, parse_token, random,
    start_probes, ws_over, DirectConfig, RouteInfo, Sig, CHANNEL,
};
use crate::client::LinkState;
use crate::error::Error;
use crate::keys::{KeyPair, PublicKey};
use crate::msg::MsgStream;
use crate::noise;
use crate::registry::Registry;
use crate::session::{spawn, Addrs, Params, Role, Route, Session};
use crate::set::SessionSet;

const SIGNAL_WAIT: Duration = Duration::from_secs(5);

enum Failed {
    /// The peer does not know the `direct` channel (an older version).
    NoDirect,
    /// The attempt ended and we know why, in words.
    Why(Why),
    Other(Error),
}

impl From<Error> for Failed {
    fn from(e: Error) -> Failed {
        Failed::Other(e)
    }
}

pub(crate) struct Run {
    pub cfg: DirectConfig,
    pub key: KeyPair,
    pub machine_key: Option<PublicKey>,
    pub registry: Arc<Registry>,
    pub set: SessionSet,
    pub state: watch::Receiver<LinkState>,
    pub info: watch::Sender<RouteInfo>,
}

pub(crate) async fn run_client(r: Run) {
    let mut backoff = r.cfg.retry_min;
    let mut state = r.state.clone();
    loop {
        if state.wait_for(|s| *s == LinkState::Online).await.is_err() {
            return;
        }
        let platform = r
            .set
            .sessions()
            .into_iter()
            .find(|s| s.route() == Route::Platform);
        let Some(platform) = platform else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        let wait = match attempt(&r, &platform).await {
            Ok((conn, route)) => {
                backoff = r.cfg.retry_min;
                let _ = r.info.send(route);
                conn.closed().await;
                let _ = r.info.send(RouteInfo::platform());
                r.cfg.retry_min
            }
            Err(Failed::NoDirect) => {
                let none = Vec::new();
                note(
                    &r,
                    diagnose(&Evidence {
                        side: Side::Computer,
                        own: &none,
                        peer: &none,
                        stun: Stun::NotSet,
                        probes_seen: 0,
                        mapping: Mapping::Unknown,
                        outcome: Outcome::NoDirect,
                    }),
                );
                r.cfg.no_direct_retry
            }
            Err(f) => {
                let why = match f {
                    Failed::Why(w) => w,
                    Failed::Other(e) => Why::failed(e.to_string()),
                    Failed::NoDirect => unreachable!(),
                };
                tracing::debug!("direct attempt did not come up: {}", why.text());
                note(&r, why);
                let w = backoff;
                backoff = (backoff * 2).min(r.cfg.retry_max);
                w.mul_f64(rand::rng().random_range(0.75..1.0))
            }
        };
        tokio::time::sleep(wait).await;
    }
}

/// Say why direct is not up, once per distinct reason.
fn note(r: &Run, why: Why) {
    let new = RouteInfo::platform_why(why);
    r.info.send_if_modified(|cur| {
        let same = *cur == new;
        if !same {
            *cur = new;
        }
        !same
    });
}

async fn attempt(
    r: &Run,
    platform: &Session,
) -> std::result::Result<(quinn::Connection, RouteInfo), Failed> {
    let sig = platform.open(CHANNEL, true).await?;
    let mut m = MsgStream::new(sig);
    let local = gather(&r.cfg).await?;
    let offer = Sig::Offer {
        attempt: u64::from_be_bytes(random()),
        cert: pin::hex(&local.cert.fingerprint),
        token: pin::hex(&local.token),
        cands: local.cands.clone(),
    };
    // A peer without the `direct` channel refuses the Open, which shows as a closed stream on the first send.
    match m
        .send(&serde_json::to_vec(&offer).map_err(|_| Error::Closed)?)
        .await
    {
        Ok(()) => {}
        Err(Error::Closed) if !platform.is_closed() => return Err(Failed::NoDirect),
        Err(e) => return Err(e.into()),
    }
    let stun = if r.cfg.stun.is_none() {
        Stun::NotSet
    } else if local.cands.iter().any(|c| c.kind == "srflx") {
        Stun::Answered
    } else {
        Stun::NoAnswer
    };
    let because = |peer: &[super::Cand], probes_seen: u64, outcome: Outcome| {
        Failed::Why(diagnose(&Evidence {
            side: Side::Computer,
            own: &local.cands,
            peer,
            stun,
            probes_seen,
            mapping: local.mapping,
            outcome,
        }))
    };
    let raw = match tokio::time::timeout(SIGNAL_WAIT, m.recv()).await {
        Err(_) => return Err(because(&[], 0, Outcome::NoAnswer)),
        Ok(None) => return Err(Failed::NoDirect),
        Ok(Some(b)) => b,
    };
    let (peer_fp, peer_token, peer_cands) = match serde_json::from_slice::<Sig>(&raw) {
        Ok(Sig::Answer {
            cert, token, cands, ..
        }) => match (parse_fp(&cert), parse_token(&token)) {
            (Some(f), Some(t)) => (f, t, cands),
            _ => {
                return Err(because(
                    &[],
                    0,
                    Outcome::Failed("the machine sent a bad answer".into()),
                ))
            }
        },
        Ok(Sig::No { reason }) => return Err(because(&[], 0, Outcome::Declined(reason))),
        _ => {
            return Err(because(
                &[],
                0,
                Outcome::Failed("the machine sent a bad answer".into()),
            ))
        }
    };
    let gate = Gate::new(
        peer_cands.iter().map(|c| c.addr),
        local.token,
        r.cfg.block.clone(),
    );
    let ep = endpoint(&local, gate.clone(), None)?;
    let probes = start_probes(
        &local.std_sock,
        peer_token,
        peer_cands.iter().map(|c| c.addr).collect(),
        r.cfg.block.clone(),
    )?;
    let ccfg = client_config(&local.cert, peer_fp, r.cfg.liveness)?;
    let tries: Vec<_> = peer_cands
        .iter()
        .filter_map(|c| ep.connect_with(ccfg.clone(), c.addr, pin::SERVER_NAME).ok())
        .map(Box::pin)
        .collect();
    if tries.is_empty() {
        return Err(Error::Connect("no usable candidate".into()).into());
    }
    let conn = match tokio::time::timeout(r.cfg.attempt_timeout, select_ok(tries)).await {
        Ok(Ok((c, _))) => c,
        Ok(Err(quinn::ConnectionError::TimedOut)) | Err(_) => {
            let seen = gate.learned.load(std::sync::atomic::Ordering::Relaxed);
            return Err(because(&peer_cands, seen, Outcome::TimedOut));
        }
        Ok(Err(e)) => {
            let seen = gate.learned.load(std::sync::atomic::Ordering::Relaxed);
            return Err(because(&peer_cands, seen, Outcome::Failed(e.to_string())));
        }
    };
    probes.stop();
    let kind = kind_of(&peer_cands, conn.remote_address());
    let (ours, theirs) = pair_of(&conn, &local, &kind);
    let extra = binding(&local.cert.fingerprint, &peer_fp);

    let live = Arc::new(AtomicUsize::new(0));
    let opened = join_all((0..r.cfg.pool.max(1)).map(|_| {
        let (conn, key, mk, extra) = (conn.clone(), r.key.clone(), r.machine_key, extra.clone());
        async move {
            let (send, recv) = conn
                .open_bi()
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            let mut ws = ws_over(recv, send, WsRole::Client).await;
            let est = noise::initiate_bound(&mut ws, &key, mk, &extra).await?;
            Ok::<_, Error>((ws, est))
        }
    }))
    .await;
    let mut first_err = None;
    for res in opened {
        match res {
            Ok((ws, est)) => {
                let session = spawn(
                    ws,
                    Params {
                        transport: est.transport,
                        role: Role::Initiator,
                        route: Route::Direct,
                        remote: est.remote,
                        registry: r.registry.clone(),
                        liveness: r.cfg.liveness,
                        keep: None,
                        on_close: None,
                        addrs: Addrs {
                            local: ours,
                            remote: Some(theirs),
                        },
                    },
                );
                live.fetch_add(1, Ordering::SeqCst);
                r.set.add(session.clone());
                r.registry.run_hooks(&session);
                let (live, conn) = (live.clone(), conn.clone());
                tokio::spawn(async move {
                    session.closed().await;
                    if live.fetch_sub(1, Ordering::SeqCst) == 1 {
                        conn.close(0u8.into(), b"done");
                    }
                });
            }
            Err(e) => first_err = first_err.or(Some(e)),
        }
    }
    if live.load(Ordering::SeqCst) == 0 {
        conn.close(2u8.into(), b"no session");
        return Err(first_err.unwrap_or(Error::Closed).into());
    }
    // Keep the endpoint alive as long as the connection.
    let held = conn.clone();
    tokio::spawn(async move {
        held.closed().await;
        ep.close(0u8.into(), b"");
        let _ = tokio::time::timeout(Duration::from_secs(1), ep.wait_idle()).await;
    });
    drop(m);
    Ok((conn, RouteInfo::direct(kind, ours, Some(theirs))))
}
