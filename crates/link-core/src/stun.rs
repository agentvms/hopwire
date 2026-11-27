// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A small RFC 5389 STUN binding client and a stateless responder. Used only to learn the address
//! the outside world sees for a UDP socket (the server-reflexive candidate). The program names the server;
//! there is no built-in or third-party default.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const XOR_MAPPED: u16 = 0x0020;
const MAPPED: u16 = 0x0001;

fn header(kind: u16, len: u16, txid: &[u8; 12]) -> Vec<u8> {
    let mut m = Vec::with_capacity(20 + len as usize);
    m.extend_from_slice(&kind.to_be_bytes());
    m.extend_from_slice(&len.to_be_bytes());
    m.extend_from_slice(&COOKIE.to_be_bytes());
    m.extend_from_slice(txid);
    m
}

/// A binding request with a fresh transaction id.
pub fn request(txid: &[u8; 12]) -> Vec<u8> {
    header(BINDING_REQUEST, 0, txid)
}

/// The transaction id of a well-formed binding request, or `None` (not ours to answer).
pub fn parse_request(buf: &[u8]) -> Option<[u8; 12]> {
    if buf.len() < 20 || u16::from_be_bytes([buf[0], buf[1]]) != BINDING_REQUEST {
        return None;
    }
    if u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != COOKIE {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if buf.len() != 20 + len {
        return None;
    }
    buf[8..20].try_into().ok()
}

/// A binding request as it came in: its 16-byte id (magic cookie + transaction id for RFC 5389; the whole
/// 16-byte transaction id for the older RFC 3489 clients, which have no cookie) and which dialect to answer in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    id: [u8; 16],
    classic: bool,
}

/// Any well-formed binding request, RFC 5389 or the older RFC 3489 kind (what the common command-line clients
/// send), with or without attributes; `None` for everything else.
pub fn parse_query(buf: &[u8]) -> Option<Query> {
    if buf.len() < 20 || u16::from_be_bytes([buf[0], buf[1]]) != BINDING_REQUEST {
        return None;
    }
    if buf.len() != 20 + u16::from_be_bytes([buf[2], buf[3]]) as usize {
        return None;
    }
    let id: [u8; 16] = buf[4..20].try_into().ok()?;
    Some(Query {
        classic: id[..4] != COOKIE.to_be_bytes(),
        id,
    })
}

/// The answer to `q` telling `from` which address the server saw.
pub fn answer(q: &Query, from: SocketAddr) -> Vec<u8> {
    if !q.classic {
        let txid: [u8; 12] = q.id[4..].try_into().expect("12 bytes");
        return response(&txid, from);
    }
    // RFC 3489: the id is echoed whole and the address is a plain MAPPED-ADDRESS.
    let mut attr = vec![0, if from.is_ipv4() { 1 } else { 2 }];
    attr.extend_from_slice(&from.port().to_be_bytes());
    match from.ip() {
        IpAddr::V4(a) => attr.extend_from_slice(&a.octets()),
        IpAddr::V6(a) => attr.extend_from_slice(&a.octets()),
    }
    let mut m = BINDING_SUCCESS.to_be_bytes().to_vec();
    m.extend_from_slice(&((attr.len() + 4) as u16).to_be_bytes());
    m.extend_from_slice(&q.id);
    m.extend_from_slice(&MAPPED.to_be_bytes());
    m.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    m.extend_from_slice(&attr);
    m
}

/// The success response telling `from` which address the server saw.
pub fn response(txid: &[u8; 12], from: SocketAddr) -> Vec<u8> {
    let mut attr = Vec::new();
    attr.push(0);
    let cookie = COOKIE.to_be_bytes();
    let port = from.port() ^ (COOKIE >> 16) as u16;
    match from.ip() {
        IpAddr::V4(a) => {
            attr.push(1);
            attr.extend_from_slice(&port.to_be_bytes());
            for (i, b) in a.octets().iter().enumerate() {
                attr.push(b ^ cookie[i]);
            }
        }
        IpAddr::V6(a) => {
            attr.push(2);
            attr.extend_from_slice(&port.to_be_bytes());
            let mut key = [0u8; 16];
            key[..4].copy_from_slice(&cookie);
            key[4..].copy_from_slice(txid);
            for (i, b) in a.octets().iter().enumerate() {
                attr.push(b ^ key[i]);
            }
        }
    }
    let mut m = header(BINDING_SUCCESS, (attr.len() + 4) as u16, txid);
    m.extend_from_slice(&XOR_MAPPED.to_be_bytes());
    m.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    m.extend_from_slice(&attr);
    m
}

