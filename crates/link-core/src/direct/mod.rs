// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The direct route (step 2, see `docs/direct.md`): UDP/QUIC straight between the two programs,
//! introduced over the platform session, with the platform route as the automatic fallback.
//!
//! A direct session is the step 1 session on a different byte pipe: WebSocket framing without the
//! HTTP upgrade on one QUIC stream, then the same Noise XX handshake and frame layer.

mod diagnose;
mod machine;
mod pin;
mod sock;
mod supervisor;

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use quinn::{Endpoint, EndpointConfig, TransportConfig, VarInt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::protocol::Role as WsRole;
use tokio_tungstenite::WebSocketStream;

use crate::error::{Error, Result};
use crate::session::{BoxIo, Liveness, Route};

pub use diagnose::{Mapping, Why};
pub use machine::{serve, DirectServer};
pub(crate) use supervisor::{run_client, Run};

use pin::{Cert, Fingerprint};
use sock::{FilterSocket, Gate, TOKEN_LEN};

/// Name of the signalling channel on the platform session.
pub const CHANNEL: &str = "direct";

#[derive(Clone)]
pub struct DirectConfig {
    /// STUN server for the server-reflexive candidate. `None`: host candidates only.
    pub stun: Option<SocketAddr>,
    /// A second STUN server, used only to tell whether the NAT keeps one outside port per inside socket
    /// (the same address from both servers) or picks one per destination (symmetric). `None`: not checked.
    pub stun_check: Option<SocketAddr>,
    /// Addresses to offer as host candidates instead of detecting them (tests, odd hosts).
    pub host_ips: Option<Vec<IpAddr>>,
    /// Addresses to offer in addition (a public address the host cannot see on its own interface,
    /// for example a cloud machine behind a 1:1 NAT when no STUN server is reachable).
    pub extra_hosts: Vec<IpAddr>,
    /// UDP port range (inclusive) an attempt's socket is bound in, first free port first, for a host whose firewall only
    /// lets that range in. `None`: an ephemeral port. Bound per attempt only and closed with it, like the ephemeral one.
    pub ports: Option<(u16, u16)>,
    /// How long one attempt may take, introduction to first signed-in session.
    pub attempt_timeout: Duration,
    /// Keepalive and dead-peer timing of direct sessions.
    pub liveness: Liveness,
    /// Retry timing while on the platform route.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// How long to leave a peer alone that does not know the `direct` channel.
    pub no_direct_retry: Duration,
    /// Direct sessions per attempt (one QUIC stream each).
    pub pool: usize,
    /// Test hook: while set, this side drops every UDP datagram in and out (a firewall rule).
    pub block: Arc<AtomicBool>,
}

impl Default for DirectConfig {
    fn default() -> Self {
        DirectConfig {
            stun: None,
            stun_check: None,
            host_ips: None,
            extra_hosts: Vec::new(),
            ports: None,
            attempt_timeout: Duration::from_secs(8),
            liveness: Liveness {
                interval: Duration::from_secs(1),
                timeout: Duration::from_secs(5),
            },
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            no_direct_retry: Duration::from_secs(600),
            pool: 3,
            block: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Which route new streams take, and how the direct path was reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteInfo {
    pub route: Route,
    /// For `Direct`: `host`, `srflx` (through a NAT) or `learned` (seen from the peer's probes).
    pub kind: Option<String>,
    /// For `Direct`: this side's address of the pair that won, as the connection uses it. `None` when this side cannot say
    /// for sure (no guess is written).
    pub local: Option<SocketAddr>,
    /// For `Direct`: the peer's address of the pair that won.
    pub remote: Option<SocketAddr>,
    /// For `Platform`: why the last direct attempt did not work (short, never a secret). `None` before any attempt.
    pub why: Option<Why>,
}

impl RouteInfo {
    pub fn platform() -> RouteInfo {
        RouteInfo {
            route: Route::Platform,
            kind: None,
            local: None,
            remote: None,
            why: None,
        }
    }

    /// A direct route: how it was reached, and the addresses of the pair it uses.
    pub fn direct(
        kind: impl Into<String>,
        local: Option<SocketAddr>,
        remote: Option<SocketAddr>,
    ) -> RouteInfo {
        RouteInfo {
            route: Route::Direct,
            kind: Some(kind.into()),
            local,
            remote,
            why: None,
        }
    }

    /// A real failure (a bug or an unexpected error): what failed.
    pub fn platform_because(why: impl Into<String>) -> RouteInfo {
        RouteInfo::platform_why(Why::failed(why))
    }

    pub fn platform_why(why: Why) -> RouteInfo {
        RouteInfo {
            route: Route::Platform,
            kind: None,
            local: None,
            remote: None,
            why: Some(why),
        }
    }

    /// The status words: `direct (host) 192.0.2.151:51820 -> 203.0.113.5:4000` (the addresses of the pair in use; a side
    /// this end cannot name for sure is left out), `platform`, `platform (direct not possible: <reason>)` (this network or
    /// machine cannot do it) or `platform (direct failed: <what>)` (something broke).
    pub fn describe(&self) -> String {
        match (&self.route, &self.kind, &self.why) {
            (Route::Direct, Some(k), _) => match (self.local, self.remote) {
                (None, None) => format!("direct ({k})"),
                (Some(l), Some(r)) => format!("direct ({k}) {l} -> {r}"),
                (None, Some(r)) => format!("direct ({k}) -> {r}"),
                (Some(l), None) => format!("direct ({k}) {l} ->"),
            },
            (Route::Platform, _, Some(w)) => w.describe(),
            (r, _, _) => r.as_str().to_string(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cand {
    pub addr: SocketAddr,
    /// `host` or `srflx`
    pub kind: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub(crate) enum Sig {
    Offer {
        attempt: u64,
        cert: String,
        token: String,
        cands: Vec<Cand>,
    },
    Answer {
        attempt: u64,
        cert: String,
        token: String,
        cands: Vec<Cand>,
    },
    No {
        reason: String,
    },
}

pub(crate) fn parse_fp(s: &str) -> Option<Fingerprint> {
    pin::unhex(s)?.try_into().ok()
}

pub(crate) fn parse_token(s: &str) -> Option<[u8; TOKEN_LEN]> {
    pin::unhex(s)?.try_into().ok()
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b)
        .expect("system random");
    b
}

/// Our half of an attempt: a bound socket, what we offer, and the secrets of this attempt.
pub(crate) struct Local {
    pub std_sock: UdpSocket,
    pub cert: Cert,
    pub token: [u8; TOKEN_LEN],
    pub cands: Vec<Cand>,
    /// What the second STUN server said about the NAT, when one is configured.
    pub mapping: Mapping,
}

/// Addresses to offer: configured or detected host addresses, and a reflexive one from STUN.
pub(crate) async fn gather(cfg: &DirectConfig) -> Result<Local> {
    let cfg = cfg.clone();
    tokio::task::spawn_blocking(move || {
        let sock = bind_udp(cfg.ports)?;
        let port = sock
            .local_addr()
            .map_err(|e| Error::Connect(e.to_string()))?
            .port();
        let mut cands: Vec<Cand> = Vec::new();
        let hosts: Vec<IpAddr> = match &cfg.host_ips {
            Some(h) => h.clone(),
            None => detect_host(cfg.stun).into_iter().collect(),
        };
        for ip in hosts.into_iter().chain(cfg.extra_hosts.iter().copied()) {
            if cands.iter().any(|c| c.addr.ip() == ip) {
                continue;
            }
            cands.push(Cand {
                addr: SocketAddr::new(ip, port),
                kind: "host".into(),
            });
        }
        let mut mapping = Mapping::Unknown;
        if let Some(stun) = cfg.stun {
            if let Some(a) = crate::stun::discover(&sock, stun, Duration::from_millis(1500)) {
                if !cands.iter().any(|c| c.addr == a) {
                    cands.push(Cand {
                        addr: a,
                        kind: "srflx".into(),
                    });
                }
                if let Some(check) = cfg.stun_check {
                    if let Some(b) =
                        crate::stun::discover(&sock, check, Duration::from_millis(1500))
                    {
                        mapping = if a == b {
                            Mapping::Stable
                        } else {
                            Mapping::PerDestination
                        };
                    }
                }
            }
        }
        sock.set_nonblocking(true)
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(Local {
            std_sock: sock,
            cert: Cert::generate()?,
            token: random(),
            cands,
            mapping,
        })
    })
    .await
    .map_err(|_| Error::Closed)?
}

/// Bind the attempt's UDP socket: the first free port of `ports`, or an ephemeral one.
fn bind_udp(ports: Option<(u16, u16)>) -> Result<UdpSocket> {
    let Some((lo, hi)) = ports else {
        return UdpSocket::bind(("0.0.0.0", 0))
            .map_err(|e| Error::Connect(format!("udp socket: {e}")));
    };
    for p in lo..=hi {
        if let Ok(s) = UdpSocket::bind(("0.0.0.0", p)) {
            return Ok(s);
        }
    }
    Err(Error::Connect(format!(
        "no free UDP port in {lo}-{hi} for a direct attempt"
    )))
}

/// `lo-hi` (or one port) -> an inclusive range; `None` for anything else, including a range below 1024.
pub fn parse_ports(s: &str) -> Option<(u16, u16)> {
    let s = s.trim();
    let (lo, hi) = match s.split_once('-') {
        Some((a, b)) => (a.trim().parse().ok()?, b.trim().parse().ok()?),
        None => (s.parse().ok()?, s.parse().ok()?),
    };
    (lo >= 1024 && lo <= hi).then_some((lo, hi))
}

/// The address this host would use to reach the outside (no packet is sent by `connect` on UDP).
fn detect_host(stun: Option<SocketAddr>) -> Option<IpAddr> {
    source_ip_for(stun.unwrap_or_else(|| SocketAddr::from(([192, 0, 2, 1], 9))))
}

fn transport(live: Liveness) -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(live.interval));
    t.max_idle_timeout(Some(
        (live.timeout + Duration::from_secs(1))
            .try_into()
            .expect("idle timeout"),
    ));
    t.stream_receive_window(VarInt::from_u32(16 * 1024 * 1024));
    t.receive_window(VarInt::from_u32(64 * 1024 * 1024));
    t.send_window(64 * 1024 * 1024);
    t.max_concurrent_bidi_streams(VarInt::from_u32(16));
    t.max_concurrent_uni_streams(VarInt::from_u32(0));
    Arc::new(t)
}

/// Hand the attempt's socket to QUIC behind the source filter.
pub(crate) fn endpoint(
    local: &Local,
    gate: Arc<Gate>,
    server: Option<quinn::ServerConfig>,
) -> Result<Endpoint> {
    let rt = quinn::default_runtime().ok_or_else(|| Error::Connect("no async runtime".into()))?;
    let std_sock = local
        .std_sock
        .try_clone()
        .map_err(|e| Error::Connect(e.to_string()))?;
    let inner = rt
        .wrap_udp_socket(std_sock)
        .map_err(|e| Error::Connect(e.to_string()))?;
    let filtered = FilterSocket::new(inner, gate);
    Endpoint::new_with_abstract_socket(EndpointConfig::default(), server, filtered, rt)
        .map_err(|e| Error::Connect(e.to_string()))
}

pub(crate) fn server_config(
    own: &Cert,
    peer: Fingerprint,
    live: Liveness,
) -> Result<quinn::ServerConfig> {
    let mut c = quinn::ServerConfig::with_crypto(pin::server_crypto(own, peer)?);
    c.transport_config(transport(live));
    Ok(c)
}

pub(crate) fn client_config(
    own: &Cert,
    peer: Fingerprint,
    live: Liveness,
) -> Result<quinn::ClientConfig> {
    let mut c = quinn::ClientConfig::new(pin::client_crypto(own, peer)?);
    c.transport_config(transport(live));
    Ok(c)
}

/// Send probe datagrams to every peer candidate every 100 ms until dropped: this opens each NAT's
/// mapping toward the peer. The task ends with the returned guard.
pub(crate) fn start_probes(
    sock: &UdpSocket,
    token: [u8; TOKEN_LEN],
    to: Vec<SocketAddr>,
    block: Arc<AtomicBool>,
) -> Result<Probes> {
    let sock = sock
        .try_clone()
        .map_err(|e| Error::Connect(e.to_string()))?;
    let p = sock::probe(&token);
    let h = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        loop {
            tick.tick().await;
            if block.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }
            for a in &to {
                let _ = sock.send_to(&p, a);
            }
        }
    });
    Ok(Probes(h))
}

/// The probing task of an attempt; it stops (and lets go of the UDP socket) when this is dropped.
pub(crate) struct Probes(tokio::task::JoinHandle<()>);

impl Probes {
    pub fn stop(self) {}
}

impl Drop for Probes {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A QUIC stream as a WebSocket (no HTTP upgrade: the stream is already ours alone).
pub(crate) async fn ws_over(
    recv: impl AsyncRead + Unpin + Send + 'static,
    send: impl AsyncWrite + Unpin + Send + 'static,
    role: WsRole,
) -> WebSocketStream<BoxIo> {
    let io: BoxIo = Box::new(tokio::io::join(recv, send));
    WebSocketStream::from_raw_socket(io, role, None).await
}

/// What the Noise prologue binds on the direct route: both certificate pins, computer's first.
pub(crate) fn binding(computer: &Fingerprint, machine: &Fingerprint) -> Vec<u8> {
    let mut v = b"/direct/".to_vec();
    v.extend_from_slice(computer);
    v.extend_from_slice(machine);
    v
}

/// The source address this host picks to reach `to` (a client connection does not learn it from QUIC; `connect` on UDP
/// asks the routing table and sends nothing).
fn source_ip_for(to: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = if to.is_ipv4() {
        ([0, 0, 0, 0], 0).into()
    } else {
        ([0u16; 8], 0).into()
    };
    let s = UdpSocket::bind(any).ok()?;
    s.connect(to).ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// Our reflexive address as the peer sees it, only with positive evidence that the NAT keeps one mapping for every destination
/// (the second STUN server answered the same). With one server, or none answering, or a per-destination NAT, the peer may
/// see another port than STUN reported: not known for sure, so none.
fn srflx_local(cands: &[Cand], mapping: Mapping) -> Option<SocketAddr> {
    (mapping == Mapping::Stable)
        .then(|| cands.iter().find(|c| c.kind == "srflx").map(|c| c.addr))
        .flatten()
}

/// The addresses of the pair a connection uses, as (ours, theirs). The peer's is what QUIC talks to. Ours is the socket's
/// address (the IP the packets leave from, the port of the attempt's socket) for a host or learned pair; for a
/// reflexive pair it is our own reflexive address, when STUN gave one and the NAT keeps it for every destination. A
/// side that cannot be named for sure is `None`: no guess.
pub(crate) fn pair_of(
    conn: &quinn::Connection,
    local: &Local,
    kind: &str,
) -> (Option<SocketAddr>, SocketAddr) {
    let ours = if kind == "srflx" {
        srflx_local(&local.cands, local.mapping)
    } else {
        let port = local.std_sock.local_addr().ok().map(|a| a.port());
        conn.local_ip()
            .or_else(|| source_ip_for(conn.remote_address()))
            .zip(port)
            .map(|(ip, p)| SocketAddr::new(ip, p))
    };
    (ours, conn.remote_address())
}

pub(crate) fn kind_of(cands: &[Cand], from: SocketAddr) -> String {
    cands
        .iter()
        .find(|c| c.addr == from)
        .map_or("learned".to_string(), |c| c.kind.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sa(s: &str) -> Option<SocketAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn a_direct_line_names_the_addresses_of_the_pair() {
        assert_eq!(
            RouteInfo::direct("host", sa("10.0.0.151:51820"), sa("203.0.113.5:4000")).describe(),
            "direct (host) 10.0.0.151:51820 -> 203.0.113.5:4000"
        );
        assert_eq!(
            RouteInfo::direct("srflx", sa("198.51.100.7:40000"), sa("203.0.113.5:4000")).describe(),
            "direct (srflx) 198.51.100.7:40000 -> 203.0.113.5:4000"
        );
        assert_eq!(
            RouteInfo::direct("learned", sa("10.0.0.151:51820"), sa("203.0.113.5:4000")).describe(),
            "direct (learned) 10.0.0.151:51820 -> 203.0.113.5:4000"
        );
    }

    #[test]
    fn ipv6_addresses_are_in_brackets() {
        assert_eq!(
            RouteInfo::direct("host", sa("[fe80::1]:51820"), sa("[2001:db8::5]:4000")).describe(),
            "direct (host) [fe80::1]:51820 -> [2001:db8::5]:4000"
        );
    }

    #[test]
    fn a_side_that_is_not_known_is_left_out_not_guessed() {
        assert_eq!(
            RouteInfo::direct("host", None, sa("203.0.113.5:4000")).describe(),
            "direct (host) -> 203.0.113.5:4000"
        );
        assert_eq!(
            RouteInfo::direct("host", sa("10.0.0.151:51820"), None).describe(),
            "direct (host) 10.0.0.151:51820 ->"
        );
        assert_eq!(
            RouteInfo::direct("host", None, None).describe(),
            "direct (host)"
        );
    }

    #[test]
    fn our_reflexive_address_is_named_only_when_the_mapping_is_known_to_be_stable() {
        let cands = [
            Cand {
                addr: "10.0.0.151:51820".parse().unwrap(),
                kind: "host".into(),
            },
            Cand {
                addr: "198.51.100.7:40000".parse().unwrap(),
                kind: "srflx".into(),
            },
        ];
        assert_eq!(
            srflx_local(&cands, Mapping::Stable),
            sa("198.51.100.7:40000")
        );
        assert_eq!(srflx_local(&cands, Mapping::Unknown), None);
        assert_eq!(srflx_local(&cands, Mapping::PerDestination), None);
        assert_eq!(srflx_local(&cands[..1], Mapping::Stable), None);
    }

    #[test]
    fn the_platform_lines_do_not_change() {
        assert_eq!(RouteInfo::platform().describe(), "platform");
        assert_eq!(
            RouteInfo::platform_because("boom").describe(),
            "platform (direct failed: boom)"
        );
        assert_eq!(
            RouteInfo::platform_why(Why::cannot("no udp")).describe(),
            "platform (direct not possible: no udp)"
        );
    }

    fn live() -> Liveness {
        Liveness {
            interval: Duration::from_millis(100),
            timeout: Duration::from_secs(2),
        }
    }

    /// A QUIC server pinned to `client_pin` and a client pinned to `server_pin`, on loopback.
    async fn connect(
        server: &Cert,
        client: &Cert,
        client_pin: Fingerprint,
        server_pin: Fingerprint,
    ) -> bool {
        let sc = server_config(server, client_pin, live()).unwrap();
        let ep = Endpoint::server(sc, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = ep.local_addr().unwrap();
        let accept = tokio::spawn(async move {
            let inc = ep.accept().await.unwrap();
            let ok = inc.await.is_ok();
            ep.close(0u8.into(), b"");
            ok
        });
        let mut cep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        cep.set_default_client_config(client_config(client, server_pin, live()).unwrap());
        let c = cep.connect(addr, pin::SERVER_NAME).unwrap();
        let client_ok = tokio::time::timeout(Duration::from_secs(3), c)
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        let server_ok = tokio::time::timeout(Duration::from_secs(3), accept)
            .await
            .map(|r| r.unwrap_or(false))
            .unwrap_or(false);
        client_ok && server_ok
    }

    #[test]
    fn ports_parse_and_the_first_free_one_is_bound() {
        assert_eq!(parse_ports("47000-47063"), Some((47000, 47063)));
        assert_eq!(parse_ports(" 47000 "), Some((47000, 47000)));
        for bad in ["", "80-90", "5-1", "a-b", "47000-", "70000-70001"] {
            assert_eq!(parse_ports(bad), None, "{bad}");
        }
        let first = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
        let p = first.local_addr().unwrap().port();
        // the lowest port is taken, the next one (or the one after) is used, and none free is an error
        let range = (p, p.saturating_add(40));
        let a = bind_udp(Some(range)).unwrap();
        assert_ne!(a.local_addr().unwrap().port(), p);
        assert!(a.local_addr().unwrap().port() > p);
        let one = bind_udp(Some((p, p)));
        assert!(one.is_err());
    }

    #[tokio::test]
    async fn the_introduced_certificates_connect() {
        let (s, c) = (Cert::generate().unwrap(), Cert::generate().unwrap());
        assert!(connect(&s, &c, c.fingerprint, s.fingerprint).await);
    }

    #[tokio::test]
    async fn wrong_server_pin_gets_nothing() {
        let (s, c, other) = (
            Cert::generate().unwrap(),
            Cert::generate().unwrap(),
            Cert::generate().unwrap(),
        );
        assert!(!connect(&s, &c, c.fingerprint, other.fingerprint).await);
    }

    #[tokio::test]
    async fn wrong_client_pin_gets_nothing() {
        let (s, c, other) = (
            Cert::generate().unwrap(),
            Cert::generate().unwrap(),
            Cert::generate().unwrap(),
        );
        assert!(!connect(&s, &c, other.fingerprint, s.fingerprint).await);
    }
}
