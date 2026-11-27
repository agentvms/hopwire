// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The pairing mailbox (`docs/mailbox.md`): a short-lived place where two computers that share only a code pass a few small
//! messages. The hub opens one for a side, lets a second side claim it, and passes frames between the two unread. In memory only.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rand::RngExt;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::state::{Shared, Ws};

pub const OPEN: u8 = 1;
pub const OPENED: u8 = 2;
pub const CLAIM: u8 = 3;
pub const CLAIMED: u8 = 4;
pub const JOINED: u8 = 5;
pub const MSG: u8 = 6;
pub const CLOSE: u8 = 7;
pub const ERR: u8 = 8;

pub const UNKNOWN: u8 = 1;
pub const FULL: u8 = 2;
pub const EXPIRED: u8 = 3;
pub const CLOSED_BY_OTHER: u8 = 4;
pub const MALFORMED: u8 = 5;
pub const BUSY: u8 = 6;

/// The largest message, type byte included.
pub const MAX_FRAME: usize = 2048;
const MAX_NUMBER: u32 = 99_999;

#[derive(Clone)]
pub struct MailboxLimits {
    /// How long a mailbox lives from its `Open`.
    pub lifetime: Duration,
    /// Mailboxes at once.
    pub max_boxes: usize,
    /// Messages that may wait for a side that reads slowly (each at most `MAX_FRAME`, so 32 KiB).
    pub queue_frames: usize,
    /// How long a closed number is left alone.
    pub cooldown: Duration,
    /// `Open` and `Claim` tries a minute from one address.
    pub tries_per_minute: u32,
    /// How long a new connection has to send its first message.
    pub first_frame: Duration,
    /// How often a quiet connection is pinged (it is dropped when a ping goes unanswered for a whole interval).
    pub ping: Duration,
}

impl Default for MailboxLimits {
    fn default() -> Self {
        MailboxLimits {
            lifetime: Duration::from_secs(600),
            max_boxes: 1024,
            queue_frames: 16,
            cooldown: Duration::from_secs(600),
            tries_per_minute: 30,
            first_frame: Duration::from_secs(10),
            ping: Duration::from_secs(20),
        }
    }
}

