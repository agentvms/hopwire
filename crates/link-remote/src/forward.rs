// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `fwd` and `rfwd`: TCP port forwards, both ways, on the same signed-in connection as every other channel.
//!
//! Only the computer opens these streams, and only the machine's program registers the handlers; `avr` registers
//! none. Nothing here listens beyond loopback and the machine is never asked to reach an address:
//!
//! * `fwd` (computer to machine): the computer listens on `127.0.0.1`; each connection is one stream that
//!   begins `Connect{host, port}`. The host is typed by the person on the computer's command line (like
//!   `ssh -L`; empty means the machine's own `127.0.0.1`), so the machine can reach a service on itself or on
//!   another host it can reach. Only a device that passed both sign-ins can ask; the machine opens no listener.
//! * `rfwd` (machine to computer): the computer opens a control stream with `Listen{port}`. The machine binds
//!   `127.0.0.1:<port>` for as long as that stream is open and sends `Incoming{id}` for each connection it
//!   accepts. The computer then opens a stream beginning `Accept{id}` and connects it to the host:port (or
//!   Unix socket path) the person typed on the computer's command line. The machine never names an address; the computer opens
//!   every stream.
//!
//! After the first message a stream carries `desktop::Msg` `Ready`/`Failed`/`Data`/`Eof`, exactly like the
//! desktop's HTTP pipe.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use link_core::msg::{self, MsgReceiver, MsgSender};
use link_core::{Registry, Stream};
use rand::RngExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

use crate::desktop::{pipe_tcp_both as pipe_tcp, Msg as Pipe};

pub const FWD: &str = "fwd";
pub const RFWD: &str = "rfwd";

/// The machine waits this long for the first message of a new stream.
const FIRST: Duration = Duration::from_secs(10);
/// Connecting to a target (the machine's own loopback, or the computer's target).
const CONNECT: Duration = Duration::from_secs(5);
/// Opening a stream and waiting for the other side's `Ready`.
const OPEN_WAIT: Duration = Duration::from_secs(15);
/// An accepted connection nobody claimed is dropped after this.
const CLAIM_WAIT: Duration = Duration::from_secs(15);
/// Connections open at once per forward.
pub const MAX_CONNS: usize = 128;
/// The machine binds only ports the person's own programs would not need root for.
pub const MIN_LISTEN_PORT: u16 = 1024;

/// First message of a stream (tags apart from `desktop::Msg`'s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Req {
    /// `fwd`: does the machine serve forwards at all? Answered `Ready`.
    Probe,
    /// `fwd`: connect to `<host>:<port>` from the machine. An empty host is the machine's own `127.0.0.1`.
    Connect { host: String, port: u16 },
    /// `rfwd` control: listen on `127.0.0.1:<port>` on the machine.
    Listen { port: u16 },
    /// `rfwd` per connection: take the accepted connection `id`.
    Accept { id: u64 },
    /// machine to computer on the control stream: a connection was accepted.
    Incoming { id: u64 },
}

impl Req {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Req::Probe => vec![10],
            Req::Connect { host, port } => {
                [&[11][..], &port.to_be_bytes(), host.as_bytes()].concat()
            }
            Req::Listen { port } => [&[12][..], &port.to_be_bytes()].concat(),
            Req::Accept { id } => [&[13][..], &id.to_be_bytes()].concat(),
            Req::Incoming { id } => [&[14][..], &id.to_be_bytes()].concat(),
        }
    }

    pub fn decode(b: &[u8]) -> Option<Req> {
        let (tag, rest) = b.split_first()?;
        let port = || Some(u16::from_be_bytes(rest.try_into().ok()?));
        let id = || Some(u64::from_be_bytes(rest.try_into().ok()?));
        Some(match tag {
            10 if rest.is_empty() => Req::Probe,
            11 => {
                let (p, h) = rest.split_at_checked(2)?;
                Req::Connect {
                    host: String::from_utf8(h.to_vec()).ok()?,
                    port: u16::from_be_bytes([p[0], p[1]]),
                }
            }
            12 => Req::Listen { port: port()? },
            13 => Req::Accept { id: id()? },
            14 => Req::Incoming { id: id()? },
            _ => return None,
        })
    }
}

