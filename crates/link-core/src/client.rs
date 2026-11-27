// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Person side: dial out, keep a small pool of sessions up for ever.
//!
//! One connection attempt at a time, jittered exponential backoff, no end. Handlers and hooks live
//! in the registry, so they apply to every new session. State changes are pushed on a watch
//! channel: "tell me when the machine comes online" is `wait_online`, not a poll.

use std::sync::Arc;
use std::time::Duration;

use rand::RngExt;
use tokio::sync::{watch, Notify};

use crate::answer::{AnswerTable, Neutral};
use crate::dial::{Dialer, WsDialer};
use crate::direct::{self, DirectConfig, RouteInfo};
use crate::error::{Error, Result};
use crate::keys::{KeyPair, PublicKey, Secret};
use crate::noise;
use crate::registry::Registry;
use crate::session::{spawn, Liveness, Params, Role, Route, Stream};
use crate::set::SessionSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Connecting,
    Online,
    /// Not connected; the reason is safe to show (never a credential).
    Offline(String),
    /// The front door says the machine is not there now (503). A later attempt may find it, so retries are rare.
    Unavailable,
    /// The machine's address answers 404. Not proof it is gone: the caller asks whoever runs the front door.
    AddressUnknown,
    /// The machine's address sends the caller somewhere else (30x): the same for running, stopped and
    /// deleted machines. The caller asks whoever runs the front door.
    Redirected,
    /// The front door refused this computer's sign-in (401/403): revoked, expired or never given.
    Refused,
    /// Nothing answered within the connect timeout.
    NoAnswer,
}

#[derive(Clone)]
pub struct ClientConfig {
    /// `wss://<machine sync address>` (or `ws://` on loopback in tests). Used by the default route (`WsDialer`).
    pub url: String,
    /// How a connection to the far end is made. `None`: the TLS WebSocket route to `url` with `credential`.
    pub dialer: Option<Arc<dyn Dialer>>,
    /// The words and statuses of the dial answers (`Neutral` unless the program brings its own).
    pub answers: &'static dyn AnswerTable,
    pub credential: Option<Secret>,
    pub device_key: KeyPair,
    /// The machine's key pinned at pairing. `None` only while pairing.
    pub machine_key: Option<PublicKey>,
    pub pool_size: usize,
    pub liveness: Liveness,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// Attempts on an unavailable machine before pausing (each attempt asks again).
    pub unavailable_attempts: u32,
    /// How long to pause after `unavailable_attempts` answers of "not available"; `kick` ends the pause early.
    pub unavailable_pause: Duration,
    /// Try for a direct route to the machine while the platform route is up. `None`: platform only.
    pub direct: Option<DirectConfig>,
    /// How long one attempt may wait for an answer before it counts as "no answer".
    pub connect_timeout: Duration,
}

impl ClientConfig {
    pub fn new(url: impl Into<String>, device_key: KeyPair) -> ClientConfig {
        ClientConfig {
            url: url.into(),
            dialer: None,
            answers: &Neutral,
            credential: None,
            device_key,
            machine_key: None,
            pool_size: 3,
            liveness: Liveness::default(),
            backoff_min: Duration::from_millis(500),
            backoff_max: Duration::from_secs(60),
            unavailable_attempts: 3,
            unavailable_pause: Duration::from_secs(30 * 60),
            direct: None,
            connect_timeout: crate::dial::CONNECT_TIMEOUT,
        }
    }
}

pub struct Client {
    pub registry: Arc<Registry>,
    answers: &'static dyn AnswerTable,
    set: SessionSet,
    state: watch::Receiver<LinkState>,
    kick: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
    direct_task: Option<tokio::task::JoinHandle<()>>,
    route: watch::Receiver<RouteInfo>,
    /// Keeps the route channel open when there is no direct supervisor to own the sender.
    _route_tx: watch::Sender<RouteInfo>,
}

impl Client {
    pub fn start(cfg: ClientConfig, registry: Arc<Registry>) -> Client {
        let set = SessionSet::default();
        let (state_tx, state) = watch::channel(LinkState::Connecting);
        let kick = Arc::new(Notify::new());
        let (route_tx, route) = watch::channel(RouteInfo::platform());
        let direct_task = cfg.direct.clone().map(|d| {
            tokio::spawn(direct::run_client(direct::Run {
                cfg: d,
                key: cfg.device_key.clone(),
                machine_key: cfg.machine_key,
                registry: registry.clone(),
                set: set.clone(),
                state: state.clone(),
                info: route_tx.clone(),
            }))
        });
        let answers = cfg.answers;
        let task = tokio::spawn(supervise(
            cfg,
            registry.clone(),
            set.clone(),
            state_tx,
            kick.clone(),
        ));
        Client {
            registry,
            answers,
            set,
            state,
            kick,
            task,
            direct_task,
            route,
            _route_tx: route_tx,
        }
    }

