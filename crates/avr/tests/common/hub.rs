// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A fake mailbox hub on loopback port 0 that implements exactly `docs/mailbox.md` (pinned at the step-2 commit dac232a), records every
//! frame a client sent it, and can misbehave in the ways the pairing spec promises to survive. Fake credentials only; no real hub.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avr::pair::code::Code;
use avr::pair::wire::{reason, Frame};
use avr::pair::{exchange, Clock, Hello, Params, Role, Timeouts, Wire};
use futures_util::{SinkExt, StreamExt};
use link_core::PublicKey;
use tokio::net::TcpListener;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    A,
    B,
}

impl Side {
    fn i(self) -> usize {
        match self {
            Side::A => 0,
            Side::B => 1,
        }
    }
}

type Hook = Arc<dyn Fn(Side, usize) + Send + Sync>;

/// How the hub misbehaves. The default is the honest hub of the page.
#[derive(Clone, Default)]
pub struct Knobs {
    /// Read `Open`/`Claim` and never answer.
    pub never_answer: bool,
    /// Answer `Err{reason}` to the first frame of every connection.
    pub err_first: Option<u8>,
    /// After `Joined`/`Claimed`, swallow every `Msg` and stay connected.
    pub silent_after_joined: bool,
    /// The `ttl_s` it reports (default 600).
    pub ttl_s: Option<u32>,
    /// The mailbox runs out the moment the claimer joins: both sides get `Close{3}`.
    pub expire_on_join: bool,
    /// Pass `Close` and a dropped connection by without closing the mailbox or telling the other side.
    pub ignore_close: bool,
    /// Called just before the k-th (from 1) `Msg` is delivered to a side.
    pub before_deliver: Option<Hook>,
    /// Hold the opener's first `Msg` until its second is in, and deliver both to the claimer back to back.
    pub batch_to_claimer: bool,
    /// Run an attacker on each side instead of relaying: its own claimer against the opener with this code, its own opener
    /// against the claimer with the other (the hub splits the pair and ignores every `Close`).
    pub split: Option<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct Rec {
    pub conn: usize,
    pub side: Side,
    pub frame: Vec<u8>,
}

#[derive(Default)]
struct Mb {
    out: [Option<UnboundedSender<Vec<u8>>>; 2],
    tap: [Option<UnboundedSender<Vec<u8>>>; 2],
    joined: bool,
    held: Vec<Vec<u8>>,
    delivered: [usize; 2],
}

#[derive(Default)]
struct St {
    boxes: HashMap<u32, Mb>,
    retired: HashSet<u32>,
    next: u32,
    log: Vec<Rec>,
    conns: usize,
    knobs: Knobs,
    attacks: Vec<(Side, Result<(), String>)>,
}

pub struct Hub {
    pub url: String,
    st: Arc<Mutex<St>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Hub {
    pub async fn start() -> Hub {
        Hub::with(Knobs::default()).await
    }

    pub async fn with(knobs: Knobs) -> Hub {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/pair", listener.local_addr().unwrap());
        let st = Arc::new(Mutex::new(St {
            next: 7,
            knobs,
            ..Default::default()
        }));
        let s = st.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                let s = s.clone();
                let id = {
                    let mut g = s.lock().unwrap();
                    g.conns += 1;
                    g.conns
                };
                tokio::spawn(async move {
                    if let Ok(ws) = tokio_tungstenite::accept_async(tcp).await {
                        conn(ws, s, id).await;
                    }
                });
            }
        });
        Hub { url, st, task }
    }

    /// Every frame the clients sent, in order.
    pub fn log(&self) -> Vec<Rec> {
        self.st.lock().unwrap().log.clone()
    }

    /// Every byte the clients sent, flat.
    pub fn bytes(&self) -> Vec<u8> {
        self.log().into_iter().flat_map(|r| r.frame).collect()
    }

    pub fn connections(&self) -> usize {
        self.st.lock().unwrap().conns
    }

    pub fn is_open(&self, n: u32) -> bool {
        self.st.lock().unwrap().boxes.contains_key(&n)
    }

    /// What each attacker ended with (split mode): Ok means it got through.
    pub fn attacks(&self) -> Vec<(Side, Result<(), String>)> {
        self.st.lock().unwrap().attacks.clone()
    }

    /// The mailbox runs out: both sides get `Close{3}` and the number is retired.
    pub fn expire(&self, n: u32) {
        let mut g = self.st.lock().unwrap();
        if let Some(mb) = g.boxes.remove(&n) {
            for tx in mb.out.iter().flatten() {
                let _ = tx.send(Frame::Close(reason::EXPIRED).encode());
            }
            g.retired.insert(n);
        }
    }

    /// Wait until the mailbox is gone (a side closed it).
    pub async fn closed(&self, n: u32) {
        for _ in 0..500 {
            if !self.is_open(n) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("mailbox {n} is still open");
    }
}