async fn send(tx: &MsgSender, m: &Pipe) -> link_core::Result<()> {
    tx.send(&m.encode()).await
}

async fn fail(tx: &MsgSender, text: impl Into<String>) {
    let _ = send(tx, &Pipe::Failed(text.into())).await;
}

struct Pending {
    tcp: TcpStream,
    _permit: OwnedSemaphorePermit,
    owner: u64,
}
type PendingMap = Arc<Mutex<HashMap<u64, Pending>>>;

/// Register `fwd` and `rfwd`. Handlers run only for sessions that passed both sign-ins.
pub fn serve(registry: &Registry) {
    let fwd_slots = Arc::new(Semaphore::new(MAX_CONNS));
    registry.handle(FWD, move |stream| {
        tokio::spawn(handle_fwd(stream, fwd_slots.clone()));
    });
    let pending: PendingMap = Arc::default();
    registry.handle(RFWD, move |stream| {
        tokio::spawn(handle_rfwd(stream, pending.clone()));
    });
}

async fn handle_fwd(stream: Stream, slots: Arc<Semaphore>) {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let Ok(Some(first)) = tokio::time::timeout(FIRST, rx.recv()).await else {
        return;
    };
    match Req::decode(&first) {
        Some(Req::Probe) => {
            let _ = send(&tx, &Pipe::Ready).await;
        }
        Some(Req::Connect { host, port }) => {
            if port == 0 {
                return fail(&tx, "refused: port 0").await;
            }
            let host = if host.is_empty() {
                "127.0.0.1".to_string()
            } else {
                host
            };
            if host.len() > 253 || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return fail(&tx, "refused: not a host name").await;
            }
            let Ok(_permit) = slots.try_acquire() else {
                return fail(&tx, "too many forwarded connections").await;
            };
            // a plain name lookup and connect: no shell, no text built from the request
            let tcp = match tokio::time::timeout(CONNECT, TcpStream::connect((host.as_str(), port))).await {
                Ok(Ok(t)) => t,
                _ => {
                    return fail(
                        &tx,
                        format!("the machine cannot reach {host}:{port} (nothing is listening, or the name is unknown)"),
                    )
                    .await
                }
            };
            let _ = tcp.set_nodelay(true);
            if send(&tx, &Pipe::Ready).await.is_err() {
                return;
            }
            pipe_tcp(tcp, tx, rx).await;
        }
        _ => fail(&tx, "unknown request").await,
    }
}

async fn handle_rfwd(stream: Stream, pending: PendingMap) {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let Ok(Some(first)) = tokio::time::timeout(FIRST, rx.recv()).await else {
        return;
    };
    match Req::decode(&first) {
        Some(Req::Listen { port }) => listen(port, tx, rx, pending).await,
        Some(Req::Accept { id }) => {
            let claimed = pending.lock().unwrap().remove(&id);
            let Some(p) = claimed else {
                return fail(&tx, "that connection is gone").await;
            };
            if send(&tx, &Pipe::Ready).await.is_err() {
                return;
            }
            let _keep = p._permit;
            pipe_tcp(p.tcp, tx, rx).await;
        }
        _ => fail(&tx, "unknown request").await,
    }
}

