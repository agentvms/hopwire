// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Length-prefixed messages on top of a stream's byte flow (`[u32 BE length][bytes]`), for
//! protocols that want discrete requests and replies.

use bytes::{Buf, BytesMut};

use crate::error::{Error, Result};
use crate::session::Stream;

/// Largest message either side accepts.
pub const MAX_MSG: usize = 16 * 1024 * 1024;

pub struct MsgStream {
    stream: Stream,
    buf: BytesMut,
}

impl MsgStream {
    pub fn new(stream: Stream) -> MsgStream {
        MsgStream {
            stream,
            buf: BytesMut::new(),
        }
    }

    pub async fn send(&self, msg: &[u8]) -> Result<()> {
        if msg.len() > MAX_MSG {
            return Err(Error::Closed);
        }
        let mut out = Vec::with_capacity(4 + msg.len());
        out.extend_from_slice(&(msg.len() as u32).to_be_bytes());
        out.extend_from_slice(msg);
        self.stream.send(&out).await
    }

    /// Next whole message; `None` when the peer closed (a partial message counts as closed).
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        loop {
            if self.buf.len() >= 4 {
                let n = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                    as usize;
                if n > MAX_MSG {
                    return None;
                }
                if self.buf.len() >= 4 + n {
                    self.buf.advance(4);
                    return Some(self.buf.split_to(n).to_vec());
                }
            }
            let chunk = self.stream.recv().await?;
            self.buf.extend_from_slice(&chunk);
        }
    }

    pub async fn close(self) {
        self.stream.close().await;
    }
}

/// Sending half of a split message stream. Cheap to share behind an `Arc`; dropping the last
/// handle closes the stream.
pub struct MsgSender {
    tx: crate::session::StreamTx,
    /// One whole message at a time: the stream sends in chunks, so two tasks sharing this sender
    /// would otherwise interleave their bytes and break the framing.
    send_lock: tokio::sync::Mutex<()>,
}

impl MsgSender {
    pub async fn send(&self, msg: &[u8]) -> Result<()> {
        if msg.len() > MAX_MSG {
            return Err(Error::Closed);
        }
        let mut out = Vec::with_capacity(4 + msg.len());
        out.extend_from_slice(&(msg.len() as u32).to_be_bytes());
        out.extend_from_slice(msg);
        let _guard = self.send_lock.lock().await;
        self.tx.send(&out).await
    }

    /// True when the session ended because the peer said goodbye on purpose.
    pub fn peer_left_on_purpose(&self) -> bool {
        self.tx.peer_left_on_purpose()
    }

    pub async fn close(self) {
        self.tx.close().await;
    }
}

/// Receiving half of a split message stream.
pub struct MsgReceiver {
    rx: crate::session::StreamRx,
    buf: BytesMut,
    held: u32,
}

impl MsgReceiver {
    /// Next whole message; `None` when the peer closed (a partial message counts as closed).
    /// Safe to cancel: whatever was read stays buffered for the next call.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        loop {
            if self.buf.len() >= 4 {
                let n = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                    as usize;
                if n > MAX_MSG {
                    return None;
                }
                if self.buf.len() >= 4 + n {
                    self.buf.advance(4);
                    return Some(self.buf.split_to(n).to_vec());
                }
            }
            let chunk = self.rx.recv().await?;
            self.buf.extend_from_slice(&chunk);
        }
    }

    /// Like `recv`, but credit is not returned. Gives the message and the number of stream bytes
    /// taken since the last message; pass that to `credit().grant()` when the message is used up.
    pub async fn recv_held(&mut self) -> Option<(Vec<u8>, u32)> {
        loop {
            if self.buf.len() >= 4 {
                let n = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                    as usize;
                if n > MAX_MSG {
                    return None;
                }
                if self.buf.len() >= 4 + n {
                    self.buf.advance(4);
                    let held = std::mem::take(&mut self.held);
                    return Some((self.buf.split_to(n).to_vec(), held));
                }
            }
            let chunk = self.rx.recv_held().await?;
            self.held += chunk.len() as u32;
            self.buf.extend_from_slice(&chunk);
        }
    }

    pub fn credit(&self) -> crate::session::Credit {
        self.rx.credit()
    }

    pub fn peer_left_on_purpose(&self) -> bool {
        self.rx.peer_left_on_purpose()
    }
}

/// Split a stream into a message sender and a message receiver that can live in different tasks,
/// so reading (which returns credit) never waits behind a send that is waiting for credit.
pub fn split(stream: Stream) -> (MsgSender, MsgReceiver) {
    let (tx, rx) = stream.split();
    (
        MsgSender {
            tx,
            send_lock: tokio::sync::Mutex::new(()),
        },
        MsgReceiver {
            rx,
            buf: BytesMut::new(),
            held: 0,
        },
    )
}
