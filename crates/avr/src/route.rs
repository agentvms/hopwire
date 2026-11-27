// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Which route the running service is on, for `avr status`, and the direct-route settings.
//!
//! The service (`avr run`) writes `<config dir>/machines/<id>/route` (the machine's own folder) whenever the route changes and removes it
//! when it stops; `avr status` is a different process and only reads it.

use std::path::{Path, PathBuf};

use link_core::direct::{DirectConfig, RouteInfo};

use crate::config::Config;

pub fn path(dir: &Path) -> PathBuf {
    dir.join("route")
}

/// What the connection to the machine is, as the service saw it last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Connected,
    Connecting,
    /// Could not connect, for a reason that has no word of its own (it retries).
    Offline,
    /// The machine is switched off (it is waking).
    Stopped,
    /// The machine no longer exists.
    Gone,
    /// The platform refused this computer's sign-in.
    Refused,
    NoAnswer,
}

impl LinkKind {
    const ALL: [(&'static str, LinkKind); 7] = [
        ("connected", LinkKind::Connected),
        ("connecting", LinkKind::Connecting),
        ("offline", LinkKind::Offline),
        ("stopped", LinkKind::Stopped),
        ("gone", LinkKind::Gone),
        ("refused", LinkKind::Refused),
        ("noanswer", LinkKind::NoAnswer),
    ];

    fn code(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, k)| *k == self)
            .map_or("offline", |(c, _)| c)
    }
}

/// What the service wrote to `link`: a code on the first line, the plain sentence on the second. A file an older
/// service wrote has only the sentence.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkFact {
    pub kind: LinkKind,
    pub words: String,
}

/// What the service says about its connection, for `avr status` and the machine picker.
pub fn write_link(dir: &Path, kind: LinkKind, words: &str) {
    let _ = std::fs::write(dir.join("link"), format!("{}\n{words}\n", kind.code()));
}

pub fn read_link(dir: &Path) -> Option<LinkFact> {
    let t = std::fs::read_to_string(dir.join("link")).ok()?;
    let mut lines = t.lines();
    let first = lines.next()?.trim();
    if let Some((_, kind)) = LinkKind::ALL.iter().find(|(c, _)| *c == first) {
        let words = lines.next().unwrap_or("").trim().to_string();
        return Some(LinkFact { kind: *kind, words });
    }
    // the older one-line form
    let kind = if first.starts_with("connected") {
        LinkKind::Connected
    } else if first.starts_with("connecting") {
        LinkKind::Connecting
    } else {
        LinkKind::Offline
    };
    (!first.is_empty()).then(|| LinkFact {
        kind,
        words: first.to_string(),
    })
}

/// For tests: write the older one-line form.
#[cfg(test)]
pub fn write_state(dir: &Path, line: &str) {
    let _ = std::fs::write(dir.join("link"), format!("{line}\n"));
}

pub fn clear_state(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("link"));
}

/// Record the route in words: `direct (srflx)` or `platform`.
pub fn write(dir: &Path, info: &RouteInfo) {
    // line 1: the words as they always were; line 2: the plain sentence for a person, when there is a reason
    let plain = info
        .why
        .as_ref()
        .map(|w| format!("{}\n", w.plain(crate::provider::words().route_name)))
        .unwrap_or_default();
    let _ = std::fs::write(path(dir), format!("{}\n{plain}", info.describe()));
    // What the last attempt saw, for `scripts/home-direct-check.sh` and bug reports: addresses and counters, no secrets.
    let detail = dir.join("route-detail");
    match info
        .why
        .as_ref()
        .map(|w| w.evidence())
        .filter(|e| !e.is_empty())
    {
        Some(e) => {
            let _ = std::fs::write(detail, format!("{e}\n"));
        }
        None => {
            let _ = std::fs::remove_file(detail);
        }
    }
}

pub fn clear(dir: &Path) {
    let _ = std::fs::remove_file(path(dir));
    let _ = std::fs::remove_file(dir.join("route-detail"));
}