/// The machine's listener for one `rfwd` control stream: open while the stream is, closed the moment it ends.
async fn listen(port: u16, tx: Arc<MsgSender>, mut rx: MsgReceiver, pending: PendingMap) {
    if port < MIN_LISTEN_PORT {
        return fail(
            &tx,
            format!("refused: port {port} is below {MIN_LISTEN_PORT}"),
        )
        .await;
    }
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
        Ok(l) => l,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            return fail(&tx, format!("port {port} is already in use on the machine")).await
        }
        Err(e) => {
            return fail(
                &tx,
                format!("cannot listen on the machine's port {port}: {e}"),
            )
            .await
        }
    };
    if send(&tx, &Pipe::Ready).await.is_err() {
        return;
    }
    let owner: u64 = rand::rng().random();
    let slots = Arc::new(Semaphore::new(MAX_CONNS));
    loop {
        tokio::select! {
            // the computer's command ended, or the connection did: stop listening
            m = rx.recv() => if m.is_none() { break },
            a = listener.accept() => {
                let Ok((tcp, from)) = a else { break };
                let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
                if !from.ip().is_loopback() {
                    continue;
                }
                let _ = tcp.set_nodelay(true);
                let id: u64 = rand::rng().random();
                pending.lock().unwrap().insert(id, Pending { tcp, _permit: permit, owner });
                if tx.send(&Req::Incoming { id }.encode()).await.is_err() {
                    break;
                }
                let map = pending.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(CLAIM_WAIT).await;
                    map.lock().unwrap().remove(&id);
                });
            }
        }
    }
    drop(listener);
    pending.lock().unwrap().retain(|_, p| p.owner != owner);
}

// ---- computer side ----------------------------------------------------------------------------

