// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The desktop's WebRTC answer, made safe to hand to the browser on this computer.
//!
//! The answer names the machine's public address and a UDP port in `a=candidate:` lines. A browser that
//! saw them would send its media straight to the machine, around Link. So the computer rewrites the
//! answer: every candidate is dropped but one, and that one names `127.0.0.1:<port of a socket this
//! computer opened>`. Everything else (ice-ufrag, ice-pwd, fingerprint, codecs) is left as it was.
//!
//! The answer arrives as the body of the `/offer` reply: JSON with an `sdp` field, or the bare SDP.

use std::net::Ipv6Addr;

/// Largest answer carried (a real one is a few KB).
pub const MAX_SDP: usize = 256 * 1024;

const LOOPBACK: &str = "127.0.0.1";

struct Cand<'a> {
    foundation: &'a str,
    priority: &'a str,
    port: u16,
}

/// The fields of an `a=candidate:` line that matter here. `None` for a line that is not a UDP
/// candidate of component 1 on an IPv4 (or named) address; `Err` for a line that is malformed.
fn parse_candidate(line: &str) -> Result<Option<Cand<'_>>, String> {
    let rest = line
        .strip_prefix("a=candidate:")
        .ok_or("not a candidate line")?;
    let f: Vec<&str> = rest.split_whitespace().collect();
    // foundation component transport priority address port typ <type> ...
    if f.len() < 8 || f[6] != "typ" {
        return Err(format!("a candidate line is malformed: {line}"));
    }
    let port: u16 = f[5]
        .parse()
        .map_err(|_| format!("a candidate has no valid port: {line}"))?;
    if !f[2].eq_ignore_ascii_case("udp") || f[1] != "1" {
        return Ok(None);
    }
    if f[4].parse::<Ipv6Addr>().is_ok() || port == 0 {
        return Ok(None);
    }
    Ok(Some(Cand {
        foundation: f[0],
        priority: f[3],
        port,
    }))
}

fn check(sdp: &str) -> Result<(), String> {
    if sdp.len() > MAX_SDP {
        return Err("the desktop's answer is too large".into());
    }
    if sdp.contains('\0') {
        return Err("the desktop's answer is not text".into());
    }
    if !sdp.starts_with("v=0") {
        return Err("the desktop's answer is not a session description".into());
    }
    Ok(())
}

/// The UDP port the answer names (its first UDP host candidate): where the machine should aim the media.
pub fn candidate_port(sdp: &str) -> Result<u16, String> {
    check(sdp)?;
    for line in sdp.lines() {
        if line.starts_with("a=candidate:") {
            if let Some(c) = parse_candidate(line)? {
                return Ok(c.port);
            }
        }
    }
    Err("the desktop's answer names no UDP address to send video to".into())
}

fn rewrite_addr(line: &str, prefix: &str) -> Option<String> {
    // `c=IN IP4 <addr>` / `a=rtcp:<port> IN IP4 <addr>`: the address is the last field.
    let rest = line.strip_prefix(prefix)?;
    let (head, addr) = rest.rsplit_once(' ')?;
    if addr == "0.0.0.0" || addr == LOOPBACK {
        return Some(line.to_string());
    }
    // an IPv6 family label would no longer match the address
    let head = head.replace("IP6", "IP4");
    Some(format!("{prefix}{head} {LOOPBACK}"))
}

/// Rewrite `sdp` so the only candidate is `127.0.0.1:<local_port>`.
pub fn rewrite(sdp: &str, local_port: u16) -> Result<String, String> {
    candidate_port(sdp)?;
    let mut out = String::with_capacity(sdp.len());
    let mut written = false;
    for line in sdp.lines() {
        if line.starts_with("m=") {
            written = false;
        }
        if line.starts_with("a=candidate:") {
            if let (false, Some(c)) = (written, parse_candidate(line)?) {
                written = true;
                out.push_str(&format!(
                    "a=candidate:{} 1 udp {} {LOOPBACK} {local_port} typ host\r\n",
                    c.foundation, c.priority
                ));
            }
            continue;
        }
        if line.starts_with("a=remote-candidates") {
            continue;
        }
        let line = if line.starts_with("c=") {
            rewrite_addr(line, "c=").unwrap_or_else(|| line.to_string())
        } else if line.starts_with("a=rtcp:") {
            rewrite_addr(line, "a=rtcp:").unwrap_or_else(|| line.to_string())
        } else {
            line.to_string()
        };
        out.push_str(&line);
        out.push_str("\r\n");
    }
    Ok(out)
}

/// Where the SDP sits in a reply body.
enum Shape {
    Bare(String),
    Json(serde_json::Value),
}

fn find(body: &[u8]) -> Result<Shape, String> {
    let text = std::str::from_utf8(body).map_err(|_| "the desktop's answer is not text")?;
    let t = text.trim_start();
    if t.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(t)
            .map_err(|_| "the desktop's answer is not valid JSON".to_string())?;
        if v.get("sdp").and_then(|s| s.as_str()).is_none() {
            return Err("the desktop's answer has no session description".into());
        }
        Ok(Shape::Json(v))
    } else {
        Ok(Shape::Bare(t.to_string()))
    }
}

