// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Machine side. Two ways to be reached, both ending in the same Noise handshake that accepts only devices on the allow list:
//!
//! - `Server::bind`: listen on loopback only (the platform's tunnel carries requests to this port).
//! - `Server::host`: listen on nothing. Dial out to a relay hub (`crate::relay`, `docs/hub.md`), present the id of each allowed
//!   device and wait; when that device arrives the hub joins the two connections and the handshake runs on it as on any other.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use rand::RngExt;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::answer::{AnswerTable, Neutral};
use crate::dial::Dialer;
use crate::error::{Error, Result};
use crate::keys::{KeyPair, PublicKey};
use crate::noise;
use crate::registry::Registry;
use crate::relay::{RelayDialer, RendezvousId, Side};
use crate::session::{spawn, Addrs, BoxIo, Liveness, Params, Role, Route, Stream};
use crate::set::SessionSet;

pub type Allow = Arc<dyn Fn(&PublicKey) -> bool + Send + Sync>;

/// How a hosted server reaches its hub.
#[derive(Clone)]
pub struct HostConfig {
    /// The hub's address: `wss://<hub>` (`ws://` on loopback in tests).
    pub hub: String,
    /// The ids to wait under: one per device that may connect (`RendezvousId::derive` of the machine key and the device key).
    /// Asked again every `reconcile` and on `Server::refresh_hosts`, so a device added or removed is followed.
    pub ids: Arc<dyn Fn() -> Vec<RendezvousId> + Send + Sync>,
    /// Waiting connections kept at the hub per id (one session each; the computer's pool is three).
    pub waiting: usize,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// How long one dial may take.
    pub connect_timeout: Duration,
    /// How long a waiting connection may hear nothing from the hub (it pings every minute or so) before it is dropped and remade.
    pub silence: Duration,
    /// How often `ids` is asked again.
    pub reconcile: Duration,
    pub answers: &'static dyn AnswerTable,
}

impl HostConfig {
    pub fn new(
        hub: impl Into<String>,
        ids: impl Fn() -> Vec<RendezvousId> + Send + Sync + 'static,
    ) -> HostConfig {
        HostConfig {
            hub: hub.into(),
            ids: Arc::new(ids),
            waiting: 3,
            backoff_min: Duration::from_millis(500),
            backoff_max: Duration::from_secs(60),
            connect_timeout: crate::dial::CONNECT_TIMEOUT,
            silence: Duration::from_secs(200),
            reconcile: Duration::from_secs(5),
            answers: &Neutral,
        }
    }
}

/// What every accepted connection needs, whichever way it arrived.
#[derive(Clone)]
struct Accept {
    key: KeyPair,
    allow: Allow,
    registry: Arc<Registry>,
    set: SessionSet,
    liveness: Liveness,
    closed: Arc<Notify>,
}

impl Accept {
    /// Run the handshake on `ws` (its first message already read, when `first` is given) and, for an allowed device, start a session.
    async fn serve(
        &self,
        mut ws: WebSocketStream<BoxIo>,
        first: Option<Vec<u8>>,
        addrs: Addrs,
    ) -> Result<()> {
        let a = self.allow.clone();
        let est = match first {
            Some(m1) => noise::respond_first(&mut ws, &self.key, &*a, m1).await,
            None => noise::respond(&mut ws, &self.key, &*a).await,
        }?; // wrong or unknown device: nothing opens, nothing is served
        let remote = est.remote;
        let allow = self.allow.clone();
        let keep: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || allow(&remote));
        let s = spawn(
            ws,
            Params {
                transport: est.transport,
                role: Role::Responder,
                route: Route::Platform,
                remote,
                registry: self.registry.clone(),
                liveness: self.liveness,
                keep: Some(keep),
                on_close: Some(self.closed.clone()),
                addrs,
            },
        );
        self.set.add(s.clone());
        self.registry.run_hooks(&s);
        Ok(())
    }
}

pub struct Server {
    pub registry: Arc<Registry>,
    set: SessionSet,
    addr: Option<SocketAddr>,
    key: KeyPair,
    allow: Allow,
    refresh: Arc<Notify>,
    task: JoinHandle<()>,
    /// Tasks that live exactly as long as this server (see `attach`).
    attached: std::sync::Mutex<Vec<JoinHandle<()>>>,
}