    /// The words and statuses of the dial answers this client was started with.
    pub fn answers(&self) -> &'static dyn AnswerTable {
        self.answers
    }

    pub fn state(&self) -> LinkState {
        self.state.borrow().clone()
    }

    /// Which route new streams take (`direct` once a direct session is up, else `platform`).
    pub fn route(&self) -> RouteInfo {
        self.route.borrow().clone()
    }

    pub fn watch_route(&self) -> watch::Receiver<RouteInfo> {
        self.route.clone()
    }

    pub fn watch_state(&self) -> watch::Receiver<LinkState> {
        self.state.clone()
    }

    /// Resolves when at least one session is up. No polling.
    pub async fn wait_online(&self) {
        let mut rx = self.state.clone();
        let _ = rx.wait_for(|s| *s == LinkState::Online).await;
    }

    /// Try again now (ends a backoff or a pause).
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    pub fn sessions(&self) -> &SessionSet {
        &self.set
    }

    pub async fn open(&self, channel: &str, control: bool) -> Result<Stream> {
        self.set.open(channel, control).await
    }

    /// Leave on purpose: say goodbye on every session and stop reconnecting.
    pub async fn shutdown(self) {
        self.task.abort();
        if let Some(d) = &self.direct_task {
            d.abort();
        }
        for s in self.set.sessions() {
            s.going_away().await;
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(d) = &self.direct_task {
            d.abort();
        }
    }
}

fn jitter(d: Duration) -> Duration {
    let f: f64 = rand::rng().random_range(0.5..1.0);
    d.mul_f64(f)
}

async fn connect_once(
    cfg: &ClientConfig,
    registry: &Arc<Registry>,
    set: &SessionSet,
    closed: &Arc<Notify>,
) -> Result<()> {
    let (mut ws, addrs) = match &cfg.dialer {
        Some(d) => (d.dial(cfg.connect_timeout).await?, d.addrs()),
        None => {
            let d = WsDialer::new(&cfg.url, cfg.credential.clone(), cfg.answers);
            (d.dial(cfg.connect_timeout).await?, d.addrs())
        }
    };
    let est = noise::initiate(&mut ws, &cfg.device_key, cfg.machine_key).await?;
    let session = spawn(
        ws,
        Params {
            transport: est.transport,
            role: Role::Initiator,
            route: Route::Platform,
            remote: est.remote,
            registry: registry.clone(),
            liveness: cfg.liveness,
            keep: None,
            on_close: Some(closed.clone()),
            addrs,
        },
    );
    set.add(session.clone());
    registry.run_hooks(&session);
    Ok(())
}

async fn supervise(
    cfg: ClientConfig,
    registry: Arc<Registry>,
    set: SessionSet,
    state: watch::Sender<LinkState>,
    kick: Arc<Notify>,
) {
    let closed = Arc::new(Notify::new());
    let mut backoff = cfg.backoff_min;
    let mut stopped_seen = 0u32;
    loop {
        let live = set.prune_platform();
        if live >= cfg.pool_size.max(1) {
            let _ = state.send(LinkState::Online);
            // Wait for a session to end; nothing polls.
            let notified = closed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if set.prune_platform() >= cfg.pool_size.max(1) {
                notified.await;
            }
            continue;
        }
        if live == 0 {
            let _ = state.send(LinkState::Connecting);
        }
        // Arm the wake-up before the attempt so a session ending meanwhile is not missed.
        match connect_once(&cfg, &registry, &set, &closed).await {
            Ok(()) => {
                backoff = cfg.backoff_min;
                stopped_seen = 0;
                let _ = state.send(LinkState::Online);
            }
            Err(e) => {
                let mut wait = jitter(backoff);
                match &e {
                    Error::Unavailable(after) => {
                        stopped_seen += 1;
                        if live == 0 {
                            let _ = state.send(LinkState::Unavailable);
                        }
                        wait = jitter((*after).max(backoff));
                        if stopped_seen >= cfg.unavailable_attempts {
                            wait = cfg.unavailable_pause;
                            stopped_seen = 0;
                        }
                    }
                    Error::AddressUnknown | Error::Redirected(_) => {
                        // Not going to fix itself quickly; whoever runs this client asks the platform what became of
                        // the machine and stops it if it is gone. Until then, do not hammer the front door.
                        wait = jitter(backoff.max(Duration::from_secs(5)));
                        if live == 0 {
                            let _ = state.send(match e {
                                Error::AddressUnknown => LinkState::AddressUnknown,
                                _ => LinkState::Redirected,
                            });
                        }
                    }
                    Error::Unauthorized(_) | Error::DeviceRejected | Error::WrongMachine => {
                        // Not going to fix itself quickly; do not hammer the front door.
                        wait = jitter(backoff.max(Duration::from_secs(5)));
                        if live == 0 {
                            let _ = state.send(match e {
                                Error::Unauthorized(_) => LinkState::Refused,
                                _ => LinkState::Offline(e.to_string()),
                            });
                        }
                    }
                    Error::Timeout => {
                        if live == 0 {
                            let _ = state.send(LinkState::NoAnswer);
                        }
                    }
                    _ => {
                        if live == 0 {
                            let _ = state.send(LinkState::Offline(e.to_string()));
                        }
                    }
                }
                backoff = (backoff * 2).min(cfg.backoff_max);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = kick.notified() => { backoff = cfg.backoff_min; }
                }
            }
        }
    }
}
