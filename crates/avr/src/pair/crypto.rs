// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The key schedule and the sealed exchange (`docs/pairing.md`, section 3). Pure functions over `ring` and `spake2`; nothing here
//! touches a file or a socket. Every secret lives in a type that zeroes itself and never prints.

use ring::{aead, hkdf, hmac};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use zeroize::{Zeroize, Zeroizing};

use super::Role;

const LABEL: &[u8] = b"link-pair/1 ";

/// 32 secret bytes. Zeroed on drop; `Debug` shows nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret32(pub [u8; 32]);

impl Drop for Secret32 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for Secret32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret32(<redacted>)")
    }
}

/// One side's half of the SPAKE2 exchange.
pub struct Pake {
    state: Spake2<Ed25519Group>,
    /// Our message (33 bytes), to send.
    pub msg: Vec<u8>,
}

impl Pake {
    /// The password is the canonical code; the identities are fixed by role (the mailbox already assigns the roles).
    pub fn start(role: Role, code: &str) -> Pake {
        let pw = Password::new(code.as_bytes());
        let a = Identity::new(b"link-pair/1 opener");
        let b = Identity::new(b"link-pair/1 claimer");
        let (state, msg) = match role {
            Role::Opener => Spake2::<Ed25519Group>::start_a(&pw, &a, &b),
            Role::Claimer => Spake2::<Ed25519Group>::start_b(&pw, &a, &b),
        };
        Pake { state, msg }
    }

    /// The shared key from the peer's message; None for a message of the wrong shape or our own echoed back.
    pub fn finish(self, peer: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if peer.len() != 33 || peer == self.msg.as_slice() {
            return None;
        }
        self.state.finish(peer).ok().map(Zeroizing::new)
    }
}

/// The keys of one run, bound to the mailbox number and both PAKE messages.
pub struct Keys {
    t: [u8; 32],
    confirm_a: Secret32,
    confirm_b: Secret32,
    data_a: Option<Secret32>,
    data_b: Option<Secret32>,
    pair_secret: Secret32,
}

struct Len32;
impl hkdf::KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

impl Keys {
    pub fn derive(k: &[u8], n: u32, msg_a: &[u8], msg_b: &[u8]) -> Keys {
        let mut h = ring::digest::Context::new(&ring::digest::SHA256);
        h.update(b"link-pair/1 transcript");
        h.update(&n.to_be_bytes());
        h.update(msg_a);
        h.update(msg_b);
        let mut t = [0u8; 32];
        t.copy_from_slice(h.finish().as_ref());
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(k);
        let one = |label: &[u8]| {
            let mut out = [0u8; 32];
            prk.expand(&[LABEL, label, &t], Len32)
                .expect("32 bytes is a valid HKDF length")
                .fill(&mut out)
                .expect("length matches");
            Secret32(out)
        };
        Keys {
            confirm_a: one(b"confirm-a"),
            confirm_b: one(b"confirm-b"),
            data_a: Some(one(b"data-a")),
            data_b: Some(one(b"data-b")),
            pair_secret: one(b"pair-secret"),
            t,
        }
    }

    /// The 32 bytes both sides derive and never send.
    pub fn pair_secret(&self) -> Secret32 {
        self.pair_secret.clone()
    }

    fn mac_input(&self, role: Role) -> Vec<u8> {
        [b"link-pair/1 confirm".as_slice(), &[role.byte()], &self.t].concat()
    }

    fn confirm_key(&self, role: Role) -> hmac::Key {
        let s = match role {
            Role::Opener => &self.confirm_a,
            Role::Claimer => &self.confirm_b,
        };
        hmac::Key::new(hmac::HMAC_SHA256, &s.0)
    }

    /// The confirmation MAC a side of `role` sends.
    pub fn mac(&self, role: Role) -> Vec<u8> {
        hmac::sign(&self.confirm_key(role), &self.mac_input(role))
            .as_ref()
            .to_vec()
    }