/// Opens a fresh stream on the named channel (waits for the machine, with its own deadline).
pub type OpenFn = Arc<
    dyn Fn(&'static str) -> Pin<Box<dyn Future<Output = Result<Stream, String>> + Send>>
        + Send
        + Sync,
>;
pub type LogFn = Arc<dyn Fn(String) + Send + Sync>;

/// Open `channel`, send `first`, wait for `Ready`. `Err` carries words for the person; an older machine
/// (which refuses the `Open`) gives `Ok(None)`-like closure as `TooOld`.
pub enum Refused {
    Failed(String),
    /// The stream closed before the machine answered: an older program on the machine, or the link was lost.
    Closed {
        on_purpose: bool,
    },
    Link(String),
}

async fn begin(
    open: &OpenFn,
    channel: &'static str,
    first: Req,
) -> Result<(Arc<MsgSender>, MsgReceiver), Refused> {
    let stream = open(channel).await.map_err(Refused::Link)?;
    let (tx, mut rx) = msg::split(stream);
    tx.send(&first.encode())
        .await
        .map_err(|_| Refused::Closed { on_purpose: false })?;
    match tokio::time::timeout(OPEN_WAIT, rx.recv()).await {
        Ok(Some(m)) => match Pipe::decode(&m) {
            Some(Pipe::Ready) => Ok((Arc::new(tx), rx)),
            Some(Pipe::Failed(t)) => Err(Refused::Failed(t)),
            _ => Err(Refused::Failed("unexpected answer from the machine".into())),
        },
        Ok(None) => Err(Refused::Closed {
            on_purpose: rx.peer_left_on_purpose(),
        }),
        Err(_) => Err(Refused::Failed("the machine did not answer".into())),
    }
}

/// Does the machine serve `fwd`? (`Err(Closed)` for an older program on the machine.)
pub async fn probe(open: &OpenFn) -> Result<(), Refused> {
    begin(open, FWD, Req::Probe).await.map(|_| ())
}

/// Computer to machine: listens on `127.0.0.1` and sends each connection to the machine's `127.0.0.1:<remote>`.
pub struct Forward {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Forward {
    pub async fn start(
        open: OpenFn,
        host: String,
        remote: u16,
        local: u16,
        log: LogFn,
    ) -> io::Result<Forward> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, local)).await?;
        let addr = listener.local_addr()?;
        let slots = Arc::new(Semaphore::new(MAX_CONNS));
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, from)) = listener.accept().await else {
                    return;
                };
                if !from.ip().is_loopback() {
                    continue;
                }
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    log(format!(
                        "too many connections (more than {MAX_CONNS}); one was refused"
                    ));
                    continue;
                };
                let (open, log, host) = (open.clone(), log.clone(), host.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = tcp.set_nodelay(true);
                    match begin(&open, FWD, Req::Connect { host, port: remote }).await {
                        Ok((tx, rx)) => pipe_tcp(tcp, tx, rx).await,
                        Err(e) => log(refused_words(e, "forwarding ports")),
                    }
                });
            }
        });
        Ok(Forward { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn refused_words(e: Refused, what: &str) -> String {
    match e {
        Refused::Failed(t) | Refused::Link(t) => t,
        Refused::Closed { on_purpose } => crate::connect::gone_words(false, on_purpose, what),
    }
}

/// Connect the forwarded stream to a Unix socket on this computer. Windows has none here: the person is told so.
#[cfg(unix)]
async fn connect_unix(path: &str, tx: Arc<MsgSender>, srx: MsgReceiver, log: &LogFn) {
    match tokio::time::timeout(CONNECT, tokio::net::UnixStream::connect(path)).await {
        Ok(Ok(s)) => pipe_tcp(s, tx, srx).await,
        _ => log(format!(
            "nothing answers on the socket {path} on this computer"
        )),
    }
}

#[cfg(not(unix))]
async fn connect_unix(path: &str, _tx: Arc<MsgSender>, _srx: MsgReceiver, log: &LogFn) {
    log(format!(
        "a unix socket ({path}) cannot be reached from a Windows computer"
    ));
}

/// Machine to computer: the machine listens on its `127.0.0.1:<remote>`; each connection goes to `target`.
pub struct Expose {
    task: JoinHandle<End>,
}

/// Why an `Expose` ended.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// The connection to the machine ended (`on_purpose`: the machine said goodbye).
    Closed { on_purpose: bool },
}

impl Expose {
    /// Ask the machine to listen. `Err` carries the machine's words (`Failed`) or a link failure.
    pub async fn start(
        open: OpenFn,
        remote: u16,
        target: String,
        log: LogFn,
    ) -> Result<Expose, Refused> {
        let (ctl_tx, mut rx) = begin(&open, RFWD, Req::Listen { port: remote }).await?;
        let task = tokio::spawn(async move {
            let _keep = ctl_tx; // dropping this ends the machine's listener
            let slots = Arc::new(Semaphore::new(MAX_CONNS));
            while let Some(m) = rx.recv().await {
                let Some(Req::Incoming { id }) = Req::decode(&m) else {
                    continue;
                };
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    continue; // the machine's pending connection times out and closes
                };
                let (open, target, log) = (open.clone(), target.clone(), log.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let (tx, srx) = match begin(&open, RFWD, Req::Accept { id }).await {
                        Ok(p) => p,
                        Err(e) => return log(refused_words(e, "forwarding ports")),
                    };
                    let unix = target.strip_prefix("unix:");
                    if let Some(path) = unix {
                        connect_unix(path, tx, srx, &log).await;
                        return;
                    }
                    match tokio::time::timeout(CONNECT, TcpStream::connect(target.as_str())).await {
                        Ok(Ok(tcp)) => {
                            let _ = tcp.set_nodelay(true);
                            pipe_tcp(tcp, tx, srx).await
                        }
                        _ => log(format!("nothing answers at {target} on this computer")),
                    }
                });
            }
            End::Closed {
                on_purpose: rx.peer_left_on_purpose(),
            }
        });
        Ok(Expose { task })
    }

    /// Resolves when the machine's side is gone.
    pub async fn ended(&mut self) -> End {
        (&mut self.task)
            .await
            .unwrap_or(End::Closed { on_purpose: false })
    }
}

impl Drop for Expose {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_bad_ones_do_not_decode() {
        for r in [
            Req::Probe,
            Req::Connect {
                host: "db.internal".into(),
                port: 3000,
            },
            Req::Connect {
                host: String::new(),
                port: 3000,
            },
            Req::Listen { port: 65535 },
            Req::Accept { id: u64::MAX },
            Req::Incoming { id: 7 },
        ] {
            assert_eq!(Req::decode(&r.encode()), Some(r));
        }
        assert_eq!(Req::decode(&[]), None);
        assert_eq!(Req::decode(&[11, 1]), None);
        assert_eq!(Req::decode(&[11, 0, 80, 0xff]), None);
        assert_eq!(Req::decode(&[13, 1, 2, 3]), None);
        assert_eq!(Req::decode(&[10, 0]), None);
        assert_eq!(Req::decode(&[99]), None);
    }
}
