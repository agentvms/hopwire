// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! One authenticated connection carrying many named streams.
//!
//! - Two outbound lanes, both bounded: `control` is always drained first and bulk data is cut into
//!   frames of at most `MAX_CHUNK`, so a control message waits behind at most one bulk frame.
//! - Many streams share the connection, each frame tagged with its stream id. A stream's frames
//!   (data and the close marker) travel in one lane in order.
//! - Flow control is credit based: a sender may have `WINDOW` bytes outstanding per stream and
//!   waits on a semaphore; the receiver returns credit as the application reads. A slow reader
//!   pauses its sender, memory stays bounded, and nothing polls.
//! - Liveness: pings both ways; silence past the timeout closes the session.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use snow::StatelessTransportState;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch, Notify, Semaphore};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::error::{Error, Result};
use crate::frame::{Frame, MAX_CHUNK};
use crate::keys::PublicKey;
use crate::registry::Registry;

/// Bytes a sender may have outstanding on one stream.
pub const WINDOW: usize = 4 * 1024 * 1024;
const LANE_DEPTH: usize = 8;
const TAG: usize = 16;

#[derive(Debug, Clone, Copy)]
pub struct Liveness {
    pub interval: Duration,
    pub timeout: Duration,
}

impl Default for Liveness {
    fn default() -> Self {
        Liveness {
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(30),
        }
    }
}

/// Which way a session's bytes travel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    /// Through the platform's front door (step 1).
    Platform,
    /// Straight between the two programs over UDP/QUIC (step 2).
    Direct,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Route::Platform => "platform",
            Route::Direct => "direct",
        }
    }
}

/// What a session has moved on the wire so far: the encrypted frames it wrote and read, framing and the 16-byte tag included
/// (nothing of the layers below: WebSocket, TLS, QUIC or IP headers). Counted per session, from zero when it starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counters {
    pub sent: u64,
    pub received: u64,
}

/// The two addresses a session runs between, when the program that made it can name them: this side's, and the other end's
/// (the hub or the platform's front door for a relayed session, the peer for a direct one).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Addrs {
    pub local: Option<SocketAddr>,
    pub remote: Option<SocketAddr>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Initiator,
    Responder,
}

struct Slot {
    tx: mpsc::UnboundedSender<Bytes>,
    window: Arc<Semaphore>,
}

pub(crate) struct Shared {
    remote: PublicKey,
    route: Route,
    ctl: mpsc::Sender<Frame>,
    bulk: mpsc::Sender<Frame>,
    streams: Mutex<HashMap<u32, Slot>>,
    next_id: AtomicU32,
    closed: watch::Sender<bool>,
    going_away: Mutex<bool>,
    registry: Arc<Registry>,
    last_rx: Mutex<Instant>,
    sent: AtomicU64,
    received: AtomicU64,
    addrs: Addrs,
    started: Instant,
}

impl Shared {
    fn lane(&self, control: bool) -> &mpsc::Sender<Frame> {
        if control {
            &self.ctl
        } else {
            &self.bulk
        }
    }

    fn shut(&self) {
        let _ = self.closed.send(true);
        let mut m = self.streams.lock().unwrap();
        for (_, s) in m.drain() {
            s.window.close();
        }
    }
}

#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<Shared>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session(remote {})", self.inner.remote)
    }
}

pub(crate) struct Params {
    pub transport: Arc<StatelessTransportState>,
    pub role: Role,
    pub route: Route,
    pub remote: PublicKey,
    pub registry: Arc<Registry>,
    pub liveness: Liveness,
    /// Called every liveness interval; false closes the session (a revoked device).
    pub keep: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    pub on_close: Option<Arc<Notify>>,
    pub addrs: Addrs,
}

impl Session {
    pub fn remote_key(&self) -> PublicKey {
        self.inner.remote
    }

    pub fn route(&self) -> Route {
        self.inner.route
    }

    pub fn is_closed(&self) -> bool {
        *self.inner.closed.borrow()
    }

    /// Bytes this session has sent and received so far (see [`Counters`]); a new session starts at zero.
    pub fn counters(&self) -> Counters {
        Counters {
            sent: self.inner.sent.load(Ordering::Relaxed),
            received: self.inner.received.load(Ordering::Relaxed),
        }
    }

    /// The addresses this session runs between (either may be unknown).
    pub fn addrs(&self) -> Addrs {
        self.inner.addrs
    }

    /// How long this session has been up.
    pub fn age(&self) -> Duration {
        self.inner.started.elapsed()
    }