async fn binary(
    src: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Option<Option<Vec<u8>>> {
    loop {
        match src.next().await? {
            Ok(Message::Binary(b)) => return Some(Some(b.to_vec())),
            Ok(Message::Text(_)) => return Some(Some(Vec::new())),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        }
    }
}

async fn conn(
    ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    st: Arc<Mutex<St>>,
    id: usize,
) {
    let (mut sink, mut src) = ws.split();
    let Ok(Some(Some(first))) =
        tokio::time::timeout(Duration::from_secs(10), binary(&mut src)).await
    else {
        return;
    };
    let knobs = st.lock().unwrap().knobs.clone();
    let frame = Frame::decode(&first);
    let rec = |side: Side, f: &[u8]| {
        st.lock().unwrap().log.push(Rec {
            conn: id,
            side,
            frame: f.to_vec(),
        })
    };
    let side = if matches!(frame, Some(Frame::Claim { .. })) {
        Side::B
    } else {
        Side::A
    };
    rec(side, &first);
    let send_err = |r: u8| Frame::Err(r).encode();
    if knobs.never_answer {
        while binary(&mut src).await.is_some() {}
        return;
    }
    if let Some(r) = knobs.err_first {
        let _ = sink.send(Message::Binary(send_err(r).into())).await;
        return;
    }
    // a hub that ignores Close, splits the pair or has gone silent does not tell the other side anything either
    let lenient = knobs.ignore_close || knobs.split.is_some() || knobs.silent_after_joined;
    let ttl = knobs.ttl_s.unwrap_or(600);
    let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
    let n = match frame {
        Some(Frame::Open) => {
            let n = {
                let mut g = st.lock().unwrap();
                let n = g.next;
                g.next += 1;
                g.boxes.insert(
                    n,
                    Mb {
                        out: [Some(tx.clone()), None],
                        ..Default::default()
                    },
                );
                n
            };
            let _ = sink
                .send(Message::Binary(
                    Frame::Opened { n, ttl_s: ttl }.encode().into(),
                ))
                .await;
            n
        }
        Some(Frame::Claim { n }) => {
            match claim(&st, &knobs, n, &tx) {
                Err(r) => {
                    let _ = sink.send(Message::Binary(send_err(r).into())).await;
                    return;
                }
                Ok(true) => {
                    // the mailbox ran out the moment it was joined: B hears Claimed, then the Close
                    let _ = sink
                        .send(Message::Binary(
                            Frame::Claimed { ttl_s: ttl }.encode().into(),
                        ))
                        .await;
                    let Some(f) = rx.recv().await else { return };
                    let _ = sink.send(Message::Binary(f.into())).await;
                    return;
                }
                Ok(false) => {
                    let _ = sink
                        .send(Message::Binary(
                            Frame::Claimed { ttl_s: ttl }.encode().into(),
                        ))
                        .await;
                    n
                }
            }
        }
        _ => {
            let _ = sink
                .send(Message::Binary(send_err(reason::MALFORMED).into()))
                .await;
            return;
        }
    };
    loop {
        tokio::select! {
            out = rx.recv() => {
                let Some(f) = out else { return };
                let to = side.i();
                let is_msg = matches!(Frame::decode(&f), Some(Frame::Msg(_)));
                if is_msg {
                    let k = { let mut g = st.lock().unwrap(); let mb = g.boxes.get_mut(&n); match mb { Some(mb) => { mb.delivered[to] += 1; mb.delivered[to] } None => 0 } };
                    if let Some(h) = &knobs.before_deliver { h(side, k); }
                }
                let closing = matches!(Frame::decode(&f), Some(Frame::Close(_)));
                if sink.send(Message::Binary(f.into())).await.is_err() || closing { return; }
            }
            m = binary(&mut src) => {
                let Some(Some(f)) = m else {
                    if !lenient { close_box(&st, n, side); }
                    return;
                };
                rec(side, &f);
                match Frame::decode(&f) {
                    Some(Frame::Msg(_)) => relay(&st, &knobs, n, side, f),
                    Some(Frame::Close(_)) => {
                        if !lenient { close_box(&st, n, side); return; }
                    }
                    _ => { let _ = sink.send(Message::Binary(send_err(reason::MALFORMED).into())).await; return; }
                }
            }
        }
    }
}

fn relay(st: &Arc<Mutex<St>>, knobs: &Knobs, n: u32, from: Side, f: Vec<u8>) {
    if knobs.silent_after_joined {
        return;
    }
    let mut g = st.lock().unwrap();
    let Some(mb) = g.boxes.get_mut(&n) else {
        return;
    };
    if let Some(tap) = &mb.tap[from.i()] {
        let _ = tap.send(f);
        return;
    }
    let to = 1 - from.i();
    if knobs.batch_to_claimer && from == Side::A {
        mb.held.push(f);
        if mb.held.len() < 2 {
            return;
        }
        for h in std::mem::take(&mut mb.held) {
            if let Some(tx) = &mb.out[to] {
                let _ = tx.send(h);
            }
        }
        return;
    }
    if let Some(tx) = &mb.out[to] {
        let _ = tx.send(f);
    }
}

fn close_box(st: &Arc<Mutex<St>>, n: u32, from: Side) {
    let mut g = st.lock().unwrap();
    if let Some(mb) = g.boxes.remove(&n) {
        if let Some(tx) = &mb.out[1 - from.i()] {
            let _ = tx.send(Frame::Close(reason::CLOSED).encode());
        }
        g.retired.insert(n);
    }
}

/// A claimer or an opener of the hub's own, run over the relay channels, with a wrong guess.
struct Chan {
    rx: UnboundedReceiver<Vec<u8>>,
    tx: UnboundedSender<Vec<u8>>,
}

impl Wire for Chan {
    async fn send(&mut self, frame: Vec<u8>) -> Result<(), String> {
        self.tx.send(frame).map_err(|e| e.to_string())
    }
    async fn recv(&mut self) -> Option<Vec<u8>> {
        self.rx.recv().await
    }
}

fn attacker(
    st: Arc<Mutex<St>>,
    victim: Side,
    role: Role,
    n: u32,
    guess: &str,
    rx: UnboundedReceiver<Vec<u8>>,
    tx: UnboundedSender<Vec<u8>>,
) {
    let code = Code::parse(guess).expect("a guess the test wrote");
    assert_eq!(code.n, n);
    tokio::spawn(async move {
        let me = Hello {
            key: PublicKey([9; 32]),
            name: "mallory".into(),
        };
        let clock = Clock::new();
        let timeouts = Timeouts::default();
        let mut w = Chan { rx, tx };
        let r = exchange(
            &mut w,
            Params {
                role,
                n,
                code: &code,
                me: &me,
                deadline: clock.now() + Duration::from_secs(600),
                clock: &clock,
                timeouts: &timeouts,
            },
            |_, _| Ok(()),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.message);
        st.lock().unwrap().attacks.push((victim, r));
    });
}

/// `Claim{n}` of the honest hub, with the knobs that change it. Ok(true): the mailbox was expired at once.
fn claim(
    st: &Arc<Mutex<St>>,
    knobs: &Knobs,
    n: u32,
    tx: &UnboundedSender<Vec<u8>>,
) -> Result<bool, u8> {
    let mut g = st.lock().unwrap();
    let (a_out, b_out) = match g.boxes.get_mut(&n) {
        None => return Err(reason::UNKNOWN),
        Some(mb) if mb.out[1].is_some() => return Err(reason::FULL),
        Some(mb) => {
            mb.out[1] = Some(tx.clone());
            mb.joined = true;
            let a = mb.out[0].clone().unwrap();
            let _ = a.send(Frame::Joined.encode());
            (a, tx.clone())
        }
    };
    if knobs.expire_on_join {
        let _ = a_out.send(Frame::Close(reason::EXPIRED).encode());
        let _ = b_out.send(Frame::Close(reason::EXPIRED).encode());
        g.boxes.remove(&n);
        g.retired.insert(n);
        return Ok(true);
    }
    if let Some((g1, g2)) = knobs.split.clone() {
        let (ta, ra) = unbounded_channel();
        let (tb, rb) = unbounded_channel();
        // A's messages go to the attacker claimer, B's to the attacker opener
        g.boxes.get_mut(&n).unwrap().tap = [Some(ta), Some(tb)];
        drop(g);
        attacker(st.clone(), Side::A, Role::Claimer, n, &g1, ra, a_out);
        attacker(st.clone(), Side::B, Role::Opener, n, &g2, rb, b_out);
    }
    Ok(false)
}
