// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The two ends of a hub relay: what a pair of programs that know each other's keys present at a hub, and the
//! `Dialer` each side uses to reach it. The hub (`link-hub`, `docs/hub.md`) joins a waiting host and a joiner that present the
//! same id and copies their WebSocket messages; the Noise handshake and everything above it run end to end between the two
//! programs exactly as on any other route, so the hub sees only ciphertext.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tokio_tungstenite::WebSocketStream;

use crate::answer::AnswerTable;
use crate::dial::Dialer;
use crate::error::Result;
use crate::keys::{KeyPair, PublicKey};
use crate::session::{Addrs, BoxIo};

/// What the id is derived with: a fixed, neutral label.
const LABEL: &[u8] = b"link/rendezvous-1";

/// The id a pair meets under at a hub: 64 lowercase hex characters, HMAC-SHA256 of a fixed label keyed by the X25519 shared
/// secret of the two static keys. Both sides derive the same one from what they already hold (their own private key and the
/// other's public key), nobody else can, and the hub learns nothing from it but that two programs share a secret.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RendezvousId(String);

impl RendezvousId {
    /// The id of the pair `own` and `other` make; the same from either side. `None` if `other` is not a usable public key.
    pub fn derive(own: &KeyPair, other: &PublicKey) -> Option<RendezvousId> {
        let secret = own.dh(other)?;
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret);
        let tag = ring::hmac::sign(&key, LABEL);
        Some(RendezvousId(
            tag.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        ))
    }

    /// An id as the hub shows it back (64 lowercase hex characters), or `None`.
    pub fn parse(s: &str) -> Option<RendezvousId> {
        (s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| RendezvousId(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RendezvousId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RendezvousId({}..)", &self.0[..8])
    }
}

/// Which end of the pair is dialling.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    /// Waits for the other to arrive (the machine side; `Server::host`).
    Host,
    /// Arrives and starts the handshake (the computer side; a `Client`'s dialer).
    Join,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Host => "host",
            Side::Join => "join",
        }
    }
}

/// Reaches the far end through a hub: `<hub>/relay/<id>/<host|join>` over WebSocket (`wss://`, or `ws://` on loopback in tests).
pub struct RelayDialer {
    url: String,
    answers: &'static dyn AnswerTable,
    last: std::sync::Mutex<Addrs>,
}

impl RelayDialer {
    pub fn new(
        hub: &str,
        id: &RendezvousId,
        side: Side,
        answers: &'static dyn AnswerTable,
    ) -> RelayDialer {
        RelayDialer {
            url: format!(
                "{}/relay/{}/{}",
                hub.trim_end_matches('/'),
                id.0,
                side.as_str()
            ),
            answers,
            last: std::sync::Mutex::default(),
        }
    }
}

impl Dialer for RelayDialer {
    fn dial(
        &self,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WebSocketStream<BoxIo>>> + Send + '_>> {
        Box::pin(async move {
            let (ws, a) = crate::dial::dial_hub(&self.url, timeout, self.answers).await?;
            *self.last.lock().unwrap() = a;
            Ok(ws)
        })
    }

    fn addrs(&self) -> Addrs {
        *self.last.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_derive_the_same_id_and_no_other_pair_does() {
        let (a, b, c) = (
            KeyPair::generate(),
            KeyPair::generate(),
            KeyPair::generate(),
        );
        let ab = RendezvousId::derive(&a, &b.public()).unwrap();
        assert_eq!(ab, RendezvousId::derive(&b, &a.public()).unwrap());
        assert_ne!(ab, RendezvousId::derive(&a, &c.public()).unwrap());
        assert_ne!(ab, RendezvousId::derive(&c, &b.public()).unwrap());
        assert_eq!(RendezvousId::parse(ab.as_str()), Some(ab.clone()));
        assert!(!format!("{ab:?}").contains(ab.as_str()));
    }

    #[test]
    fn a_low_order_public_key_gives_no_id() {
        let a = KeyPair::generate();
        assert!(RendezvousId::derive(&a, &PublicKey([0; 32])).is_none());
    }

    #[test]
    fn only_64_lowercase_hex_characters_parse() {
        assert!(RendezvousId::parse(&"a".repeat(64)).is_some());
        assert!(RendezvousId::parse(&"A".repeat(64)).is_none());
        assert!(RendezvousId::parse(&"a".repeat(63)).is_none());
        assert!(RendezvousId::parse(&format!("{}/", "a".repeat(63))).is_none());
    }
}