/// The UDP port named by the answer in a reply body.
pub fn body_port(body: &[u8]) -> Result<u16, String> {
    match find(body)? {
        Shape::Bare(s) => candidate_port(&s),
        Shape::Json(v) => candidate_port(v["sdp"].as_str().unwrap_or_default()),
    }
}

/// The reply body with its answer rewritten to the loopback candidate.
pub fn rewrite_body(body: &[u8], local_port: u16) -> Result<Vec<u8>, String> {
    match find(body)? {
        Shape::Bare(s) => Ok(rewrite(&s, local_port)?.into_bytes()),
        Shape::Json(mut v) => {
            let new = rewrite(v["sdp"].as_str().unwrap_or_default(), local_port)?;
            v["sdp"] = serde_json::Value::String(new);
            serde_json::to_vec(&v).map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 203.0.113.7\r\na=rtcp:9 IN IP4 203.0.113.7\r\n\
a=ice-ufrag:UFRAG\r\na=ice-pwd:PASSWORDPASSWORDPASSWORD\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\na=setup:active\r\na=mid:0\r\n\
a=candidate:1 1 udp 2130706431 203.0.113.7 50037 typ host\r\n\
a=candidate:2 1 tcp 1671430143 203.0.113.7 9 typ host tcptype active\r\n\
a=candidate:3 1 udp 2130706431 10.0.0.5 50038 typ host\r\n\
a=end-of-candidates\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 203.0.113.7\r\na=mid:1\r\n\
a=candidate:1 1 udp 2130706431 203.0.113.7 50037 typ host\r\n";

    #[test]
    fn names_the_first_udp_port() {
        assert_eq!(candidate_port(ANSWER), Ok(50037));
    }

    #[test]
    fn only_the_loopback_candidate_remains_and_identity_is_untouched() {
        let out = rewrite(ANSWER, 41234).unwrap();
        let cands: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("a=candidate:"))
            .collect();
        assert_eq!(
            cands,
            [
                "a=candidate:1 1 udp 2130706431 127.0.0.1 41234 typ host",
                "a=candidate:1 1 udp 2130706431 127.0.0.1 41234 typ host"
            ],
            "one per media section"
        );
        for keep in [
            "a=ice-ufrag:UFRAG",
            "a=ice-pwd:PASSWORDPASSWORDPASSWORD",
            "a=fingerprint:sha-256 AA:BB:CC",
            "a=setup:active",
            "a=group:BUNDLE 0 1",
            "a=end-of-candidates",
        ] {
            assert!(out.lines().any(|l| l == keep), "{keep} missing");
        }
        assert!(!out.contains("203.0.113.7"), "a public address leaked");
        assert!(!out.contains("10.0.0.5"), "a private address leaked");
        assert!(!out.contains("50037"), "the machine's port leaked");
        assert!(out.contains("c=IN IP4 127.0.0.1"));
        assert!(out.ends_with("\r\n"));
    }

    #[test]
    fn json_body_keeps_its_other_fields() {
        let body = serde_json::json!({"type": "answer", "sdp": ANSWER, "x": 7}).to_string();
        assert_eq!(body_port(body.as_bytes()), Ok(50037));
        let out = rewrite_body(body.as_bytes(), 4000).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["type"], "answer");
        assert_eq!(v["x"], 7);
        assert!(v["sdp"]
            .as_str()
            .unwrap()
            .contains("127.0.0.1 4000 typ host"));
    }

    #[test]
    fn odd_sdp_is_refused_cleanly() {
        for bad in [
            "",
            "hello",
            "v=0\r\nm=video 9 X\r\n", // no candidate
            "v=0\r\na=candidate:1 1 udp 1 192.0.2.1 notaport typ host\r\n", // bad port
            "v=0\r\na=candidate:1 1 udp\r\n", // truncated
            "v=0\r\na=candidate:1 1 tcp 1 192.0.2.1 9 typ host\r\n", // tcp only
            "v=0\r\na=candidate:1 1 udp 1 ::1 5000 typ host\r\n", // ipv6 only
            "v=0\r\n\0\r\n",
        ] {
            assert!(rewrite(bad, 1).is_err(), "accepted {bad:?}");
            assert!(candidate_port(bad).is_err(), "accepted {bad:?}");
        }
        assert!(rewrite_body(b"{not json", 1).is_err());
        assert!(rewrite_body(b"{\"type\":\"answer\"}", 1).is_err());
        assert!(rewrite_body(&[0xff, 0xfe], 1).is_err());
        let huge = format!("v=0\r\n{}", "a=x\r\n".repeat(MAX_SDP));
        assert!(rewrite(&huge, 1).is_err());
    }
}