/// What the service last reported, if anything: the route in the words it always had (the first line).
#[cfg(test)]
pub fn read(dir: &Path) -> Option<String> {
    let t = std::fs::read_to_string(path(dir)).ok()?;
    let first = t.lines().next()?.trim();
    (!first.is_empty()).then(|| first.to_string())
}

/// The route as a person is told it: which way, the reason in plain words, and (for support) the full reason.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteFacts {
    /// `through <the other side's name>` (`Words::route_name`) or `direct`.
    pub way: &'static str,
    pub plain: Option<String>,
    /// For a direct route the addresses of the pair in use (`10.0.0.151:51820 -> 203.0.113.5:4000`); `None` for the
    /// platform route and for a route file an older service wrote (no addresses).
    pub addrs: Option<String>,
    /// The technical reason and what the attempt saw, for `avr status --detail`.
    pub detail: Option<String>,
}

pub fn read_facts(dir: &Path) -> Option<RouteFacts> {
    let t = std::fs::read_to_string(path(dir)).ok()?;
    let mut lines = t.lines();
    let first = lines.next()?.trim().to_string();
    if first.is_empty() {
        return None;
    }
    let way = if first.starts_with("direct") {
        "direct"
    } else {
        crate::provider::words().route_name
    };
    let plain = lines
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty());
    let evidence = std::fs::read_to_string(dir.join("route-detail"))
        .ok()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty());
    let detail = (first != "platform"
        && first != "direct (host)"
        && !first.starts_with("direct ("))
    .then(|| match evidence {
        Some(e) => format!("{first}. {e}"),
        None => first.clone(),
    });
    // `direct (host) 10.0.0.151:51820 -> 203.0.113.5:4000`: whatever follows the kind is the pair; an older file has none.
    let addrs = first
        .strip_prefix("direct (")
        .and_then(|rest| rest.split_once(')'))
        .map(|(_, a)| a.trim().to_string())
        .filter(|a| !a.is_empty());
    Some(RouteFacts {
        way,
        plain,
        addrs,
        detail,
    })
}

/// The direct-route settings: on unless `direct=off`; the STUN server from `AVR_STUN` or the
/// `stun` setting (`host:port`, optionally a second `,host:port` that only checks the NAT's mapping; `stun=off` or an
/// empty `AVR_STUN` offers host addresses only). With neither, the provider's own server (`Provider::default_stun`) when this
/// computer is signed in at the provider's default address, so a home computer learns its public address with no extra setup.
pub fn direct_config(cfg: &Config) -> Option<DirectConfig> {
    direct_from(
        cfg,
        std::env::var("AVR_STUN").ok(),
        &crate::app::platform_for(cfg),
        std::env::var("AVR_ADVERTISE").ok().as_deref(),
    )
}

/// The direct-route settings for a paired computer (`docs/direct.md`, "Between paired computers"): on unless `direct=off` (in
/// `<config dir>/peer-config`, or `AVR_DIRECT=off`). STUN: `AVR_STUN` or the `stun` setting, else the hub the pair went through, on UDP 3478 (what `link-hub` answers on;
/// `stun=off` offers host addresses only). A hub on this very computer (loopback) means there is no router between the two programs:
/// nothing to punch, so no direct attempt unless a STUN server was asked for by name.
pub fn peer_direct_config(cfg: &Config, hub: &str) -> Option<DirectConfig> {
    peer_direct_from(
        cfg,
        hub,
        std::env::var("AVR_DIRECT").ok().as_deref(),
        std::env::var("AVR_STUN").ok(),
        std::env::var("AVR_ADVERTISE").ok().as_deref(),
    )
}