/// The mapped address in a success response to `txid`, or `None` for anything else.
pub fn parse_response(buf: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if buf.len() < 20 || u16::from_be_bytes([buf[0], buf[1]]) != BINDING_SUCCESS {
        return None;
    }
    if u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != COOKIE || &buf[8..20] != txid {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let body = buf.get(20..20 + len)?;
    let (mut i, mut mapped) = (0, None);
    while i + 4 <= body.len() {
        let kind = u16::from_be_bytes([body[i], body[i + 1]]);
        let alen = u16::from_be_bytes([body[i + 2], body[i + 3]]) as usize;
        let val = body.get(i + 4..i + 4 + alen)?;
        if kind == XOR_MAPPED {
            return decode_addr(val, true, txid);
        }
        if kind == MAPPED {
            mapped = decode_addr(val, false, txid);
        }
        i += 4 + ((alen + 3) & !3);
    }
    mapped
}

fn decode_addr(v: &[u8], xor: bool, txid: &[u8; 12]) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let mut port = u16::from_be_bytes([v[2], v[3]]);
    let cookie = COOKIE.to_be_bytes();
    if xor {
        port ^= (COOKIE >> 16) as u16;
    }
    match v[1] {
        1 if v.len() >= 8 => {
            let mut o = [0u8; 4];
            for i in 0..4 {
                o[i] = v[4 + i] ^ if xor { cookie[i] } else { 0 };
            }
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(o)), port))
        }
        2 if v.len() >= 20 => {
            let mut key = [0u8; 16];
            key[..4].copy_from_slice(&cookie);
            key[4..].copy_from_slice(txid);
            let mut o = [0u8; 16];
            for i in 0..16 {
                o[i] = v[4 + i] ^ if xor { key[i] } else { 0 };
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(o)), port))
        }
        _ => None,
    }
}

