// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The hub's mailbox frames (`docs/mailbox.md` at the pinned commit): one binary WebSocket message `[type u8][body]`, at most
//! 2048 bytes, whole numbers big-endian.

/// The longest frame, type byte included.
pub const MAX: usize = 2048;

/// Why the hub answered `Err` or `Close`.
pub mod reason {
    pub const UNKNOWN: u8 = 1;
    pub const FULL: u8 = 2;
    pub const EXPIRED: u8 = 3;
    pub const CLOSED: u8 = 4;
    pub const MALFORMED: u8 = 5;
    pub const BUSY: u8 = 6;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Open,
    Opened { n: u32, ttl_s: u32 },
    Claim { n: u32 },
    Claimed { ttl_s: u32 },
    Joined,
    Msg(Vec<u8>),
    Close(u8),
    Err(u8),
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Frame::Open => vec![1],
            Frame::Opened { n, ttl_s } => {
                [&[2][..], &n.to_be_bytes(), &ttl_s.to_be_bytes()].concat()
            }
            Frame::Claim { n } => [&[3][..], &n.to_be_bytes()].concat(),
            Frame::Claimed { ttl_s } => [&[4][..], &ttl_s.to_be_bytes()].concat(),
            Frame::Joined => vec![5],
            Frame::Msg(b) => [&[6][..], b].concat(),
            Frame::Close(r) => vec![7, *r],
            Frame::Err(r) => vec![8, *r],
        }
    }

    /// None for anything the protocol does not allow: an unknown type, a body of the wrong size, a frame over 2048 bytes.
    pub fn decode(b: &[u8]) -> Option<Frame> {
        if b.is_empty() || b.len() > MAX {
            return None;
        }
        let u32_at = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
        let exact = |len: usize| (b.len() == len).then_some(());
        Some(match b[0] {
            1 => {
                exact(1)?;
                Frame::Open
            }
            2 => {
                exact(9)?;
                Frame::Opened {
                    n: u32_at(1)?,
                    ttl_s: u32_at(5)?,
                }
            }
            3 => {
                exact(5)?;
                Frame::Claim { n: u32_at(1)? }
            }
            4 => {
                exact(5)?;
                Frame::Claimed { ttl_s: u32_at(1)? }
            }
            5 => {
                exact(1)?;
                Frame::Joined
            }
            6 => Frame::Msg(b[1..].to_vec()),
            7 => {
                exact(2)?;
                Frame::Close(b[1])
            }
            8 => {
                exact(2)?;
                Frame::Err(b[1])
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_round_trips_and_a_bad_one_is_refused() {
        for f in [
            Frame::Open,
            Frame::Opened { n: 7, ttl_s: 600 },
            Frame::Claim { n: 99999 },
            Frame::Claimed { ttl_s: 12 },
            Frame::Joined,
            Frame::Msg(vec![1, 2, 3]),
            Frame::Close(4),
            Frame::Err(6),
        ] {
            assert_eq!(Frame::decode(&f.encode()), Some(f));
        }
        assert_eq!(Frame::decode(&[]), None);
        assert_eq!(Frame::decode(&[9]), None, "unknown type");
        assert_eq!(Frame::decode(&[2, 0, 0]), None, "short body");
        assert_eq!(Frame::decode(&[5, 0]), None, "body where none belongs");
        assert_eq!(Frame::decode(&vec![6; MAX + 1]), None, "too long");
        assert!(Frame::decode(&vec![6; MAX]).is_some());
    }
}