    /// Constant time. Nothing is decrypted before this is true.
    pub fn verify_mac(&self, role: Role, tag: &[u8]) -> bool {
        hmac::verify(&self.confirm_key(role), &self.mac_input(role), tag).is_ok()
    }

    fn aad(&self, role: Role) -> Vec<u8> {
        [b"link-pair/1 data".as_slice(), &[role.byte()], &self.t].concat()
    }

    fn data_key(&mut self, role: Role) -> Option<aead::LessSafeKey> {
        let slot = match role {
            Role::Opener => &mut self.data_a,
            Role::Claimer => &mut self.data_b,
        };
        let s = slot.take()?; // each data key seals one message, or opens one, and is gone
        let k = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &s.0).ok()?;
        Some(aead::LessSafeKey::new(k))
    }

    /// Seal what a side of `role` sends. The key is used up: a second call gives None.
    pub fn seal(&mut self, role: Role, plain: &[u8]) -> Option<Vec<u8>> {
        let aad = self.aad(role);
        let key = self.data_key(role)?;
        let mut buf = plain.to_vec();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key([0; 12]),
            aead::Aad::from(aad),
            &mut buf,
        )
        .ok()?;
        Some(buf)
    }

    /// Open what the side of `role` sent. Call only after `verify_mac`. The key is used up.
    pub fn open(&mut self, role: Role, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let aad = self.aad(role);
        let key = self.data_key(role)?;
        let mut buf = sealed.to_vec();
        let n = key
            .open_in_place(
                aead::Nonce::assume_unique_for_key([0; 12]),
                aead::Aad::from(aad),
                &mut buf,
            )
            .ok()?
            .len();
        buf.truncate(n);
        Some(Zeroizing::new(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(code_a: &str, code_b: &str) -> Option<(Keys, Keys)> {
        let (pa, pb) = (
            Pake::start(Role::Opener, code_a),
            Pake::start(Role::Claimer, code_b),
        );
        let (ma, mb) = (pa.msg.clone(), pb.msg.clone());
        let ka = pa.finish(&mb)?;
        let kb = pb.finish(&ma)?;
        Some((
            Keys::derive(&ka, 7, &ma, &mb),
            Keys::derive(&kb, 7, &ma, &mb),
        ))
    }

    #[test]
    fn the_same_code_gives_the_same_keys_and_a_sealed_message_opens_once() {
        let (mut a, mut b) = run("7-violet-anchor", "7-violet-anchor").unwrap();
        assert_eq!(a.pair_secret(), b.pair_secret());
        assert!(b.verify_mac(Role::Opener, &a.mac(Role::Opener)));
        assert!(a.verify_mac(Role::Claimer, &b.mac(Role::Claimer)));
        assert!(
            !a.verify_mac(Role::Opener, &b.mac(Role::Claimer)),
            "the role is in the MAC"
        );
        let sealed = a.seal(Role::Opener, b"hello").unwrap();
        assert!(
            a.seal(Role::Opener, b"again").is_none(),
            "one key seals one message"
        );
        assert_eq!(&**b.open(Role::Opener, &sealed).unwrap(), b"hello");
        assert!(b.open(Role::Opener, &sealed).is_none(), "and opens one");
    }

    #[test]
    fn a_wrong_code_gives_unrelated_keys_and_no_mac_passes() {
        let (a, b) = run("7-violet-anchor", "7-violet-arrow").unwrap();
        assert_ne!(a.pair_secret(), b.pair_secret());
        assert!(!b.verify_mac(Role::Opener, &a.mac(Role::Opener)));
        assert!(!a.verify_mac(Role::Claimer, &b.mac(Role::Claimer)));
    }

    #[test]
    fn our_own_message_echoed_back_is_refused() {
        let p = Pake::start(Role::Opener, "7-violet-anchor");
        let own = p.msg.clone();
        assert!(p.finish(&own).is_none());
        assert!(Pake::start(Role::Opener, "x").finish(&[0; 5]).is_none());
    }

    #[test]
    fn secrets_do_not_print() {
        assert_eq!(format!("{:?}", Secret32([9; 32])), "Secret32(<redacted>)");
    }
}