    /// Resolves when the session has ended.
    pub async fn closed(&self) {
        let mut rx = self.inner.closed.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }

    /// Handles on the session's shared state, tasks included. For teardown tests only.
    #[doc(hidden)]
    pub fn live_refs(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    pub fn open_streams(&self) -> usize {
        self.inner.streams.lock().unwrap().len()
    }

    /// True when the peer said goodbye on purpose before the session ended.
    pub fn peer_left_on_purpose(&self) -> bool {
        *self.inner.going_away.lock().unwrap()
    }

    /// End the session now, without a goodbye: every stream ends and nothing more is sent or read. For a peer that is
    /// no longer allowed: the other side finds out at its next request.
    pub fn close(&self) {
        self.inner.shut();
    }

    /// Leave cleanly: tell the peer, then close.
    pub async fn going_away(&self) {
        let _ = self.inner.ctl.send(Frame::GoingAway).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.closed()).await;
        self.inner.shut();
    }

    /// Open a stream on a named channel. `control` puts its sends on the priority lane.
    pub async fn open(&self, channel: &str, control: bool) -> Result<Stream> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        let id = self.inner.next_id.fetch_add(2, Ordering::Relaxed);
        let stream = self.make_stream(id, control);
        self.inner
            .lane(control)
            .send(Frame::Open {
                stream: id,
                channel: channel.to_string(),
                control,
            })
            .await
            .map_err(|_| Error::Closed)?;
        Ok(stream)
    }

    fn make_stream(&self, id: u32, control: bool) -> Stream {
        let (tx, rx) = mpsc::unbounded_channel();
        let window = Arc::new(Semaphore::new(WINDOW));
        self.inner.streams.lock().unwrap().insert(
            id,
            Slot {
                tx,
                window: window.clone(),
            },
        );
        if self.is_closed() {
            self.inner.streams.lock().unwrap().remove(&id);
            window.close();
        }
        Stream {
            id,
            control,
            shared: self.inner.clone(),
            rx,
            window,
            consumed: 0,
            closed: false,
        }
    }
}

pub struct Stream {
    id: u32,
    control: bool,
    shared: Arc<Shared>,
    rx: mpsc::UnboundedReceiver<Bytes>,
    window: Arc<Semaphore>,
    consumed: usize,
    closed: bool,
}

impl Stream {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The session this stream belongs to.
    pub fn session(&self) -> Session {
        Session {
            inner: self.shared.clone(),
        }
    }

    pub fn remote_key(&self) -> PublicKey {
        self.shared.remote
    }

    /// The route of the session this stream lives on.
    pub fn route(&self) -> Route {
        self.shared.route
    }

    /// A handle that can end this one stream from another task, while whoever holds the stream goes on using it
    /// (its reads then end and its sends fail). The session and its other streams are not touched.
    pub fn closer(&self) -> StreamCloser {
        StreamCloser {
            id: self.id,
            control: self.control,
            shared: self.shared.clone(),
        }
    }

    /// Send bytes. Waits (without polling) while the peer has not read enough.
    pub async fn send(&self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(MAX_CHUNK) {
            let permit = self
                .window
                .acquire_many(chunk.len() as u32)
                .await
                .map_err(|_| Error::Closed)?;
            permit.forget();
            self.shared
                .lane(self.control)
                .send(Frame::Data {
                    stream: self.id,
                    data: Bytes::copy_from_slice(chunk),
                })
                .await
                .map_err(|_| Error::Closed)?;
        }
        Ok(())
    }

    /// Next chunk from the peer, or `None` once the peer closed and everything was read.
    pub async fn recv(&mut self) -> Option<Bytes> {
        let b = self.rx.recv().await?;
        self.consumed += b.len();
        if self.consumed >= WINDOW / 4 || self.rx.is_empty() {
            let n = std::mem::take(&mut self.consumed) as u32;
            // Credit is tiny and rides the control lane so it never waits behind bulk.
            let _ = self
                .shared
                .ctl
                .send(Frame::Credit {
                    stream: self.id,
                    bytes: n,
                })
                .await;
        }
        Some(b)
    }

    /// True when the session this stream lives on ended because the peer said goodbye on purpose
    /// (a stop or restart), not because the connection failed.
    pub fn peer_left_on_purpose(&self) -> bool {
        *self.shared.going_away.lock().unwrap()
    }

