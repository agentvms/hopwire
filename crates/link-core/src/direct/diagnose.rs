// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Why a direct attempt did not come up, in plain words, from what the attempt saw (never from a guess):
//! the addresses each side offered, whether any probe of the peer arrived, what the NAT mapping check said, and how
//! the attempt ended. Two kinds of answer: `cannot` (this network or machine cannot do it; nothing is broken) and a
//! `failed` (something broke; what).

use std::net::IpAddr;

use super::Cand;

/// Why direct is not up. Equality ignores `evidence` (port numbers change with every attempt).
#[derive(Clone, Debug)]
pub struct Why {
    cannot: bool,
    text: String,
    evidence: String,
}

impl PartialEq for Why {
    fn eq(&self, o: &Why) -> bool {
        self.cannot == o.cannot && self.text == o.text
    }
}

impl Eq for Why {}

impl Why {
    pub fn cannot(text: impl Into<String>) -> Why {
        Why {
            cannot: true,
            text: text.into(),
            evidence: String::new(),
        }
    }

    pub fn failed(text: impl Into<String>) -> Why {
        Why {
            cannot: false,
            text: text.into(),
            evidence: String::new(),
        }
    }

    /// True when direct cannot work here (as opposed to a failure).
    pub fn is_cannot(&self) -> bool {
        self.cannot
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn with_evidence(mut self, evidence: impl Into<String>) -> Why {
        self.evidence = evidence.into();
        self
    }

    /// What the attempt saw (addresses offered by each side, probes received, NAT mapping), one line, for diagnosis.
    pub fn evidence(&self) -> &str {
        &self.evidence
    }

    /// The one plain sentence for a person (the long technical reason stays in `text` and behind `avr status --detail`).
    /// `other_way` says how the connection still goes, e.g. `through <the front door's name>`.
    pub fn plain(&self, other_way: &str) -> String {
        if self.cannot {
            format!("A direct connection is not possible from here. Everything still works {other_way}.")
        } else {
            format!("A direct connection was tried and did not get through. Everything still works {other_way}.")
        }
    }

    /// The status words: `platform (direct not possible: ...)` or `platform (direct failed: ...)`.
    pub fn describe(&self) -> String {
        let kind = if self.cannot {
            "direct not possible"
        } else {
            "direct failed"
        };
        format!("platform ({kind}: {})", self.text)
    }
}

/// What a second STUN server said about the NAT of this side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapping {
    /// Not checked (no second server), or a server did not answer.
    Unknown,
    /// Both servers saw the same address and port: one outside port per inside socket (cone).
    Stable,
    /// The servers saw different ports: the NAT picks a new one per destination (symmetric).
    PerDestination,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Computer,
    Machine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stun {
    NotSet,
    NoAnswer,
    Answered,
}

pub enum Outcome {
    /// The peer's program has no `direct` channel.
    NoDirect,
    /// The peer answered `no` with this short code.
    Declined(String),
    /// The introduction itself did not get an answer over the platform session.
    NoAnswer,
    /// The attempt time ran out with no QUIC connection.
    TimedOut,
    /// Anything else, with what failed.
    Failed(String),
}

pub struct Evidence<'a> {
    pub side: Side,
    pub own: &'a [Cand],
    pub peer: &'a [Cand],
    pub stun: Stun,
    /// Valid probes of the peer that reached our socket.
    pub probes_seen: u64,
    pub mapping: Mapping,
    pub outcome: Outcome,
}

/// An address that is neither private, shared (carrier-grade NAT), loopback nor link-local: one the other side can reach.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast()
                || (o[0] == 100 && (64..128).contains(&o[1])))
        }
        IpAddr::V6(a) => {
            let s = a.segments()[0];
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s & 0xffc0) == 0xfe80
                || (s & 0xfe00) == 0xfc00)
        }
    }
}

fn has_public(c: &[Cand]) -> bool {
    c.iter().any(|c| is_public(c.addr.ip()))
}

/// The words, with what the attempt saw attached.
pub fn diagnose(e: &Evidence) -> Why {
    let mut w = decide(e);
    let list = |c: &[Cand]| {
        c.iter()
            .map(|c| format!("{} {}", c.addr, c.kind))
            .collect::<Vec<_>>()
            .join(", ")
    };
    w.evidence = format!(
        "we offered [{}]; peer offered [{}]; probes from peer received: {}; NAT mapping: {}",
        list(e.own),
        list(e.peer),
        e.probes_seen,
        match e.mapping {
            Mapping::Unknown => "not checked",
            Mapping::Stable => "same outside port for every destination",
            Mapping::PerDestination => "a new outside port per destination",
        }
    );
    w
}