impl Server {
    /// Bind `127.0.0.1:port` (0 = any free port). Never binds anything else.
    pub async fn bind(
        port: u16,
        key: KeyPair,
        allow: Allow,
        registry: Arc<Registry>,
        liveness: Liveness,
    ) -> std::io::Result<Server> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let set = SessionSet::default();
        let acc = Accept {
            key: key.clone(),
            allow: allow.clone(),
            registry: registry.clone(),
            set: set.clone(),
            liveness,
            closed: Arc::new(Notify::new()),
        };
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                let _ = tcp.set_nodelay(true);
                let addrs = Addrs {
                    local: tcp.local_addr().ok(),
                    remote: tcp.peer_addr().ok(),
                };
                let acc = acc.clone();
                tokio::spawn(async move {
                    let io: BoxIo = Box::new(tcp);
                    let Ok(ws) = tokio_tungstenite::accept_async(io).await else {
                        return;
                    };
                    let _ = acc.serve(ws, None, addrs).await;
                });
            }
        });
        Ok(Server {
            registry,
            set,
            addr: Some(addr),
            key,
            allow,
            refresh: Arc::new(Notify::new()),
            task,
            attached: Default::default(),
        })
    }

    /// Listen on nothing: dial out to a hub and wait under the id of each allowed device (`HostConfig`). Everything above the
    /// pipe (sessions, direct-route introduction, handlers) is the same as for `bind`.
    pub fn host(
        cfg: HostConfig,
        key: KeyPair,
        allow: Allow,
        registry: Arc<Registry>,
        liveness: Liveness,
    ) -> Server {
        let set = SessionSet::default();
        let refresh = Arc::new(Notify::new());
        let acc = Accept {
            key: key.clone(),
            allow: allow.clone(),
            registry: registry.clone(),
            set: set.clone(),
            liveness,
            closed: Arc::new(Notify::new()),
        };
        let task = tokio::spawn(host_supervisor(cfg, acc, refresh.clone()));
        Server {
            registry,
            set,
            addr: None,
            key,
            allow,
            refresh,
            task,
            attached: Default::default(),
        }
    }

    /// Tie a task to this server's life: it is stopped when the server is dropped.
    pub fn attach(&self, task: JoinHandle<()>) {
        self.attached.lock().unwrap().push(task);
    }

    /// Answer direct-route introductions from signed-in devices. Nothing listens until one asks;
    /// each attempt opens a UDP socket for that one peer and closes it again (`docs/direct.md`).
    pub fn enable_direct(&self, cfg: crate::direct::DirectConfig) -> crate::direct::DirectServer {
        crate::direct::serve(
            &self.registry,
            self.set.clone(),
            self.key.clone(),
            self.allow.clone(),
            cfg,
        )
    }

    /// The address actually bound (always loopback). A hosted server (`Server::host`) listens on nothing: this is `127.0.0.1:0`.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr.unwrap_or(([127, 0, 0, 1], 0).into())
    }

    /// Whether this server listens at all (`false` for `Server::host`).
    pub fn is_listening(&self) -> bool {
        self.addr.is_some()
    }

    /// A hosted server: ask for the ids again now (a device was added or removed). Nothing for a bound one.
    pub fn refresh_hosts(&self) {
        self.refresh.notify_one();
    }

    pub fn sessions(&self) -> &SessionSet {
        &self.set
    }

    /// Open a stream toward the connected computer; `Err(Offline)` at once when none is attached.
    pub async fn open(&self, channel: &str, control: bool) -> Result<Stream> {
        self.set.open(channel, control).await
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        for t in self.attached.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Keeps `waiting` connections open at the hub per id, and follows the list of ids.
async fn host_supervisor(cfg: HostConfig, acc: Accept, refresh: Arc<Notify>) {
    let mut slots: HashMap<RendezvousId, Vec<AbortOnDrop>> = HashMap::new();
    loop {
        let want: HashSet<RendezvousId> = (cfg.ids)().into_iter().collect();
        slots.retain(|id, _| want.contains(id));
        for id in want {
            slots.entry(id.clone()).or_insert_with(|| {
                (0..cfg.waiting.max(1))
                    .map(|_| {
                        AbortOnDrop(tokio::spawn(host_slot(
                            cfg.clone(),
                            id.clone(),
                            acc.clone(),
                        )))
                    })
                    .collect()
            });
        }
        tokio::select! {
            _ = tokio::time::sleep(cfg.reconcile) => {}
            _ = refresh.notified() => {}
        }
    }
}

fn jitter(d: Duration) -> Duration {
    d.mul_f64(rand::rng().random_range(0.5..1.0))
}

/// One waiting connection, for ever: dial, wait cheaply, hand the arrival to the handshake, dial again at once.
/// One attempt at a time; every wait has a deadline (the dial, the silence of the hub, the handshake).
async fn host_slot(cfg: HostConfig, id: RendezvousId, acc: Accept) {
    let dialer = RelayDialer::new(&cfg.hub, &id, Side::Host, cfg.answers);
    let mut backoff = cfg.backoff_min;
    loop {
        let began = tokio::time::Instant::now();
        let outcome = async {
            let mut ws = dialer.dial(cfg.connect_timeout).await?;
            let first = wait_for_arrival(&mut ws, cfg.silence).await?;
            acc.serve(ws, Some(first), dialer.addrs()).await
        }
        .await;
        match outcome {
            Ok(()) => backoff = cfg.backoff_min,
            Err(_) => {
                // A connection that waited a good while and was then closed by the hub is not a failure to back off from.
                if began.elapsed() > Duration::from_secs(5) {
                    backoff = cfg.backoff_min;
                }
                tokio::time::sleep(jitter(backoff)).await;
                backoff = (backoff * 2).min(cfg.backoff_max);
            }
        }
    }
}

/// Wait for the first handshake message of whoever the hub joined to this connection. The hub pings now and then; hearing
/// nothing at all for `silence` means the connection is dead.
async fn wait_for_arrival(ws: &mut WebSocketStream<BoxIo>, silence: Duration) -> Result<Vec<u8>> {
    loop {
        match tokio::time::timeout(silence, ws.next()).await {
            Err(_) => return Err(Error::Timeout),
            Ok(Some(Ok(Message::Binary(b)))) => return Ok(b.to_vec()),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            Ok(Some(Ok(_))) | Ok(None) => return Err(Error::Closed),
            Ok(Some(Err(e))) => return Err(Error::Connect(e.to_string())),
        }
    }
}