    /// Split into a sending half and a receiving half that can live in different tasks. Reading
    /// keeps returning credit while the sending half waits for some; dropping (or closing) the
    /// sending half closes the stream.
    pub fn split(mut self) -> (StreamTx, StreamRx) {
        let shared = self.shared.clone();
        let (id, control) = (self.id, self.control);
        let window = self.window.clone();
        let rx = std::mem::replace(&mut self.rx, mpsc::unbounded_channel().1);
        self.closed = true; // the halves own the close now; `Drop` for `self` does nothing
        let tx = StreamTx {
            id,
            control,
            shared: shared.clone(),
            window,
            closed: false,
        };
        let rx = StreamRx {
            id,
            shared,
            rx,
            consumed: 0,
        };
        (tx, rx)
    }

    /// Close after everything sent so far (the marker follows the data in the same lane).
    pub async fn close(mut self) {
        self.closed = true;
        self.shared.streams.lock().unwrap().remove(&self.id);
        let _ = self
            .shared
            .lane(self.control)
            .send(Frame::Close { stream: self.id })
            .await;
    }
}

/// Ends one stream from outside (see [`Stream::closer`]).
#[derive(Clone)]
pub struct StreamCloser {
    id: u32,
    control: bool,
    shared: Arc<Shared>,
}

impl StreamCloser {
    /// Is the stream still open on its session?
    pub fn is_open(&self) -> bool {
        self.shared.streams.lock().unwrap().contains_key(&self.id)
    }

    /// End the stream now: its holder's reads end and sends fail, and the other side is told it closed.
    pub async fn close(&self) {
        let slot = self.shared.streams.lock().unwrap().remove(&self.id);
        let Some(slot) = slot else { return };
        slot.window.close();
        let _ = self
            .shared
            .lane(self.control)
            .send(Frame::Close { stream: self.id })
            .await;
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let removed = self.shared.streams.lock().unwrap().remove(&self.id);
        if removed.is_none() {
            return; // the peer closed it first
        }
        let lane = self.shared.lane(self.control).clone();
        let frame = Frame::Close { stream: self.id };
        if lane.try_send(frame.clone()).is_err() {
            if let Ok(h) = tokio::runtime::Handle::try_current() {
                h.spawn(async move {
                    let _ = lane.send(frame).await;
                });
            }
        }
    }
}

/// Sending half of a split stream. Dropping it closes the stream.
pub struct StreamTx {
    id: u32,
    control: bool,
    shared: Arc<Shared>,
    window: Arc<Semaphore>,
    closed: bool,
}

impl StreamTx {
    /// Send bytes. Waits (without polling) while the peer has not read enough.
    pub async fn send(&self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(MAX_CHUNK) {
            let permit = self
                .window
                .acquire_many(chunk.len() as u32)
                .await
                .map_err(|_| Error::Closed)?;
            permit.forget();
            self.shared
                .lane(self.control)
                .send(Frame::Data {
                    stream: self.id,
                    data: Bytes::copy_from_slice(chunk),
                })
                .await
                .map_err(|_| Error::Closed)?;
        }
        Ok(())
    }

    pub fn peer_left_on_purpose(&self) -> bool {
        *self.shared.going_away.lock().unwrap()
    }

    /// Close after everything sent so far.
    pub async fn close(mut self) {
        self.closed = true;
        self.shared.streams.lock().unwrap().remove(&self.id);
        let _ = self
            .shared
            .lane(self.control)
            .send(Frame::Close { stream: self.id })
            .await;
    }
}

impl Drop for StreamTx {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let removed = self.shared.streams.lock().unwrap().remove(&self.id);
        if removed.is_none() {
            return;
        }
        let lane = self.shared.lane(self.control).clone();
        let frame = Frame::Close { stream: self.id };
        if lane.try_send(frame.clone()).is_err() {
            if let Ok(h) = tokio::runtime::Handle::try_current() {
                h.spawn(async move {
                    let _ = lane.send(frame).await;
                });
            }
        }
    }
}

/// Returns flow-control credit to the peer for bytes the owner has finished with.
#[derive(Clone)]
pub struct Credit {
    id: u32,
    shared: Arc<Shared>,
}

impl Credit {
    pub async fn grant(&self, bytes: u32) {
        if bytes == 0 {
            return;
        }
        // Credit is tiny and rides the control lane so it never waits behind bulk.
        let _ = self
            .shared
            .ctl
            .send(Frame::Credit {
                stream: self.id,
                bytes,
            })
            .await;
    }
}

/// Receiving half of a split stream.
pub struct StreamRx {
    id: u32,
    shared: Arc<Shared>,
    rx: mpsc::UnboundedReceiver<Bytes>,
    consumed: usize,
}

