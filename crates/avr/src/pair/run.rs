// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The two ends of a run over a `Wire` already connected to the hub: the opener's and the claimer's part before the exchange
//! (`docs/pairing.md`, section 4), then the exchange, then the files.

use std::path::Path;
use std::time::Instant;

use link_core::KeyPair;

use super::code::Code;
use super::exchange::{exchange, Hello, Params};
use super::wire::Frame;
use super::{peers_store, spent, Kind, Options, PairError, Paired, Role, Wire, CODE_LIFE};

fn me(key: &KeyPair, opts: &Options) -> Hello {
    Hello {
        key: key.public(),
        name: crate::store::tidy_name(&opts.name),
    }
}

/// One frame to the hub within the reply deadline.
async fn put<W: Wire>(wire: &mut W, f: Frame, opts: &Options) -> Result<(), PairError> {
    match tokio::time::timeout(opts.timeouts.reply, wire.send(f.encode())).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(PairError::new(
            Kind::Closed,
            "the connection to the hub dropped",
        )),
        Err(_) => Err(PairError::new(
            Kind::Timeout,
            "the hub did not answer in time",
        )),
    }
}

/// The next frame, decoded, by `end`. A hub that stalls ends the attempt there.
async fn get<W: Wire>(
    wire: &mut W,
    end: Instant,
    deadline: Instant,
    opts: &Options,
) -> Result<Frame, PairError> {
    let left = end.saturating_duration_since(opts.clock.now());
    let stalled = || {
        if opts.clock.now() >= deadline {
            PairError::new(Kind::Expired, "the code expired")
        } else {
            PairError::new(Kind::Timeout, "the hub did not answer in time")
        }
    };
    if left.is_zero() {
        return Err(stalled());
    }
    match tokio::time::timeout(left, wire.recv()).await {
        Err(_) => Err(stalled()),
        Ok(None) => Err(PairError::new(
            Kind::Closed,
            "the connection to the hub dropped",
        )),
        Ok(Some(b)) => Frame::decode(&b).ok_or_else(PairError::not_a_hub),
    }
}

/// The one `Close` a run sends when it ends, well or not, and nothing after it. Best effort, with a deadline.
async fn goodbye<W: Wire>(wire: &mut W) {
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        wire.send(Frame::Close(0).encode()),
    )
    .await;
}

/// Computer A over a connected `wire`: `Open`, show the code, wait for `Joined`, then the exchange.
pub async fn open_with<W: Wire>(
    mut wire: W,
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    mut show: impl FnMut(&str) + Send,
) -> Result<Paired, PairError> {
    let r = open_inner(&mut wire, dir, key, opts, &mut show).await;
    goodbye(&mut wire).await;
    r
}

async fn open_inner<W: Wire>(
    wire: &mut W,
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    show: &mut (impl FnMut(&str) + Send),
) -> Result<Paired, PairError> {
    put(wire, Frame::Open, opts).await?;
    // The code lives ten minutes from our own Open, whatever ttl the hub reports.
    let t_open = opts.clock.now();
    let deadline = t_open + CODE_LIFE;
    let n = match get(wire, t_open + opts.timeouts.reply, deadline, opts).await? {
        Frame::Opened { n, .. } => n,
        Frame::Err(r) => return Err(PairError::from_err(r)),
        _ => return Err(PairError::not_a_hub()),
    };
    let code = Code::generate(n);
    show(&code.canonical());
    match get(wire, deadline, deadline, opts).await? {
        Frame::Joined => {}
        Frame::Err(r) => return Err(PairError::from_err(r)),
        Frame::Close(r) => return Err(PairError::from_close(r)),
        _ => return Err(PairError::not_a_hub()),
    }
    finish(wire, Role::Opener, n, &code, dir, key, opts, deadline).await
}

/// Computer B over a connected `wire`: `Claim`, then the exchange. The code is marked used before the first message that
/// depends on it is sent.
pub async fn claim_with<W: Wire>(
    mut wire: W,
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    code: Code,
) -> Result<Paired, PairError> {
    let r = claim_inner(&mut wire, dir, key, opts, &code).await;
    goodbye(&mut wire).await;
    r
}

async fn claim_inner<W: Wire>(
    wire: &mut W,
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    code: &Code,
) -> Result<Paired, PairError> {
    put(wire, Frame::Claim { n: code.n }, opts).await?;
    let t_claim = opts.clock.now();
    let ttl = match get(
        wire,
        t_claim + opts.timeouts.reply,
        t_claim + CODE_LIFE,
        opts,
    )
    .await?
    {
        Frame::Claimed { ttl_s } => ttl_s,
        Frame::Err(r) => return Err(PairError::from_err(r)),
        _ => return Err(PairError::not_a_hub()),
    };
    // The hub's ttl is unauthenticated: it only bounds how long this side waits, never more than the code's life.
    let deadline = t_claim + std::time::Duration::from_secs(u64::from(ttl)).min(CODE_LIFE);
    // check and mark in one step under the lock: two runs with this code cannot both send a first message
    spent::reserve(dir, code, &opts.clock)?;
    finish(wire, Role::Claimer, code.n, code, dir, key, opts, deadline).await
}

#[allow(clippy::too_many_arguments)]
async fn finish<W: Wire>(
    wire: &mut W,
    role: Role,
    n: u32,
    code: &Code,
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    deadline: Instant,
) -> Result<Paired, PairError> {
    let mine = me(key, opts);
    let own = key.public();
    let done = exchange(
        wire,
        Params {
            role,
            n,
            code,
            me: &mine,
            deadline,
            clock: &opts.clock,
            timeouts: &opts.timeouts,
        },
        |peer, secret| peers_store(dir, &own, peer, secret, || opts.clock.now() < deadline),
    )
    .await?;
    let stored = done.stored;
    let mut notes = stored.notes;
    if !done.peer_finished {
        notes.push(format!(
            "{} did not confirm that it finished; check its peer list, or run unpair",
            stored.name
        ));
    }
    Ok(Paired {
        fingerprint: done.peer.key.fingerprint(),
        key: done.peer.key,
        name: stored.name,
        notes,
    })
}
