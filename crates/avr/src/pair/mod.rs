// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Pairing two computers with a short code (`docs/pairing.md`, step 3). `open` is the computer that shows the code, `claim` the one
//! that types it. Both meet at a hub mailbox (`docs/mailbox.md`), run SPAKE2 with the code as the password, confirm each other's key
//! and only then write each other into their peer list (`peers`). The hub is not trusted: it relays opaque bytes.
//!
//! Nothing here listens: it dials out to the hub and nowhere else. Every wait has a deadline (`Timeouts`), clamped by the code's
//! own 10 minutes (`Clock` is injectable so a test needs no real waiting).

pub mod cli;
pub mod code;
mod crypto;
pub mod exchange;
mod hub;
mod run;
mod spent;
pub mod wire;

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use link_core::{KeyPair, PublicKey};

pub use exchange::{exchange, Hello, Params};

/// Write the peer into the peer list and the pair secret beside it (`peers::add_gated`), as the commit of a run. `still_valid` is
/// asked under the storage lock, right before the list is written, so a wait for the lock cannot carry the commit past the deadline.
fn peers_store(
    dir: &Path,
    own: &PublicKey,
    peer: &Hello,
    secret: &crypto::Secret32,
    still_valid: impl FnOnce() -> bool,
) -> Result<crate::peers::Stored, PairError> {
    let expired = std::cell::Cell::new(false);
    crate::peers::add_gated(dir, own, &peer.key, &peer.name, &secret.0, || {
        if still_valid() {
            Ok(())
        } else {
            expired.set(true);
            Err("the code expired before pairing finished; nothing was saved".into())
        }
    })
    .map_err(|e| {
        let kind = if expired.get() {
            Kind::Expired
        } else {
            Kind::Local
        };
        PairError::new(kind, e)
    })
}
pub use run::{claim_with, open_with};

/// How long a code lives, counted by the opener from its own `Open`; also the most the claimer waits.
pub const CODE_LIFE: Duration = Duration::from_secs(600);

/// Which side of the mailbox. Fixed by the hub: the opener shows the code, the claimer types it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Opener,
    Claimer,
}

impl Role {
    /// The byte that goes into every MAC and AAD for a message this role sends.
    pub fn byte(self) -> u8 {
        match self {
            Role::Opener => 0x41,
            Role::Claimer => 0x42,
        }
    }

    pub fn other(self) -> Role {
        match self {
            Role::Opener => Role::Claimer,
            Role::Claimer => Role::Opener,
        }
    }
}

/// The longest each wait may take (`docs/pairing.md`, section 4). Tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// Opening the WebSocket.
    pub connect: Duration,
    /// `Opened` after `Open`, `Claimed` after `Claim`.
    pub reply: Duration,
    /// Each step after the two sides have met, counted from the previous one.
    pub step: Duration,
    /// The whole run after the two sides have met.
    pub run: Duration,
    /// The courtesy wait for the other side's `done`.
    pub courtesy: Duration,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            connect: Duration::from_secs(10),
            reply: Duration::from_secs(10),
            step: Duration::from_secs(15),
            run: Duration::from_secs(60),
            courtesy: Duration::from_secs(3),
        }
    }
}

/// The time a pairing run measures its deadlines against: the real clock plus a skew a test can add to. A run never reads
/// time any other way, so a test makes a code "ten minutes old" without waiting.
#[derive(Debug, Clone, Default)]
pub struct Clock {
    skew_ms: Arc<AtomicU64>,
}

impl Clock {
    pub fn new() -> Clock {
        Clock::default()
    }

    /// Move this clock (and every clone of it) forward.
    pub fn advance(&self, by: Duration) {
        self.skew_ms
            .fetch_add(by.as_millis() as u64, Ordering::SeqCst);
    }

    pub fn now(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.skew_ms.load(Ordering::SeqCst))
    }

    /// Seconds since the epoch, moved by the same skew.
    pub fn unix(&self) -> u64 {
        let real = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        real + self.skew_ms.load(Ordering::SeqCst) / 1000
    }
}