/// What one side's connection is told to do.
pub enum Out {
    Frame(Vec<u8>),
    /// Send `Close{reason}` and end.
    Shut(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    A,
    B,
}

struct MailBox {
    opened: Instant,
    a: mpsc::Sender<Out>,
    b: Option<mpsc::Sender<Out>>,
}

#[derive(Default)]
struct Inner {
    boxes: HashMap<u32, MailBox>,
    cooling: HashMap<u32, Instant>,
    tries: HashMap<[u8; 16], (Instant, u32)>,
}

pub struct Mailboxes {
    limits: MailboxLimits,
    inner: Mutex<Inner>,
    passed: AtomicU64,
}

impl Mailboxes {
    pub fn new(limits: MailboxLimits) -> Mailboxes {
        Mailboxes {
            limits,
            inner: Mutex::default(),
            passed: AtomicU64::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().boxes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Messages passed from one side to the other since the hub started.
    pub fn messages(&self) -> u64 {
        self.passed.load(Ordering::Relaxed)
    }

    /// Forget old cooling numbers and old tries.
    pub fn sweep(&self) {
        let now = Instant::now();
        let mut i = self.inner.lock().unwrap();
        i.cooling.retain(|_, until| *until > now);
        i.tries
            .retain(|_, (since, _)| now.duration_since(*since) < Duration::from_secs(60));
    }

    /// Cooling and tries kept (for tests: both must empty out).
    pub fn remembered(&self) -> (usize, usize) {
        let i = self.inner.lock().unwrap();
        (i.cooling.len(), i.tries.len())
    }

    fn try_allowed(&self, from: [u8; 16]) -> bool {
        let now = Instant::now();
        let mut i = self.inner.lock().unwrap();
        let e = i.tries.entry(from).or_insert((now, 0));
        if now.duration_since(e.0) >= Duration::from_secs(60) {
            *e = (now, 0);
        }
        e.1 += 1;
        e.1 <= self.limits.tries_per_minute
    }

    fn open(&self) -> Result<(u32, mpsc::Receiver<Out>), u8> {
        let now = Instant::now();
        let mut i = self.inner.lock().unwrap();
        i.cooling.retain(|_, until| *until > now);
        if i.boxes.len() >= self.limits.max_boxes {
            return Err(BUSY);
        }
        let mut rng = rand::rng();
        let n = (0..200)
            .map(|_| rng.random_range(1..=MAX_NUMBER))
            .find(|n| !i.boxes.contains_key(n) && !i.cooling.contains_key(n))
            .ok_or(BUSY)?;
        let (tx, rx) = mpsc::channel(self.limits.queue_frames + 2);
        i.boxes.insert(
            n,
            MailBox {
                opened: now,
                a: tx,
                b: None,
            },
        );
        Ok((n, rx))
    }

    fn claim(&self, n: u32) -> Result<(mpsc::Receiver<Out>, Duration), u8> {
        let now = Instant::now();
        let mut i = self.inner.lock().unwrap();
        let b = i.boxes.get_mut(&n).ok_or(UNKNOWN)?;
        let left = self
            .limits
            .lifetime
            .saturating_sub(now.duration_since(b.opened));
        if left.is_zero() {
            return Err(EXPIRED);
        }
        if b.b.is_some() {
            return Err(FULL);
        }
        let (tx, rx) = mpsc::channel(self.limits.queue_frames + 2);
        b.b = Some(tx);
        let _ = b.a.try_send(Out::Frame(vec![JOINED]));
        Ok((rx, left))
    }

    /// Pass a message to the other side. `false`: it cannot take it (not there yet, or too slow): the mailbox is closed.
    fn pass(&self, n: u32, from: Side, frame: Vec<u8>) -> Result<(), u8> {
        let mut i = self.inner.lock().unwrap();
        let Some(b) = i.boxes.get(&n) else {
            return Err(UNKNOWN);
        };
        let to = match from {
            Side::A => b.b.as_ref(),
            Side::B => Some(&b.a),
        };
        let Some(to) = to else {
            return Err(MALFORMED); // the other side is not here yet
        };
        // Leave room for the one `Shut` and the `Joined` the queue may also hold.
        if to.capacity() <= 2 || to.try_send(Out::Frame(frame)).is_err() {
            let b = i.boxes.remove(&n).unwrap();
            let cooldown = Instant::now() + self.limits.cooldown;
            i.cooling.insert(n, cooldown);
            // the slow side is just cut off (its queue ends); the other is told
            let tell = match from {
                Side::A => Some(b.a),
                Side::B => b.b,
            };
            if let Some(t) = tell {
                let _ = t.try_send(Out::Shut(CLOSED_BY_OTHER));
            }
            return Err(BUSY);
        }
        self.passed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Close the mailbox (if it is still there) and tell the other side `reason`.
    fn close(&self, n: u32, from: Side, reason: u8) {
        let mut i = self.inner.lock().unwrap();
        let Some(b) = i.boxes.remove(&n) else {
            return;
        };
        let cooldown = Instant::now() + self.limits.cooldown;
        i.cooling.insert(n, cooldown);
        let other = match from {
            Side::A => b.b,
            Side::B => Some(b.a),
        };
        if let Some(o) = other {
            let _ = o.try_send(Out::Shut(reason));
        }
    }
}

/// Closes the mailbox when its side's connection ends, by any path (closing twice does nothing).
struct Closing {
    sh: Arc<Shared>,
    n: u32,
    side: Side,
}

impl Drop for Closing {
    fn drop(&mut self) {
        self.sh.mailboxes.close(self.n, self.side, CLOSED_BY_OTHER);
    }
}

async fn send_frame(ws: &mut Ws, frame: Vec<u8>, stall: Duration) -> bool {
    matches!(
        tokio::time::timeout(stall, ws.send(Message::Binary(frame.into()))).await,
        Ok(Ok(()))
    )
}

async fn err_and_end(ws: &mut Ws, reason: u8, stall: Duration) {
    let _ = send_frame(ws, vec![ERR, reason], stall).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
}

/// One side's connection, from its first message to the end.
pub async fn serve(sh: Arc<Shared>, mut ws: Ws, from: [u8; 16]) {
    let lim = sh.limits.mailbox.clone();
    let stall = sh.limits.stall;
    let first = match tokio::time::timeout(lim.first_frame, next_binary(&mut ws)).await {
        Ok(Some(Ok(f))) => f,
        Ok(Some(Err(()))) => return err_and_end(&mut ws, MALFORMED, stall).await,
        _ => return,
    };
    if !matches!(
        (first.first(), first.len()),
        (Some(&OPEN), 1) | (Some(&CLAIM), 5)
    ) {
        return err_and_end(&mut ws, MALFORMED, stall).await;
    }
    if !sh.mailboxes.try_allowed(from) {
        return err_and_end(&mut ws, BUSY, stall).await;
    }
    let (n, side, mut rx, left) = if first[0] == OPEN {
        match sh.mailboxes.open() {
            Ok((n, rx)) => (n, Side::A, rx, lim.lifetime),
            Err(r) => return err_and_end(&mut ws, r, stall).await,
        }
    } else {
        let n = u32::from_be_bytes(first[1..5].try_into().unwrap());
        match sh.mailboxes.claim(n) {
            Ok((rx, left)) => (n, Side::B, rx, left),
            Err(r) => return err_and_end(&mut ws, r, stall).await,
        }
    };
    // Whatever way this connection ends, its mailbox ends with it.
    let _closing = Closing {
        sh: sh.clone(),
        n,
        side,
    };
    let ttl = left.as_secs() as u32;
    let hello = if side == Side::A {
        let mut f = vec![OPENED];
        f.extend_from_slice(&n.to_be_bytes());
        f.extend_from_slice(&ttl.to_be_bytes());
        f
    } else {
        let mut f = vec![CLAIMED];
        f.extend_from_slice(&ttl.to_be_bytes());
        f
    };
    if !send_frame(&mut ws, hello, stall).await {
        sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
        return;
    }
    let deadline = Instant::now() + left;
    let mut ping = tokio::time::interval(lim.ping);
    ping.tick().await;
    let mut awaiting = false;
    loop {
        tokio::select! {
            m = ws.next() => match m {
                Some(Ok(Message::Binary(b))) => {
                    awaiting = false;
                    match b.first() {
                        Some(&MSG) if b.len() <= MAX_FRAME => {
                            if let Err(r) = sh.mailboxes.pass(n, side, b.to_vec()) {
                                if r == BUSY {
                                    // the other side reads too slowly: the mailbox is closed, and this side is told so
                                    let _ = send_frame(&mut ws, vec![CLOSE, CLOSED_BY_OTHER], stall).await;
                                    let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
                                } else {
                                    err_and_end(&mut ws, r, stall).await;
                                }
                                return;
                            }
                        }
                        Some(&CLOSE) if b.len() == 2 => {
                            sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                            let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
                            return;
                        }
                        _ => {
                            sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                            return err_and_end(&mut ws, MALFORMED, stall).await;
                        }
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => awaiting = false,
                Some(Ok(Message::Text(_) | Message::Frame(_))) => {
                    sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                    return err_and_end(&mut ws, MALFORMED, stall).await;
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                    sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                    return;
                }
            },
            o = rx.recv() => match o {
                Some(Out::Frame(f)) => {
                    if !send_frame(&mut ws, f, stall).await {
                        sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                        return;
                    }
                }
                Some(Out::Shut(r)) => {
                    let _ = send_frame(&mut ws, vec![CLOSE, r], stall).await;
                    let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
                    return;
                }
                None => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
                    return;
                }
            },
            _ = tokio::time::sleep_until(deadline) => {
                sh.mailboxes.close(n, side, EXPIRED);
                let _ = send_frame(&mut ws, vec![CLOSE, EXPIRED], stall).await;
                let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
                return;
            }
            _ = ping.tick() => {
                if awaiting {
                    sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                    return;
                }
                awaiting = true;
                if !matches!(tokio::time::timeout(stall, ws.send(Message::Ping(Vec::new().into()))).await, Ok(Ok(()))) {
                    sh.mailboxes.close(n, side, CLOSED_BY_OTHER);
                    return;
                }
            }
        }
    }
}

/// The next binary message; `Some(Err(()))` for a text message (not our protocol); `None` when the connection ended.
async fn next_binary(ws: &mut Ws) -> Option<Result<Vec<u8>, ()>> {
    loop {
        match ws.next().await? {
            Ok(Message::Binary(b)) => return Some(Ok(b.to_vec())),
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            Ok(Message::Text(_) | Message::Frame(_)) => return Some(Err(())),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxes(max: usize) -> Mailboxes {
        Mailboxes::new(MailboxLimits {
            max_boxes: max,
            ..MailboxLimits::default()
        })
    }

    /// No number is given to a second mailbox while an open one holds it or it is cooling after a close: many opens, some closed at once
    /// and some left open, never repeat a number (without the rule, 3000 draws from 99999 repeat about 45 times).
    #[tokio::test]
    async fn a_number_held_by_an_open_mailbox_or_cooling_is_never_given_again() {
        let m = boxes(10_000);
        let mut seen = std::collections::HashSet::new();
        let mut keep = Vec::new();
        for i in 0..3000 {
            let (n, rx) = m.open().unwrap();
            assert!((1..=MAX_NUMBER).contains(&n));
            assert!(seen.insert(n), "number {n} was given twice (draw {i})");
            if i % 2 == 0 {
                m.close(n, Side::A, CLOSED_BY_OTHER); // cooling now
            } else {
                keep.push(rx); // still open
            }
        }
        assert_eq!(m.len(), 1500);
        assert_eq!(
            m.remembered().0,
            1500,
            "the closed ones are remembered for the cooldown"
        );
    }

    #[tokio::test]
    async fn a_source_that_sprays_tries_is_cut_off_and_others_are_not() {
        let m = Mailboxes::new(MailboxLimits {
            tries_per_minute: 5,
            ..MailboxLimits::default()
        });
        let (a, b) = ([1u8; 16], [2u8; 16]);
        assert_eq!((0..8).filter(|_| m.try_allowed(a)).count(), 5);
        assert!(m.try_allowed(b));
    }

    #[tokio::test(start_paused = true)]
    async fn cooling_numbers_and_tries_are_forgotten_in_time() {
        let m = Mailboxes::new(MailboxLimits {
            cooldown: Duration::from_secs(600),
            ..MailboxLimits::default()
        });
        let (n, _rx) = m.open().unwrap();
        m.close(n, Side::A, CLOSED_BY_OTHER);
        assert!(m.try_allowed([9; 16]));
        assert_eq!(m.remembered(), (1, 1));
        tokio::time::advance(Duration::from_secs(599)).await;
        m.sweep();
        assert_eq!(m.remembered().0, 1);
        tokio::time::advance(Duration::from_secs(2)).await;
        m.sweep();
        assert_eq!(m.remembered(), (0, 0));
    }
}