fn decide(e: &Evidence) -> Why {
    let me = match e.side {
        Side::Computer => "this computer",
        Side::Machine => "this machine",
    };
    let peer = match e.side {
        Side::Computer => "the machine",
        Side::Machine => "the computer",
    };
    match &e.outcome {
        Outcome::NoDirect => {
            return Why::cannot(format!(
                "{peer}'s program does not support the direct route"
            ))
        }
        Outcome::Declined(code) => {
            return match code.as_str() {
                "disabled" => Why::cannot(format!("{peer} has the direct route turned off")),
                "no-udp" => Why::cannot(format!("{peer} cannot open a UDP port")),
                "busy" => Why::failed(format!(
                    "{peer} was busy with other direct attempts; will try again"
                )),
                "no-port" => Why::failed(format!(
                    "{peer} had no free UDP port in its direct range; will try again"
                )),
                other => Why::failed(format!("{peer} declined: {other}")),
            }
        }
        Outcome::NoAnswer => {
            return Why::failed(format!("{peer} did not answer the introduction in time"))
        }
        Outcome::Failed(what) => return Why::failed(what.clone()),
        Outcome::TimedOut => {}
    }
    // The attempt ran out of time. Packets of the peer reached us: UDP works, so something above it broke.
    if e.probes_seen > 0 {
        return Why::failed(format!(
            "UDP reaches {me} from {peer}, but the direct connection did not complete in time"
        ));
    }
    let (own_pub, peer_pub) = (has_public(e.own), has_public(e.peer));
    if !own_pub && !peer_pub {
        let stun = match e.stun {
            Stun::NotSet => "no STUN server is configured",
            Stun::NoAnswer => "the STUN server did not answer",
            Stun::Answered => "the STUN server only saw private addresses",
        };
        return Why::cannot(format!(
            "neither side has a public address to offer ({stun}), so a direct path cannot be set up"
        ));
    }
    // Only the machine has to be reachable: it never calls out, so the side without a public address that matters is its.
    let machine_pub = if e.side == Side::Computer {
        peer_pub
    } else {
        own_pub
    };
    if !machine_pub {
        return Why::cannot(
            "the machine offers no public address (it has not been told one and has no STUN server), so it cannot be reached directly",
        );
    }
    // The peer is reachable only if its address is not itself behind a NAT that needs our probe to open: when every
    // public address it offered came from STUN (a NAT), a per-destination mapping on our side blocks the punch.
    let peer_behind_nat = e
        .peer
        .iter()
        .all(|c| c.kind == "srflx" || !is_public(c.addr.ip()));
    if e.mapping == Mapping::PerDestination && peer_behind_nat {
        return Why::cannot(
            "your router changes the port for every connection (symmetric NAT), so a direct path is not possible",
        );
    }
    Why::cannot(format!(
        "no UDP got through between {me} and {peer}: the UDP port of {peer} is not reachable, or UDP is blocked on this network"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(addr: &str, kind: &str) -> Cand {
        Cand {
            addr: addr.parse().unwrap(),
            kind: kind.into(),
        }
    }

    fn ev<'a>(own: &'a [Cand], peer: &'a [Cand], outcome: Outcome) -> Evidence<'a> {
        Evidence {
            side: Side::Computer,
            own,
            peer,
            stun: Stun::NotSet,
            probes_seen: 0,
            mapping: Mapping::Unknown,
            outcome,
        }
    }

    #[test]
    fn public_means_reachable_from_outside() {
        for ip in [
            "10.0.0.5",
            "192.168.1.9",
            "172.16.3.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "fe80::1",
            "fd00::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["203.0.113.9", "198.51.100.8", "2001:db8::1"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        // the first address above the shared (carrier-grade NAT) range, written as octets: the tree holds no address outside the documented ones
        assert!(is_public(std::net::Ipv4Addr::new(100, 128, 0, 1).into()));
    }

    #[test]
    fn the_evidence_line_lists_both_sides_and_does_not_change_equality() {
        let own = [c("192.168.1.20:5000", "host")];
        let peer = [c("203.0.113.9:6000", "host")];
        let a = diagnose(&ev(&own, &peer, Outcome::TimedOut));
        assert_eq!(
            a.evidence(),
            "we offered [192.168.1.20:5000 host]; peer offered [203.0.113.9:6000 host]; probes from peer received: 0; NAT mapping: not checked"
        );
        let own2 = [c("192.168.1.20:5001", "host")];
        assert_eq!(a, diagnose(&ev(&own2, &peer, Outcome::TimedOut)));
    }

    #[test]
    fn default_setup_says_neither_side_has_a_public_address() {
        let own = [c("192.168.1.20:5000", "host")];
        let peer = [c("10.0.0.126:6000", "host")];
        let w = diagnose(&ev(&own, &peer, Outcome::TimedOut));
        assert!(w.is_cannot());
        assert_eq!(
            w.describe(),
            "platform (direct not possible: neither side has a public address to offer (no STUN server is configured), so a direct path cannot be set up)"
        );
    }

    #[test]
    fn a_stun_server_that_did_not_answer_is_named() {
        let own = [c("192.168.1.20:5000", "host")];
        let peer = [c("10.0.0.126:6000", "host")];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.stun = Stun::NoAnswer;
        assert!(diagnose(&e)
            .text()
            .contains("the STUN server did not answer"));
    }

    #[test]
    fn a_machine_without_a_public_address_is_named() {
        let own = [
            c("192.168.1.20:5000", "host"),
            c("198.51.100.7:5000", "srflx"),
        ];
        let peer = [c("10.0.0.126:6000", "host")];
        let w = diagnose(&ev(&own, &peer, Outcome::TimedOut));
        assert!(w.is_cannot());
        assert!(
            w.text().starts_with("the machine offers no public address"),
            "{}",
            w.text()
        );
    }

    #[test]
    fn symmetric_nat_is_said_when_the_machine_is_behind_a_nat_too() {
        let own = [
            c("192.168.1.20:5000", "host"),
            c("198.51.100.7:5000", "srflx"),
        ];
        let peer = [c("10.0.0.126:6000", "host"), c("203.0.113.9:6000", "srflx")];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.mapping = Mapping::PerDestination;
        let w = diagnose(&e);
        assert!(w.is_cannot());
        assert!(w.text().contains("symmetric NAT"), "{}", w.text());
        assert!(w.text().contains("changes the port for every connection"));
    }

    #[test]
    fn symmetric_is_not_blamed_when_the_machine_has_a_public_host_address() {
        // our symmetric NAT cannot stop us from calling out to a public address, so a timeout there is something else
        let own = [c("192.168.1.20:5000", "host")];
        let peer = [c("203.0.113.9:6000", "host")];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.mapping = Mapping::PerDestination;
        assert!(diagnose(&e)
            .text()
            .contains("UDP port of the machine is not reachable"));
    }

    #[test]
    fn no_packet_back_from_a_public_machine_is_udp_blocked() {
        let own = [c("192.168.1.20:5000", "host")];
        let peer = [c("203.0.113.9:6000", "host")];
        let w = diagnose(&ev(&own, &peer, Outcome::TimedOut));
        assert!(w.is_cannot());
        assert_eq!(
            w.describe(),
            "platform (direct not possible: no UDP got through between this computer and the machine: the UDP port of the machine is not reachable, or UDP is blocked on this network)"
        );
    }

    #[test]
    fn packets_arrived_but_the_attempt_timed_out_is_a_failure() {
        let own = [c("192.168.1.20:5000", "host")];
        let peer = [c("203.0.113.9:6000", "host")];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.probes_seen = 3;
        let w = diagnose(&e);
        assert!(!w.is_cannot());
        assert!(
            w.describe()
                .starts_with("platform (direct failed: UDP reaches this computer"),
            "{}",
            w.describe()
        );
    }

    #[test]
    fn declines_and_old_peers_have_their_own_words() {
        let none: [Cand; 0] = [];
        let d = |o| diagnose(&ev(&none, &none, o));
        assert_eq!(
            d(Outcome::NoDirect).describe(),
            "platform (direct not possible: the machine's program does not support the direct route)"
        );
        assert_eq!(
            d(Outcome::Declined("disabled".into())).describe(),
            "platform (direct not possible: the machine has the direct route turned off)"
        );
        assert!(d(Outcome::Declined("no-udp".into())).is_cannot());
        assert!(!d(Outcome::Declined("busy".into())).is_cannot());
        assert!(!d(Outcome::Declined("no-port".into())).is_cannot());
        assert!(d(Outcome::Declined("weird".into()))
            .text()
            .contains("declined: weird"));
        assert!(!d(Outcome::NoAnswer).is_cannot());
        assert_eq!(
            d(Outcome::Failed("noise handshake failed".into())).describe(),
            "platform (direct failed: noise handshake failed)"
        );
    }

    #[test]
    fn the_machine_names_its_own_missing_address_not_the_computers() {
        let own = [c("10.0.0.126:6000", "host")];
        let peer = [
            c("192.168.1.20:5000", "host"),
            c("198.51.100.7:5000", "srflx"),
        ];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.side = Side::Machine;
        assert!(diagnose(&e)
            .text()
            .starts_with("the machine offers no public address"));
        // a machine with a public address and a computer that has none: the computer calls out, so this is a UDP matter
        let own = [c("203.0.113.9:6000", "host")];
        let peer = [c("192.168.1.20:5000", "host")];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.side = Side::Machine;
        assert!(diagnose(&e).text().starts_with("no UDP got through"));
    }

    #[test]
    fn the_machine_speaks_about_itself_and_the_computer() {
        let own = [c("198.51.100.1:6000", "host")];
        let peer = [c("203.0.113.9:6000", "host")];
        let mut e = ev(&own, &peer, Outcome::TimedOut);
        e.side = Side::Machine;
        assert!(diagnose(&e)
            .text()
            .contains("this machine and the computer"));
    }
}
