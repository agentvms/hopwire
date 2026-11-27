// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The part of a run after the two sides have met at the mailbox: both PAKE messages, both confirmations, the commit, the last word
//! (`docs/pairing.md`, sections 3 and 4). It is generic over the `Wire` so a test can put a hostile relay under it.
//!
//! The guarantees are the client's own, whatever the hub does: the peer's MAC is verified before anything is decrypted, nothing is
//! written before it and before the code's deadline, and after a failure nothing is sent but a best-effort `Close`.

use std::time::Instant;

use link_core::PublicKey;
use zeroize::Zeroizing;

use super::code::Code;
use super::crypto::{Keys, Pake, Secret32};
use super::wire::Frame;
use super::{Clock, Kind, PairError, Role, Timeouts, Wire};

/// What a side announces: its Noise static public key (the device key's public half) and the name it goes by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub key: PublicKey,
    pub name: String,
}

/// `ver=1 | key (32) | name_len u8 | name`, zero-padded so the sealed message has one size.
const PLAIN: usize = 128;
const MAC: usize = 32;
const TAG: usize = 16;

fn encode_hello(h: &Hello) -> Vec<u8> {
    let name = h.name.as_bytes();
    let name = &name[..name.len().min(PLAIN - 34)];
    let mut v = vec![1u8];
    v.extend_from_slice(&h.key.0);
    v.push(name.len() as u8);
    v.extend_from_slice(name);
    v.resize(PLAIN, 0);
    v
}

fn decode_hello(b: &[u8]) -> Option<Hello> {
    if b.len() != PLAIN || b[0] != 1 {
        return None;
    }
    let len = b[33] as usize;
    let name = b.get(34..34 + len)?;
    if b[34 + len..].iter().any(|x| *x != 0) {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&b[1..33]);
    Some(Hello {
        key: PublicKey(key),
        name: String::from_utf8(name.to_vec()).ok()?,
    })
}

/// What one run is told.
pub struct Params<'a> {
    pub role: Role,
    /// The mailbox number (it is in the transcript).
    pub n: u32,
    pub code: &'a Code,
    pub me: &'a Hello,
    /// The code's deadline: it caps every step, the commit included.
    pub deadline: Instant,
    pub clock: &'a Clock,
    pub timeouts: &'a Timeouts,
}

/// A run that paired.
pub struct Done<T> {
    pub peer: Hello,
    /// What `commit` returned.
    pub stored: T,
    /// The peer's last word arrived: it finished too.
    pub peer_finished: bool,
}

/// Run the exchange. `commit` is the only thing that writes anything: it is called once, after the peer's MAC verified, its data
/// opened and checked, and the deadline not passed; its error ends the run.
pub async fn exchange<W: Wire, T>(
    wire: &mut W,
    p: Params<'_>,
    commit: impl FnOnce(&Hello, &Secret32) -> Result<T, PairError>,
) -> Result<Done<T>, PairError> {
    inner(wire, &p, commit).await
}