impl StreamRx {
    /// Next chunk from the peer, or `None` once the peer closed and everything was read.
    pub async fn recv(&mut self) -> Option<Bytes> {
        let b = self.rx.recv().await?;
        self.consumed += b.len();
        if self.consumed >= WINDOW / 4 || self.rx.is_empty() {
            let n = std::mem::take(&mut self.consumed) as u32;
            self.credit().grant(n).await;
        }
        Some(b)
    }

    /// Like `recv`, but returns no credit: the caller grants it (with `credit()`) once it has
    /// really used the bytes, so a slow consumer slows the peer instead of buffering without
    /// bound, and still sees the stream close.
    pub async fn recv_held(&mut self) -> Option<Bytes> {
        self.rx.recv().await
    }

    /// A handle that returns credit for bytes taken with `recv_held`.
    pub fn credit(&self) -> Credit {
        Credit {
            id: self.id,
            shared: self.shared.clone(),
        }
    }

    pub fn peer_left_on_purpose(&self) -> bool {
        *self.shared.going_away.lock().unwrap()
    }
}

/// A byte stream a connection can run over: a TCP socket, a TLS stream, or whatever a `Dialer` makes.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type BoxIo = Box<dyn Io>;

pub(crate) fn spawn(ws: WebSocketStream<BoxIo>, p: Params) -> Session {
    let (ctl_tx, mut ctl_rx) = mpsc::channel::<Frame>(LANE_DEPTH);
    let (bulk_tx, mut bulk_rx) = mpsc::channel::<Frame>(LANE_DEPTH);
    let (closed, _) = watch::channel(false);
    let first = if p.role == Role::Initiator { 1 } else { 2 };
    let shared = Arc::new(Shared {
        remote: p.remote,
        route: p.route,
        ctl: ctl_tx,
        bulk: bulk_tx,
        streams: Mutex::new(HashMap::new()),
        next_id: AtomicU32::new(first),
        closed,
        going_away: Mutex::new(false),
        registry: p.registry.clone(),
        last_rx: Mutex::new(Instant::now()),
        sent: AtomicU64::new(0),
        received: AtomicU64::new(0),
        addrs: p.addrs,
        started: Instant::now(),
    });
    let session = Session {
        inner: shared.clone(),
    };
    let (mut sink, mut source) = ws.split();

    // Writer: control first, then bulk. The responder already used nonce 0 for its accept.
    let t = p.transport.clone();
    let sh = shared.clone();
    let writer = tokio::spawn(async move {
        let mut nonce: u64 = if p.role == Role::Responder { 1 } else { 0 };
        loop {
            let Some(frame) = next_frame(&mut ctl_rx, &mut bulk_rx).await else {
                break;
            };
            let plain = frame.encode();
            let mut out = vec![0u8; plain.len() + TAG];
            let Ok(n) = t.write_message(nonce, &plain, &mut out) else {
                break;
            };
            nonce += 1;
            out.truncate(n);
            sh.sent.fetch_add(n as u64, Ordering::Relaxed);
            if sink.send(Message::Binary(out.into())).await.is_err() {
                break;
            }
            if frame == Frame::GoingAway {
                let _ = sink.close().await;
                // We are the one leaving. Closing a QUIC connection or resetting a socket at once can throw away
                // the goodbye before the peer reads it; wait until the peer has closed too (our reader ends),
                // at most a moment.
                let mut closed = sh.closed.subscribe();
                let _ =
                    tokio::time::timeout(Duration::from_millis(300), closed.wait_for(|c| *c)).await;
                sh.shut();
                return;
            }
        }
        // The socket failed under a write (often because the peer closed on purpose and reset it). Frames it
        // sent before closing, its goodbye among them, may still be waiting to be read: give the reader a moment
        // to get through them before the session is declared over. A reader that ends sooner shuts it at once.
        tokio::time::sleep(Duration::from_secs(1)).await;
        sh.shut();
    });

    // Reader.
    let t = p.transport.clone();
    let sh = shared.clone();
    let sess = session.clone();
    let reader = tokio::spawn(async move {
        let mut nonce: u64 = if p.role == Role::Initiator { 1 } else { 0 };
        while let Some(msg) = source.next().await {
            let data = match msg {
                Ok(Message::Binary(b)) => b,
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            let mut plain = vec![0u8; data.len()];
            let Ok(n) = t.read_message(nonce, &data, &mut plain) else {
                break; // not from our peer: drop the connection
            };
            nonce += 1;
            sh.received.fetch_add(data.len() as u64, Ordering::Relaxed);
            let Ok(frame) = Frame::decode(&plain[..n]) else {
                break;
            };
            *sh.last_rx.lock().unwrap() = Instant::now();
            if !dispatch(&sess, frame).await {
                break;
            }
        }
        sh.shut();
    });

    // Liveness and revocation check.
    let sh = shared.clone();
    let liveness = p.liveness;
    let keep = p.keep.clone();
    let ticker = tokio::spawn(async move {
        let ping = AtomicU64::new(0);
        let mut tick = tokio::time::interval(liveness.interval);
        tick.tick().await;
        loop {
            tick.tick().await;
            let quiet = sh.last_rx.lock().unwrap().elapsed();
            if quiet > liveness.timeout {
                break;
            }
            if let Some(k) = &keep {
                if !k() {
                    let _ = sh.ctl.send(Frame::GoingAway).await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    break;
                }
            }
            if sh
                .ctl
                .try_send(Frame::Ping(ping.fetch_add(1, Ordering::Relaxed)))
                .is_err()
            {
                // lane full: the writer is stuck on a dead socket; the quiet timer decides
            }
        }
        sh.shut();
    });

    // Tear everything down once the session is over.
    let sh = shared.clone();
    let on_close = p.on_close.clone();
    tokio::spawn(async move {
        let mut rx = sh.closed.subscribe();
        let _ = rx.wait_for(|c| *c).await;
        // give the writer a moment to flush a GoingAway, then stop the tasks
        let mut writer = writer;
        if tokio::time::timeout(Duration::from_millis(300), &mut writer)
            .await
            .is_err()
        {
            // still blocked (silent peer): cancel it, it holds the session's lanes
            writer.abort();
            let _ = writer.await;
        }
        reader.abort();
        ticker.abort();
        if let Some(n) = on_close {
            n.notify_waiters();
            n.notify_one();
        }
    });
    session
}

/// The writer's choice: control frames always go before bulk ones.
async fn next_frame(
    ctl: &mut mpsc::Receiver<Frame>,
    bulk: &mut mpsc::Receiver<Frame>,
) -> Option<Frame> {
    tokio::select! {
        biased;
        f = ctl.recv() => f,
        f = bulk.recv() => f,
    }
}

/// Handle one inbound frame. False ends the session.
async fn dispatch(s: &Session, frame: Frame) -> bool {
    let sh = &s.inner;
    match frame {
        Frame::Ping(n) => {
            let _ = sh.ctl.send(Frame::Pong(n)).await;
        }
        Frame::Pong(_) => {}
        Frame::GoingAway => {
            *sh.going_away.lock().unwrap() = true;
            return false;
        }
        Frame::Open {
            stream,
            channel,
            control,
        } => match sh.registry.handler(&channel) {
            Some(h) => {
                let st = s.make_stream(stream, control);
                h(st);
            }
            None => {
                let _ = sh.lane(control).send(Frame::Close { stream }).await;
            }
        },
        Frame::Data { stream, data } => {
            let tx = sh
                .streams
                .lock()
                .unwrap()
                .get(&stream)
                .map(|s| s.tx.clone());
            if let Some(tx) = tx {
                let _ = tx.send(data);
            }
        }
        Frame::Credit { stream, bytes } => {
            let w = sh
                .streams
                .lock()
                .unwrap()
                .get(&stream)
                .map(|s| s.window.clone());
            if let Some(w) = w {
                w.add_permits(bytes as usize);
            }
        }
        Frame::Close { stream } => {
            let slot = sh.streams.lock().unwrap().remove(&stream);
            if let Some(slot) = slot {
                slot.window.close();
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn control_frames_jump_the_bulk_queue() {
        let (ctl_tx, mut ctl) = mpsc::channel(LANE_DEPTH);
        let (bulk_tx, mut bulk) = mpsc::channel(LANE_DEPTH);
        for i in 0..LANE_DEPTH as u32 {
            bulk_tx
                .send(Frame::Data {
                    stream: i,
                    data: Bytes::from_static(b"bulk"),
                })
                .await
                .unwrap();
        }
        ctl_tx.send(Frame::Ping(7)).await.unwrap();
        assert_eq!(next_frame(&mut ctl, &mut bulk).await, Some(Frame::Ping(7)));
        assert!(matches!(
            next_frame(&mut ctl, &mut bulk).await,
            Some(Frame::Data { .. })
        ));
        ctl_tx.send(Frame::Pong(8)).await.unwrap();
        assert_eq!(next_frame(&mut ctl, &mut bulk).await, Some(Frame::Pong(8)));
    }
}