fn peer_direct_from(
    cfg: &Config,
    hub: &str,
    env_direct: Option<&str>,
    env_stun: Option<String>,
    advertise: Option<&str>,
) -> Option<DirectConfig> {
    if cfg.direct.as_deref() == Some("off") || env_direct.map(str::trim) == Some("off") {
        return None;
    }
    let named = env_stun.or_else(|| cfg.stun.clone());
    let host = hub_host(hub);
    let on_this_computer = host.as_deref().is_none_or(|h| {
        h == "localhost"
            || h.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if on_this_computer && named.is_none() {
        return None;
    }
    let want = named.or_else(|| host.map(|h| format!("{h}:{HUB_STUN_PORT}")));
    let (stun, stun_check) = link_core::stun::resolve_servers(want.as_deref());
    Some(DirectConfig {
        stun,
        stun_check,
        extra_hosts: advertised(advertise),
        ..DirectConfig::default()
    })
}

/// The UDP port a hub answers STUN on unless it was started with another (`link-hub --stun-bind`).
pub const HUB_STUN_PORT: u16 = 3478;

/// `wss://hub.example:8443` -> `hub.example` (an IPv6 address without its brackets).
fn hub_host(hub: &str) -> Option<String> {
    let rest = hub.split_once("://").map_or(hub, |(_, r)| r);
    let authority = rest.split(['/', '?']).next()?;
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
    };
    (!host.is_empty()).then(|| host.to_string())
}

/// `direct_config` with the environment handed in, so tests choose the platform and never resolve the built-in server.
fn direct_from(
    cfg: &Config,
    env_stun: Option<String>,
    platform: &str,
    advertise: Option<&str>,
) -> Option<DirectConfig> {
    if cfg.direct.as_deref() == Some("off") {
        return None;
    }
    // `AVR_STUN` set wins over everything, and set but empty means none (what the tests use to stay off the network).
    let want = stun_wanted(env_stun.or_else(|| cfg.stun.clone()), platform);
    let (stun, stun_check) = link_core::stun::resolve_servers(want.as_deref());
    Some(DirectConfig {
        stun,
        stun_check,
        extra_hosts: advertised(advertise),
        ..DirectConfig::default()
    })
}

/// The STUN setting to use: what was configured, else the provider's server, but only for its default platform (a
/// computer signed in somewhere else, a test platform on loopback, never talks to ours unasked).
fn stun_wanted(configured: Option<String>, platform: &str) -> Option<String> {
    configured.or_else(|| crate::provider::provider().default_stun(platform))
}

/// `a.b.c.d,e.f.g.h`: addresses to offer besides the detected one (unparsable entries are ignored).
pub fn advertised(list: Option<&str>) -> Vec<std::net::IpAddr> {
    list.unwrap_or_default()
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_words_round_trip_through_the_file() {
        let d = std::env::temp_dir().join(format!("avr-route-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(read(&d), None);
        write(&d, &RouteInfo::platform());
        assert_eq!(read(&d).as_deref(), Some("platform"));
        write(&d, &RouteInfo::direct("srflx", None, None));
        assert_eq!(read(&d).as_deref(), Some("direct (srflx)"));
        clear(&d);
        assert_eq!(read(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn raw_route_file(tag: &str, text: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-route-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(path(&d), text).unwrap();
        d
    }

    #[test]
    fn a_direct_line_with_addresses_reads_as_direct_with_the_addresses_and_no_detail() {
        let d = std::env::temp_dir().join(format!("avr-route-addr-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let sa = |s: &str| Some(s.parse().unwrap());
        write(
            &d,
            &RouteInfo::direct("host", sa("10.0.0.151:51820"), sa("203.0.113.5:4000")),
        );
        assert_eq!(
            read(&d).as_deref(),
            Some("direct (host) 10.0.0.151:51820 -> 203.0.113.5:4000")
        );
        let f = read_facts(&d).unwrap();
        assert_eq!(f.way, "direct");
        assert_eq!(f.detail, None);
        assert_eq!(
            f.addrs.as_deref(),
            Some("10.0.0.151:51820 -> 203.0.113.5:4000")
        );
        write(
            &d,
            &RouteInfo::direct("srflx", sa("[fe80::1]:51820"), sa("[2001:db8::5]:4000")),
        );
        let f = read_facts(&d).unwrap();
        assert_eq!(
            f.addrs.as_deref(),
            Some("[fe80::1]:51820 -> [2001:db8::5]:4000")
        );
        // one side not known: the line keeps the other, and reads the same way
        write(
            &d,
            &RouteInfo::direct("srflx", None, sa("203.0.113.5:4000")),
        );
        let f = read_facts(&d).unwrap();
        assert_eq!((f.way, f.detail), ("direct", None));
        assert_eq!(f.addrs.as_deref(), Some("-> 203.0.113.5:4000"));
        clear(&d);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_route_file_without_addresses_reads_as_it_always_did() {
        for (tag, text) in [
            ("old-host", "direct (host)\n"),
            ("old-srflx", "direct (srflx)\n"),
        ] {
            let d = raw_route_file(tag, text);
            let f = read_facts(&d).unwrap();
            assert_eq!(
                (f.way, f.addrs, f.detail, f.plain),
                ("direct", None, None, None)
            );
            let _ = std::fs::remove_dir_all(&d);
        }
        let d = raw_route_file("old-platform", "platform\n");
        let f = read_facts(&d).unwrap();
        assert_eq!(
            (f.way, f.addrs, f.detail),
            (crate::provider::words().route_name, None, None)
        );
        let _ = std::fs::remove_dir_all(&d);
        let d = raw_route_file(
            "plat-why",
            "platform (direct failed: boom)\nA direct connection was tried and did not get through.\n",
        );
        let f = read_facts(&d).unwrap();
        assert_eq!(f.way, crate::provider::words().route_name);
        assert_eq!(f.addrs, None);
        assert_eq!(f.detail.as_deref(), Some("platform (direct failed: boom)"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_three_cases_are_said_in_plain_words_and_the_evidence_goes_to_its_own_file() {
        use link_core::direct::Why;
        let d = std::env::temp_dir().join(format!("avr-route3-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // (a) direct
        let direct = RouteInfo::direct("host", None, None);
        write(&d, &direct);
        assert_eq!(read(&d).as_deref(), Some("direct (host)"));
        // (b) cannot work from here, with the reason
        write(
            &d,
            &RouteInfo::platform_why(Why::cannot(
                "your router changes the port for every connection (symmetric NAT), so a direct path is not possible",
            )),
        );
        assert_eq!(
            read(&d).as_deref(),
            Some("platform (direct not possible: your router changes the port for every connection (symmetric NAT), so a direct path is not possible)")
        );
        // (c) a real failure, with what failed
        write(
            &d,
            &RouteInfo::platform_because("the machine sent a bad answer"),
        );
        assert_eq!(
            read(&d).as_deref(),
            Some("platform (direct failed: the machine sent a bad answer)")
        );
        assert!(!d.join("route-detail").exists(), "no evidence, no file");
        write(
            &d,
            &RouteInfo::platform_why(
                Why::cannot("x").with_evidence("we offered [a]; peer offered [b]"),
            ),
        );
        assert_eq!(
            std::fs::read_to_string(d.join("route-detail")).unwrap(),
            "we offered [a]; peer offered [b]\n"
        );
        write(&d, &RouteInfo::platform());
        assert!(
            !d.join("route-detail").exists(),
            "stale evidence is removed"
        );
        clear(&d);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_link_fact_round_trips_and_an_older_one_line_file_still_reads() {
        let d = std::env::temp_dir().join(format!("avr-link-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(read_link(&d), None);
        for (k, w) in [
            (
                LinkKind::Connected,
                "connected: the machine can see the folder",
            ),
            (LinkKind::Gone, "this machine no longer exists"),
            (LinkKind::Refused, "x"),
        ] {
            write_link(&d, k, w);
            assert_eq!(
                read_link(&d),
                Some(LinkFact {
                    kind: k,
                    words: w.into()
                })
            );
        }
        std::fs::write(
            d.join("link"),
            "connected: the machine can see the folder\n",
        )
        .unwrap();
        assert_eq!(read_link(&d).unwrap().kind, LinkKind::Connected);
        std::fs::write(d.join("link"), "not connected (x); retrying.\n").unwrap();
        assert_eq!(read_link(&d).unwrap().kind, LinkKind::Offline);
        clear_state(&d);
        assert_eq!(read_link(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_paired_computer_asks_the_hub_it_paired_through_unless_told_otherwise() {
        let hub = "wss://203.0.113.9:8443";
        let c = Config::default();
        let on = peer_direct_from(&c, hub, None, None, None).unwrap();
        assert_eq!(on.stun, Some("203.0.113.9:3478".parse().unwrap()));
        // named: the setting, then the environment
        let named = Config {
            stun: Some("198.51.100.1:3479".into()),
            ..Config::default()
        };
        let n = peer_direct_from(&named, hub, None, None, None).unwrap();
        assert_eq!(n.stun, Some("198.51.100.1:3479".parse().unwrap()));
        let e = peer_direct_from(&named, hub, None, Some("198.51.100.2:1".into()), None).unwrap();
        assert_eq!(e.stun, Some("198.51.100.2:1".parse().unwrap()));
        // off: none (host addresses only)
        let o = peer_direct_from(&c, hub, None, Some("off".into()), None).unwrap();
        assert_eq!(o.stun, None);
        // direct=off, in the setting or the environment, is no direct attempt at all
        let off = Config {
            direct: Some("off".into()),
            ..Config::default()
        };
        assert!(peer_direct_from(&off, hub, None, None, None).is_none());
        assert!(peer_direct_from(&c, hub, Some("off"), None, None).is_none());
        // a hub on this computer has no router in between: nothing to try, unless a server was named
        for h in ["ws://127.0.0.1:9", "ws://localhost:9", "ws://[::1]:9"] {
            assert!(peer_direct_from(&c, h, None, None, None).is_none(), "{h}");
            assert!(peer_direct_from(&c, h, None, Some("127.0.0.1:1".into()), None).is_some());
        }
    }

    #[test]
    fn the_hub_host_is_read_out_of_its_address() {
        assert_eq!(
            hub_host("wss://hub.example").as_deref(),
            Some("hub.example")
        );
        assert_eq!(
            hub_host("wss://hub.example:8443/x").as_deref(),
            Some("hub.example")
        );
        assert_eq!(
            hub_host("ws://[2001:db8::1]:80").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(hub_host("ws://").as_deref(), None);
    }

    #[test]
    fn advertised_addresses_are_read_and_junk_is_ignored() {
        assert_eq!(advertised(Some("203.0.113.5, nope,198.51.100.2")).len(), 2);
        assert!(advertised(None).is_empty());
    }

    #[test]
    fn what_is_configured_wins_and_nothing_is_offered_unasked() {
        let theirs = || Some("127.0.0.1:3478".to_string());
        // no provider, or a platform that is not the provider's default (a test one on loopback): nothing unasked
        assert_eq!(stun_wanted(None, "http://127.0.0.1:9999"), None);
        assert_eq!(stun_wanted(None, "https://other.example"), None);
        // anything configured wins, `off` and empty included (they resolve to no server)
        assert_eq!(stun_wanted(theirs(), "https://other.example"), theirs());
        for none in ["off", ""] {
            let w = stun_wanted(Some(none.into()), "https://other.example");
            assert_eq!(link_core::stun::resolve_servers(w.as_deref()), (None, None));
        }
    }

    /// The environment and the saved setting, in order, without resolving the built-in server (no DNS in tests).
    #[test]
    fn the_direct_settings_follow_env_then_setting_then_platform() {
        let loopback = "http://127.0.0.1:9";
        let mut c = Config::default();
        let on = direct_from(&c, None, loopback, Some("203.0.113.5")).unwrap();
        assert_eq!((on.stun, on.extra_hosts.len()), (None, 1));
        c.stun = Some("127.0.0.1:3478".into());
        let saved = Some("127.0.0.1:3478".parse().unwrap());
        assert_eq!(direct_from(&c, None, loopback, None).unwrap().stun, saved);
        // the environment wins over the setting; set but empty means none
        let env = Some("127.0.0.1:4000".to_string());
        let want = Some("127.0.0.1:4000".parse().unwrap());
        assert_eq!(direct_from(&c, env, loopback, None).unwrap().stun, want);
        let empty = Some(String::new());
        assert_eq!(direct_from(&c, empty, loopback, None).unwrap().stun, None);
        c.direct = Some("off".into());
        assert!(direct_from(&c, None, loopback, None).is_none());
    }
}