/// Ask `server` which address it sees for `socket` (blocking; call from a blocking task before the
/// socket is handed to QUIC). Retries a few times inside `total`; `None` when nothing answered.
pub fn discover(socket: &UdpSocket, server: SocketAddr, total: Duration) -> Option<SocketAddr> {
    let mut txid = [0u8; 12];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut txid).ok()?;
    let req = request(&txid);
    let end = Instant::now() + total;
    let old = socket.read_timeout().ok().flatten();
    let mut out = None;
    let mut buf = [0u8; 512];
    'tries: while Instant::now() < end {
        if socket.send_to(&req, server).is_err() {
            break;
        }
        let try_end = (Instant::now() + Duration::from_millis(400)).min(end);
        while Instant::now() < try_end {
            let left = try_end.saturating_duration_since(Instant::now());
            if socket
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .is_err()
            {
                break 'tries;
            }
            match socket.recv_from(&mut buf) {
                Ok((n, from)) if from == server => {
                    if let Some(a) = parse_response(&buf[..n], &txid) {
                        out = Some(a);
                        break 'tries;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    let _ = socket.set_read_timeout(old);
    out
}

/// What the responder did with one datagram. Carries no client address: the responder keeps and shows none.
#[derive(Debug)]
pub enum Event {
    Answered,
    /// Not a binding request (junk, another protocol, a response, a bad length).
    Ignored,
    /// A binding request that could not be answered (the send failed: a firewall rule, no route).
    SendFailed(std::io::Error),
}

/// Answer binding requests on `socket` for ever. Stateless: no table, nothing kept per client.
/// Anything that is not a well-formed binding request is ignored.
pub async fn serve(socket: tokio::net::UdpSocket) {
    serve_with(socket, |_| {}).await
}

/// `serve`, telling `on` what happened to each datagram so the caller can count it. A send that fails is an
/// event, never silence.
pub async fn serve_with(socket: tokio::net::UdpSocket, on: impl FnMut(Event)) {
    // A UDP send does not wait; one that cannot go out right now is a failed send like any other (the client asks again).
    serve_loop(socket, on, |s, bytes, to| s.try_send_to(bytes, to)).await
}

/// The loop behind `serve_with`, with the send handed in so a test can make it fail. Whatever happens to one datagram,
/// the next is read.
async fn serve_loop(
    socket: tokio::net::UdpSocket,
    mut on: impl FnMut(Event),
    mut send: impl FnMut(&tokio::net::UdpSocket, &[u8], SocketAddr) -> std::io::Result<usize>,
) {
    let mut buf = [0u8; 576];
    loop {
        let Ok((n, from)) = socket.recv_from(&mut buf).await else {
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        };
        on(match parse_query(&buf[..n]) {
            None => Event::Ignored,
            Some(q) => match send(&socket, &answer(&q, from), from) {
                Ok(_) => Event::Answered,
                Err(e) => Event::SendFailed(e),
            },
        });
    }
}

/// `host:port[,host:port]` -> (server for the reflexive address, optional second server that only checks whether the
/// NAT keeps one outside port per inside socket). IPv4 only; a name that does not resolve is skipped. Only what is
/// given: the caller decides what stands in for nothing.
pub fn resolve_servers(list: Option<&str>) -> (Option<SocketAddr>, Option<SocketAddr>) {
    use std::net::ToSocketAddrs;
    let mut found = list
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .split(',')
        .filter_map(|w| w.trim().to_socket_addrs().ok()?.find(|a| a.is_ipv4()));
    (found.next(), found.next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_round_trips_v4_and_v6() {
        let txid = [7u8; 12];
        for a in ["203.0.113.9:51234", "[2001:db8::1]:4000"] {
            let a: SocketAddr = a.parse().unwrap();
            assert_eq!(parse_response(&response(&txid, a), &txid), Some(a));
        }
    }

    #[test]
    fn wrong_transaction_or_junk_is_ignored() {
        let a: SocketAddr = "198.51.100.1:9".parse().unwrap();
        let r = response(&[1; 12], a);
        assert_eq!(parse_response(&r, &[2; 12]), None);
        assert_eq!(parse_response(&r[..10], &[1; 12]), None);
        assert_eq!(parse_request(&r), None);
        assert_eq!(parse_request(b"hello"), None);
    }

    #[tokio::test]
    async fn responder_tells_the_client_its_own_address() {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = sock.local_addr().unwrap();
        tokio::spawn(serve(sock));
        let (addr, mine) = tokio::task::spawn_blocking(move || {
            let c = UdpSocket::bind("127.0.0.1:0").unwrap();
            let mine = c.local_addr().unwrap();
            (discover(&c, server, Duration::from_secs(3)), mine)
        })
        .await
        .unwrap();
        assert_eq!(addr, Some(mine));
    }

    #[test]
    fn silent_server_gives_none_by_the_deadline() {
        let dead = UdpSocket::bind("127.0.0.1:0").unwrap();
        let c = UdpSocket::bind("127.0.0.1:0").unwrap();
        let t = Instant::now();
        assert_eq!(
            discover(&c, dead.local_addr().unwrap(), Duration::from_millis(600)),
            None
        );
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    /// What the common command-line clients (RFC 3489, no magic cookie, 16-byte transaction id) send.
    fn classic_request(id: &[u8; 16], attrs: &[u8]) -> Vec<u8> {
        let mut m = 1u16.to_be_bytes().to_vec();
        m.extend_from_slice(&(attrs.len() as u16).to_be_bytes());
        m.extend_from_slice(id);
        m.extend_from_slice(attrs);
        m
    }

    #[test]
    fn an_old_style_request_is_answered_in_its_own_dialect() {
        let id = [9u8; 16];
        let from: SocketAddr = "203.0.113.9:51234".parse().unwrap();
        // with a CHANGE-REQUEST attribute, as the old clients send
        let req = classic_request(&id, &[0, 3, 0, 4, 0, 0, 0, 0]);
        let q = parse_query(&req).expect("a classic binding request is ours to answer");
        let r = answer(&q, from);
        assert_eq!(&r[..2], &BINDING_SUCCESS.to_be_bytes());
        assert_eq!(&r[4..20], &id, "the 16-byte id is echoed as it came");
        // MAPPED-ADDRESS (0x0001), not XOR-MAPPED: family 1, plain port and address
        assert_eq!(&r[20..24], &[0, 1, 0, 8]);
        assert_eq!(&r[24..32], &[0, 1, 0xC8, 0x22, 203, 0, 113, 9]);
    }

    #[test]
    fn a_modern_request_with_attributes_is_answered() {
        let txid = [3u8; 12];
        let mut req = request(&txid);
        // SOFTWARE "stunclient" (padded to 12) then FINGERPRINT, as real clients send
        let attrs: &[u8] = b"\x80\x22\x00\x0astunclient\0\0\x80\x28\x00\x04\x01\x02\x03\x04";
        req[2..4].copy_from_slice(&(attrs.len() as u16).to_be_bytes());
        req.extend_from_slice(attrs);
        let from: SocketAddr = "198.51.100.7:4000".parse().unwrap();
        let r = answer(&parse_query(&req).unwrap(), from);
        assert_eq!(parse_response(&r, &txid), Some(from));
    }

    #[test]
    fn junk_and_non_requests_are_not_queries() {
        assert!(parse_query(b"hello").is_none());
        assert!(parse_query(&[0u8; 20]).is_none());
        let a: SocketAddr = "198.51.100.1:9".parse().unwrap();
        assert!(parse_query(&response(&[1; 12], a)).is_none());
        // right size for a classic request but the length field lies
        let mut bad = classic_request(&[1; 16], &[]);
        bad[3] = 8;
        assert!(parse_query(&bad).is_none());
    }

    #[tokio::test]
    async fn serving_reports_what_it_answered_and_ignored_without_naming_clients() {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = sock.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(serve_with(sock, move |e| {
            let _ = tx.send(e);
        }));
        let c = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        c.send_to(b"hello", server).await.unwrap();
        let wait = Duration::from_secs(3);
        let e = tokio::time::timeout(wait, rx.recv()).await.unwrap();
        assert!(matches!(e, Some(Event::Ignored)), "{e:?}");
        c.send_to(&request(&[5; 12]), server).await.unwrap();
        let e = tokio::time::timeout(wait, rx.recv()).await.unwrap();
        assert!(matches!(e, Some(Event::Answered)), "{e:?}");
    }

    #[tokio::test]
    async fn a_failed_send_is_reported_and_the_next_request_is_still_answered() {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = sock.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut first = true;
        tokio::spawn(serve_loop(
            sock,
            move |e| {
                let _ = tx.send(e);
            },
            move |s, bytes, to| {
                if std::mem::take(&mut first) {
                    return Err(std::io::Error::other("injected: no route"));
                }
                s.try_send_to(bytes, to)
            },
        ));
        let c = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut buf = [0u8; 512];
        let wait = Duration::from_secs(3);
        c.send_to(&request(&[1; 12]), server).await.unwrap();
        let e = tokio::time::timeout(wait, rx.recv()).await.unwrap();
        assert!(matches!(e, Some(Event::SendFailed(_))), "{e:?}");
        c.send_to(&request(&[2; 12]), server).await.unwrap();
        let e = tokio::time::timeout(wait, rx.recv()).await.unwrap();
        assert!(matches!(e, Some(Event::Answered)), "{e:?}");
        let (n, _) = tokio::time::timeout(wait, c.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            parse_response(&buf[..n], &[2; 12]),
            Some(c.local_addr().unwrap())
        );
    }

    #[test]
    fn servers_are_resolved_first_and_check() {
        assert_eq!(resolve_servers(None), (None, None));
        assert_eq!(resolve_servers(Some("  ")), (None, None));
        let (a, b) = resolve_servers(Some("127.0.0.1:3478, 127.0.0.1:3479"));
        assert_eq!(a, Some("127.0.0.1:3478".parse().unwrap()));
        assert_eq!(b, Some("127.0.0.1:3479".parse().unwrap()));
        assert_eq!(
            resolve_servers(Some("nonsense,127.0.0.1:1")).0,
            Some("127.0.0.1:1".parse().unwrap())
        );
    }
}
