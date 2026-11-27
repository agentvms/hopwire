// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Binary frames. Every frame is one WebSocket message after Noise encryption:
//! `[type u8][stream u32 BE][body]`. No JSON on the wire.

use bytes::{BufMut, Bytes, BytesMut};

/// Largest data body in one frame. A control frame waits behind at most one of these.
pub const MAX_CHUNK: usize = 32 * 1024;

const T_OPEN: u8 = 1;
const T_DATA: u8 = 2;
const T_CREDIT: u8 = 3;
const T_CLOSE: u8 = 4;
const T_PING: u8 = 5;
const T_PONG: u8 = 6;
const T_GOING_AWAY: u8 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Open a stream on a named channel. `control` puts the stream's sends on the priority lane.
    Open {
        stream: u32,
        channel: String,
        control: bool,
    },
    Data {
        stream: u32,
        data: Bytes,
    },
    /// The receiver consumed `bytes`; the sender may send that much more.
    Credit {
        stream: u32,
        bytes: u32,
    },
    Close {
        stream: u32,
    },
    Ping(u64),
    Pong(u64),
    /// The sender is leaving on purpose; do not treat the close as a fault.
    GoingAway,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("frame too short")]
    Short,
    #[error("unknown frame type {0}")]
    UnknownType(u8),
    #[error("channel name is not utf-8")]
    BadName,
    #[error("data frame larger than the chunk limit")]
    TooLarge,
}

impl Frame {
    pub fn encode(&self) -> Bytes {
        let mut b = BytesMut::new();
        match self {
            Frame::Open {
                stream,
                channel,
                control,
            } => {
                b.put_u8(T_OPEN);
                b.put_u32(*stream);
                b.put_u8(u8::from(*control));
                b.put_slice(channel.as_bytes());
            }
            Frame::Data { stream, data } => {
                b.reserve(5 + data.len());
                b.put_u8(T_DATA);
                b.put_u32(*stream);
                b.put_slice(data);
            }
            Frame::Credit { stream, bytes } => {
                b.put_u8(T_CREDIT);
                b.put_u32(*stream);
                b.put_u32(*bytes);
            }
            Frame::Close { stream } => {
                b.put_u8(T_CLOSE);
                b.put_u32(*stream);
            }
            Frame::Ping(n) => {
                b.put_u8(T_PING);
                b.put_u32(0);
                b.put_u64(*n);
            }
            Frame::Pong(n) => {
                b.put_u8(T_PONG);
                b.put_u32(0);
                b.put_u64(*n);
            }
            Frame::GoingAway => {
                b.put_u8(T_GOING_AWAY);
                b.put_u32(0);
            }
        }
        b.freeze()
    }

    pub fn decode(buf: &[u8]) -> Result<Frame, FrameError> {
        if buf.len() < 5 {
            return Err(FrameError::Short);
        }
        let stream = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
        let body = &buf[5..];
        let u64_body = |b: &[u8]| -> Result<u64, FrameError> {
            let a: [u8; 8] = b.try_into().map_err(|_| FrameError::Short)?;
            Ok(u64::from_be_bytes(a))
        };
        Ok(match buf[0] {
            T_OPEN => {
                let (flag, name) = body.split_first().ok_or(FrameError::Short)?;
                Frame::Open {
                    stream,
                    channel: String::from_utf8(name.to_vec()).map_err(|_| FrameError::BadName)?,
                    control: *flag != 0,
                }
            }
            T_DATA => {
                if body.len() > MAX_CHUNK {
                    return Err(FrameError::TooLarge);
                }
                Frame::Data {
                    stream,
                    data: Bytes::copy_from_slice(body),
                }
            }
            T_CREDIT => {
                let a: [u8; 4] = body.try_into().map_err(|_| FrameError::Short)?;
                Frame::Credit {
                    stream,
                    bytes: u32::from_be_bytes(a),
                }
            }
            T_CLOSE => Frame::Close { stream },
            T_PING => Frame::Ping(u64_body(body)?),
            T_PONG => Frame::Pong(u64_body(body)?),
            T_GOING_AWAY => Frame::GoingAway,
            t => return Err(FrameError::UnknownType(t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_round_trips_as_binary() {
        let frames = vec![
            Frame::Open {
                stream: 7,
                channel: "fs".into(),
                control: true,
            },
            Frame::Data {
                stream: 9,
                data: Bytes::from_static(&[0, 255, 1, 2]),
            },
            Frame::Credit {
                stream: 3,
                bytes: 65536,
            },
            Frame::Close { stream: 5 },
            Frame::Ping(42),
            Frame::Pong(43),
            Frame::GoingAway,
        ];
        for f in frames {
            let wire = f.encode();
            assert_eq!(Frame::decode(&wire).unwrap(), f);
        }
    }

    #[test]
    fn bad_frames_are_errors_not_panics() {
        assert_eq!(Frame::decode(&[]), Err(FrameError::Short));
        assert_eq!(
            Frame::decode(&[99, 0, 0, 0, 1]),
            Err(FrameError::UnknownType(99))
        );
        assert_eq!(
            Frame::decode(&[T_CREDIT, 0, 0, 0, 1, 1]),
            Err(FrameError::Short)
        );
        let mut big = vec![T_DATA, 0, 0, 0, 1];
        big.extend(vec![0u8; MAX_CHUNK + 1]);
        assert_eq!(Frame::decode(&big), Err(FrameError::TooLarge));
    }
}
