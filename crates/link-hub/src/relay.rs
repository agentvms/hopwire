// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The relay: a host dials in under its pair's id and waits; the joiner of the same id arrives; the hub joins the two WebSocket
//! connections and copies messages between them, unread. Whoever arrives second hands its connection to the one that was waiting,
//! and that one drives the copying. Everything a connection waits for has a deadline.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant as StdInstant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;

use crate::http::{say, Io, Prefixed, Request};
use crate::state::{Conn, Hold, IdKey, Match, Refusal, Shared, Side, Ws};

pub fn ws_config(max: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(max))
        .max_frame_size(Some(max))
}

/// A connection whose request head was read but not yet answered with the upgrade.
pub struct Pending {
    pub io: Io,
    pub buffered: Vec<u8>,
}

impl Pending {
    pub fn new(io: Io, req: Request) -> Pending {
        Pending {
            io,
            buffered: req.buffered,
        }
    }

    pub async fn upgrade(self, max: usize) -> Option<Ws> {
        let io = Prefixed::new(self.buffered, self.io);
        tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::accept_async_with_config(io, Some(ws_config(max))),
        )
        .await
        .ok()?
        .ok()
    }
}

async fn close_with(ws: &mut Ws, code: CloseCode, words: &str) {
    let frame = CloseFrame {
        code,
        reason: words.to_string().into(),
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(Some(frame))).await;
}

/// A host: upgrade, then wait in line (or meet a joiner that is already waiting).
pub async fn host(sh: Arc<Shared>, pending: Pending, hold: Hold) {
    let max = sh.limits.max_message;
    let id = hold.id.id;
    let Some(ws) = pending.upgrade(max).await else {
        return;
    };
    let mut conn = Conn { ws, hold };
    loop {
        let (m, queued) = sh.rendezvous(&id, Side::Host, true);
        match m {
            Match::Found(tx) => match tx.send(conn) {
                Ok(()) => return, // the joiner drives, and holds our slot and counts until the pair closes
                Err(back) => conn = back, // it gave up meanwhile: look again
            },
            Match::Queued(_, rx) => {
                let _line = queued;
                if let Some(joiner) = wait_as_host(&sh, &mut conn.ws, rx).await {
                    drive(&sh, &id, conn, joiner).await;
                }
                return;
            }
            Match::Refused(r) => {
                return close_with(&mut conn.ws, CloseCode::Policy, r.words()).await
            }
            Match::Nobody => return,
        }
    }
}