async fn inner<W: Wire, T>(
    wire: &mut W,
    p: &Params<'_>,
    commit: impl FnOnce(&Hello, &Secret32) -> Result<T, PairError>,
) -> Result<Done<T>, PairError> {
    let run_end = (p.clock.now() + p.timeouts.run).min(p.deadline);
    let step = |p: &Params| (p.clock.now() + p.timeouts.step).min(run_end);

    let pake = Pake::start(p.role, &p.code.canonical());
    let mine = pake.msg.clone();
    send_msg(wire, &mine, step(p), p).await?;
    let theirs = next_msg(wire, step(p), p).await?;
    if theirs.len() != 33 {
        return Err(PairError::new(
            Kind::Protocol,
            "the other computer sent something unexpected",
        ));
    }
    let Some(k) = pake.finish(&theirs) else {
        return Err(PairError::new(Kind::Mismatch, MISMATCH));
    };
    let (ma, mb) = match p.role {
        Role::Opener => (&mine, &theirs),
        Role::Claimer => (&theirs, &mine),
    };
    let mut keys = Keys::derive(&k, p.n, ma, mb);
    drop(k);

    // Confirmation and data, one message each way: the MAC proves the sender holds K, the sealed part carries who it is.
    let sealed = keys
        .seal(p.role, &encode_hello(p.me))
        .ok_or_else(|| PairError::new(Kind::Local, "internal error: data key used twice"))?;
    send_msg(wire, &[keys.mac(p.role), sealed].concat(), step(p), p).await?;
    let peer_cd = next_msg(wire, step(p), p).await?;
    if peer_cd.len() != MAC + PLAIN + TAG {
        return Err(PairError::new(
            Kind::Protocol,
            "the other computer sent something unexpected",
        ));
    }
    let (tag, sealed) = peer_cd.split_at(MAC);
    // Nothing is decrypted, validated or kept before this passes.
    if !keys.verify_mac(p.role.other(), tag) {
        return Err(PairError::new(Kind::Mismatch, MISMATCH));
    }
    let plain: Zeroizing<Vec<u8>> = keys
        .open(p.role.other(), sealed)
        .ok_or_else(|| PairError::new(Kind::Mismatch, MISMATCH))?;
    let peer = decode_hello(&plain).ok_or_else(|| {
        PairError::new(
            Kind::Protocol,
            "the other computer sent something this version cannot use",
        )
    })?;

    // The commit point.
    if p.clock.now() >= p.deadline {
        return Err(PairError::new(
            Kind::Expired,
            "the code expired before pairing finished; nothing was saved",
        ));
    }
    let stored = commit(&peer, &keys.pair_secret())?;

    // After this nothing is undone: a missing last word is a warning, no more.
    let _ =
        tokio::time::timeout(p.timeouts.courtesy, wire.send(Frame::Msg(vec![1]).encode())).await;
    let end = p.clock.now() + p.timeouts.courtesy;
    let peer_finished = matches!(next_msg(wire, end, p).await, Ok(m) if m == [1]);
    Ok(Done {
        peer,
        stored,
        peer_finished,
    })
}

const MISMATCH: &str = "pairing failed: the code did not match, or someone else tried first. Nothing was saved. Start again for a new code.";

async fn send_msg<W: Wire>(
    wire: &mut W,
    body: &[u8],
    end: Instant,
    p: &Params<'_>,
) -> Result<(), PairError> {
    let left = end.saturating_duration_since(p.clock.now());
    match tokio::time::timeout(left, wire.send(Frame::Msg(body.to_vec()).encode())).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(PairError::new(
            Kind::Closed,
            "the connection to the hub dropped",
        )),
        Err(_) => Err(stalled(p)),
    }
}

/// The next `Msg`, in order, from the one reader. Any other frame ends the attempt.
async fn next_msg<W: Wire>(
    wire: &mut W,
    end: Instant,
    p: &Params<'_>,
) -> Result<Vec<u8>, PairError> {
    let left = end.saturating_duration_since(p.clock.now());
    if left.is_zero() {
        return Err(stalled(p));
    }
    match tokio::time::timeout(left, wire.recv()).await {
        Err(_) => Err(stalled(p)),
        Ok(None) => Err(PairError::new(
            Kind::Closed,
            "the connection to the hub dropped",
        )),
        Ok(Some(b)) => match Frame::decode(&b) {
            Some(Frame::Msg(m)) => Ok(m),
            Some(Frame::Close(r)) => Err(PairError::from_close(r)),
            Some(Frame::Err(r)) => Err(PairError::from_err(r)),
            _ => Err(PairError::not_a_hub()),
        },
    }
}

fn stalled(p: &Params<'_>) -> PairError {
    if p.clock.now() >= p.deadline {
        PairError::new(Kind::Expired, "the code expired; nothing was saved")
    } else {
        PairError::new(
            Kind::Timeout,
            "no answer from the hub or the other computer in time; nothing was saved",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_announcement_has_one_size_and_round_trips() {
        let h = Hello {
            key: PublicKey([7; 32]),
            name: "laptop-2".into(),
        };
        let b = encode_hello(&h);
        assert_eq!(b.len(), PLAIN);
        assert_eq!(decode_hello(&b), Some(h));
        let mut bad = b.clone();
        bad[0] = 2;
        assert_eq!(decode_hello(&bad), None, "unknown version");
        let mut bad = b.clone();
        bad[PLAIN - 1] = 1;
        assert_eq!(decode_hello(&bad), None, "padding must be zero");
        let mut bad = b;
        bad[33] = 200;
        assert_eq!(decode_hello(&bad), None, "a name longer than the message");
    }
}