/// What a run is given besides the keys.
#[derive(Debug, Clone)]
pub struct Options {
    /// `wss://hub/v1/pair`-style address of the hub (`ws://` only to a loopback address).
    pub hub: String,
    /// The name this computer announces (cleaned before it is sent).
    pub name: String,
    pub timeouts: Timeouts,
    pub clock: Clock,
}

impl Options {
    pub fn new(hub: impl Into<String>, name: impl Into<String>) -> Options {
        Options {
            hub: hub.into(),
            name: name.into(),
            timeouts: Timeouts::default(),
            clock: Clock::new(),
        }
    }
}

/// How a run ended when it did not pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The typed code is not a code.
    BadCode,
    /// This computer already used that code.
    Spent,
    /// The hub has no such mailbox.
    Unknown,
    Full,
    Busy,
    /// The code is older than ten minutes.
    Expired,
    /// The thing on the other end did not speak the mailbox protocol.
    NotAHub,
    /// A wait ran out.
    Timeout,
    /// The other side or the hub closed the mailbox.
    Closed,
    /// The confirmation did not match: the code was wrong, or someone else got there first.
    Mismatch,
    /// The other computer sent something this version cannot use.
    Protocol,
    /// The hub could not be reached.
    Connect,
    /// A file could not be written, or the hub address is not allowed.
    Local,
}

/// A run that did not pair. Nothing was saved unless the message says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairError {
    pub kind: Kind,
    pub message: String,
}

impl PairError {
    pub fn new(kind: Kind, message: impl Into<String>) -> PairError {
        PairError {
            kind,
            message: message.into(),
        }
    }

    /// The hub's `Err{reason}`.
    pub fn from_err(reason: u8) -> PairError {
        use wire::reason::*;
        match reason {
            UNKNOWN => PairError::new(
                Kind::Unknown,
                "no such code (it expired, was used, or was mistyped)",
            ),
            FULL => PairError::new(
                Kind::Full,
                "that code is in use by someone else, or the hub is full; start again",
            ),
            BUSY => PairError::new(Kind::Busy, "the hub is busy; try again later"),
            EXPIRED => PairError::new(Kind::Expired, "the code expired"),
            CLOSED => PairError::from_close(CLOSED),
            _ => PairError::not_a_hub(),
        }
    }

    /// The hub's `Close{reason}` before the commit point.
    pub fn from_close(reason: u8) -> PairError {
        match reason {
            wire::reason::EXPIRED => PairError::new(Kind::Expired, "the code expired"),
            _ => PairError::new(
                Kind::Closed,
                "the other computer closed the mailbox before pairing finished",
            ),
        }
    }

    pub fn not_a_hub() -> PairError {
        PairError::new(Kind::NotAHub, "that is not a mailbox hub")
    }
}

impl std::fmt::Display for PairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PairError {}

/// One side's connection to its mailbox, one frame at a time. The WebSocket to a hub is one; a test's relay is another.
pub trait Wire: Send {
    fn send(&mut self, frame: Vec<u8>) -> impl Future<Output = Result<(), String>> + Send;
    /// The next frame; None once the connection is over.
    fn recv(&mut self) -> impl Future<Output = Option<Vec<u8>>> + Send;
}

/// What pairing saved.
#[derive(Debug, Clone)]
pub struct Paired {
    /// The name the peer is listed under here (the one it announced, cleaned, and made unique).
    pub name: String,
    pub key: PublicKey,
    pub fingerprint: String,
    /// Things to tell the person that do not undo the pairing.
    pub notes: Vec<String>,
}

/// Computer A: ask the hub for a mailbox, `show` the code, wait for the other computer, pair.
pub async fn open(
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    show: impl FnMut(&str) + Send,
) -> Result<Paired, PairError> {
    let wire = hub::connect(opts).await?;
    open_with(wire, dir, key, opts, show).await
}

/// Computer B: type the code. A code this computer already used, or that does not parse, is refused before the hub is contacted.
pub async fn claim(
    dir: &Path,
    key: &KeyPair,
    opts: &Options,
    typed: &str,
) -> Result<Paired, PairError> {
    let code = code::Code::parse(typed).map_err(|e| PairError::new(Kind::BadCode, e))?;
    spent::check(dir, &code, &opts.clock)?;
    let wire = hub::connect(opts).await?;
    claim_with(wire, dir, key, opts, code).await
}