/// The host waits cheaply: it is pinged now and then and dropped when a ping goes unanswered for a whole interval.
async fn wait_as_host(
    sh: &Arc<Shared>,
    ws: &mut Ws,
    mut rx: tokio::sync::oneshot::Receiver<Conn>,
) -> Option<Conn> {
    let mut tick = tokio::time::interval(sh.limits.ping_interval);
    tick.tick().await;
    let mut awaiting = false;
    loop {
        tokio::select! {
            joiner = &mut rx => return joiner.ok(),
            m = ws.next() => match m {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => awaiting = false,
                // A host says nothing until a joiner has come; anything else is not our protocol.
                Some(Ok(Message::Binary(_) | Message::Text(_) | Message::Frame(_))) => {
                    close_with(ws, CloseCode::Protocol, "Wait for the other side before sending.").await;
                    return None;
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
            },
            _ = tick.tick() => {
                if awaiting {
                    sh.stats.dead_closed.fetch_add(1, Relaxed);
                    return None;
                }
                awaiting = true;
                let sent = tokio::time::timeout(sh.limits.stall, ws.send(Message::Ping(Vec::new().into()))).await;
                if !matches!(sent, Ok(Ok(()))) {
                    return None;
                }
            }
        }
    }
}

/// A joiner: meet a waiting host at once, or be held (before the upgrade, so a refusal is still an HTTP answer) until one comes.
pub async fn join(sh: Arc<Shared>, pending: Pending, hold: Hold) {
    let max = sh.limits.max_message;
    let id = hold.id.id;
    let mut pending = Some(pending);
    let mut hold = Some(hold);
    let mut upgraded: Option<Conn> = None;
    loop {
        let (m, queued) = sh.rendezvous(&id, Side::Join, upgraded.is_none());
        match m {
            Match::Found(tx) => {
                let conn = match upgraded.take() {
                    Some(c) => c,
                    None => match pending.take().unwrap().upgrade(max).await {
                        Some(ws) => Conn {
                            ws,
                            hold: hold.take().unwrap(),
                        },
                        None => return,
                    },
                };
                match tx.send(conn) {
                    Ok(()) => return, // the host drives, and holds our slot and counts until the pair closes
                    Err(back) => upgraded = Some(back),
                }
            }
            Match::Queued(_, rx) => {
                let _line = queued;
                let mut p = pending.take().unwrap();
                match wait_as_joiner(&sh, &mut p, rx).await {
                    Waited::Host(host) => {
                        if let Some(ws) = p.upgrade(max).await {
                            let mine = Conn {
                                ws,
                                hold: hold.take().unwrap(),
                            };
                            drive(&sh, &id, *host, mine).await;
                        }
                    }
                    Waited::Nobody => {
                        let mut io = p.io;
                        say(
                            &mut io,
                            503,
                            "Retry-After: 10\r\n",
                            "The other side is not connected to this hub right now.",
                        )
                        .await;
                    }
                    Waited::Rubbish => {
                        let mut io = p.io;
                        say(
                            &mut io,
                            400,
                            "",
                            "Nothing may be sent before the connection is answered.",
                        )
                        .await;
                    }
                    Waited::Gone => {}
                }
                return;
            }
            Match::Refused(r) => {
                let mut io = pending.take().unwrap().io;
                return say(&mut io, r.status(), r.extra(), r.words()).await;
            }
            Match::Nobody => {
                // Upgraded and its host went away in the same moment: say so (the joiner tries again).
                if let Some(mut c) = upgraded.take() {
                    close_with(
                        &mut c.ws,
                        CloseCode::Again,
                        "The other side is not connected to this hub right now.",
                    )
                    .await;
                }
                return;
            }
        }
    }
}

/// How a joiner's wait ended.
enum Waited {
    Host(Box<Conn>),
    /// `join_wait` passed with no host.
    Nobody,
    /// The joiner sent something while it waited for its answer: the protocol sends nothing then, so it is not held.
    Rubbish,
    /// The joiner left.
    Gone,
}

/// Hold a joiner for `join_wait` or until a host comes. Nothing is read into memory: a joiner waiting for its answer has nothing to say,
/// so a byte that arrives ends the wait (a close shows here too).
async fn wait_as_joiner(
    sh: &Arc<Shared>,
    p: &mut Pending,
    mut rx: tokio::sync::oneshot::Receiver<Conn>,
) -> Waited {
    let deadline = Instant::now() + sh.limits.join_wait;
    let mut byte = [0u8; 1];
    tokio::select! {
        host = &mut rx => match host {
            Ok(h) => Waited::Host(Box::new(h)),
            Err(_) => Waited::Nobody,
        },
        _ = tokio::time::sleep_until(deadline) => Waited::Nobody,
        n = p.io.read(&mut byte) => match n {
            Ok(0) | Err(_) => Waited::Gone,
            Ok(_) => Waited::Rubbish,
        },
    }
}

enum End {
    /// A side closed or went away.
    Gone,
    /// Not our protocol.
    Bad,
    Cap(Refusal),
    Stalled,
    Idle,
}

/// Copy messages both ways until a side leaves, a limit is hit or both are idle.
/// Both connections' holds are kept until it ends: a live pair counts as two connections.
async fn drive(sh: &Arc<Shared>, id: &IdKey, a: Conn, b: Conn) {
    sh.stats.pairs_open.fetch_add(1, Relaxed);
    sh.stats.pairs_total.fetch_add(1, Relaxed);
    let (_hold_a, _hold_b) = (a.hold, b.hold);
    let (mut at, mut ar) = a.ws.split();
    let (mut bt, mut br) = b.ws.split();
    let last = Arc::new(Mutex::new(StdInstant::now()));
    let end = {
        let ab = pump(sh, id, &mut ar, &mut bt, &last);
        let ba = pump(sh, id, &mut br, &mut at, &last);
        let idle = idle_watch(&last, sh.limits.idle);
        tokio::select! { e = ab => e, e = ba => e, e = idle => e }
    };
    let (code, words) = match &end {
        End::Cap(r) => (CloseCode::Policy, r.words()),
        End::Stalled => (
            CloseCode::Policy,
            "The other side stopped reading, so this connection was closed.",
        ),
        End::Idle => {
            sh.stats.idle_closed.fetch_add(1, Relaxed);
            (
                CloseCode::Away,
                "Nothing passed on this connection for a while, so it was closed.",
            )
        }
        End::Bad => (CloseCode::Unsupported, "Only binary messages are passed."),
        End::Gone => (CloseCode::Normal, ""),
    };
    let frame = |w: &str| {
        Message::Close(Some(CloseFrame {
            code,
            reason: w.to_string().into(),
        }))
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = tokio::join!(at.send(frame(words)), bt.send(frame(words)));
    })
    .await;
    sh.stats.pairs_open.fetch_sub(1, Relaxed);
}

async fn idle_watch(last: &Mutex<StdInstant>, idle: Duration) -> End {
    loop {
        let quiet = last.lock().unwrap().elapsed();
        if quiet >= idle {
            return End::Idle;
        }
        tokio::time::sleep(idle - quiet).await;
    }
}

async fn pump(
    sh: &Arc<Shared>,
    id: &IdKey,
    src: &mut SplitStream<Ws>,
    dst: &mut SplitSink<Ws, Message>,
    last: &Mutex<StdInstant>,
) -> End {
    loop {
        let data = match src.next().await {
            Some(Ok(Message::Binary(b))) => b,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return End::Gone,
            Some(Ok(Message::Text(_) | Message::Frame(_))) => return End::Bad,
        };
        let n = data.len();
        *last.lock().unwrap() = StdInstant::now();
        // From here until the other side has it, the message is the hub's to hold: counted, and at most one per direction.
        let _held = sh.buffer(n);
        if let Err(r) = sh.account(id, n) {
            return End::Cap(r);
        }
        let wait = sh.delay(id, n);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        match tokio::time::timeout(sh.limits.stall, dst.send(Message::Binary(data))).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return End::Gone,
            Err(_) => {
                sh.stats.stalled.fetch_add(1, Relaxed);
                return End::Stalled;
            }
        }
    }
}
