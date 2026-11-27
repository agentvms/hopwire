// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What the hub knows, all of it in memory and all of it counts: connections per address, per rendezvous id the waiting
//! connections, the month's byte count and the pace. No address is kept past its last connection and nothing is written to disk.
//! The id is a keyed hash the pair made; the hub keeps no name, no address and no key next to it.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{oneshot, OwnedSemaphorePermit};
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;

use crate::http::Prefixed;
use crate::mailbox::{MailboxLimits, Mailboxes};

pub type Ws = WebSocketStream<Prefixed>;
pub type IdKey = [u8; 32];

/// Everything that counts one connection against the hub's limits: its slot at the door (`max_connections`), its source address,
/// and its pair id. It travels with the socket when one side hands its connection to the other, so a live pair keeps counting
/// as two connections until both sockets are closed.
pub struct Hold {
    pub id: IdGuard,
    pub _addr: AddrGuard,
    pub _slot: OwnedSemaphorePermit,
}

/// An upgraded connection and what counts it.
pub struct Conn {
    pub ws: Ws,
    pub hold: Hold,
}

/// 20 GB a month and 10 Mbit/s for a pair: what a hosted hub starts from (`--hosted-limits`).
pub const HOSTED_MONTHLY_BYTES: u64 = 20_000_000_000;
pub const HOSTED_BYTES_PER_SEC: u64 = 1_250_000;

#[derive(Clone)]
pub struct Limits {
    /// Relayed bytes per second for one pair, both directions together. `None`: no pace.
    pub bytes_per_sec: Option<u64>,
    /// Relayed bytes per calendar month (UTC) for one pair. `None`: no cap.
    pub monthly_bytes: Option<u64>,
    /// Open connections from one address (an IPv6 address counts as its /64).
    pub per_address: usize,
    /// Open connections in all.
    pub max_connections: usize,
    /// Pairs the hub tracks at once.
    pub max_ids: usize,
    /// Waiting connections of one kind (hosts, joiners) per pair.
    pub max_waiting_per_id: usize,
    /// How long a joiner is held for a host that is not there yet.
    pub join_wait: Duration,
    /// A relayed pair that passes no data this long is closed.
    pub idle: Duration,
    /// How often a waiting host is pinged. It is dropped when a ping goes unanswered for a whole interval.
    pub ping_interval: Duration,
    /// How long a new connection has for its TLS handshake and its request head.
    pub head_timeout: Duration,
    /// How long the hub waits to hand one message to a side that does not read before it closes the pair.
    pub stall: Duration,
    /// Largest WebSocket message the hub accepts; bigger ones close the connection.
    pub max_message: usize,
    pub mailbox: MailboxLimits,
    /// Seconds since the epoch (a test can set it).
    pub now_secs: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            bytes_per_sec: None,
            monthly_bytes: None,
            per_address: 256,
            max_connections: 20_000,
            max_ids: 100_000,
            max_waiting_per_id: 8,
            join_wait: Duration::from_secs(10),
            idle: Duration::from_secs(300),
            ping_interval: Duration::from_secs(60),
            head_timeout: Duration::from_secs(10),
            stall: Duration::from_secs(30),
            max_message: 128 * 1024,
            mailbox: MailboxLimits::default(),
            now_secs: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            }),
        }
    }
}

impl Limits {
    /// The fair-use numbers of a hosted hub; everything else as default.
    pub fn hosted() -> Limits {
        Limits {
            bytes_per_sec: Some(HOSTED_BYTES_PER_SEC),
            monthly_bytes: Some(HOSTED_MONTHLY_BYTES),
            ..Limits::default()
        }
    }
}

/// Why the hub says no, in words a person can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// This pair has used its month.
    MonthlyBytes,
    /// Too many connections from one address.
    Address,
    /// Too many waiting connections for one pair.
    Waiting,
    /// The hub is full.
    Full,
}

impl Refusal {
    pub fn status(self) -> u16 {
        match self {
            Refusal::MonthlyBytes | Refusal::Address | Refusal::Waiting => 429,
            Refusal::Full => 503,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Refusal::MonthlyBytes => "This pair has used all of its relay data for this month. It starts again on the first day of next month.",
            Refusal::Address => "Too many connections come from this address. Close some of them and try again.",
            Refusal::Waiting => "Too many connections are already waiting for this pair.",
            Refusal::Full => "This hub is full right now. Try again in a minute.",
        }
    }

    /// Extra header lines for the answer.
    pub fn extra(self) -> &'static str {
        match self {
            Refusal::Full => "Retry-After: 30\r\n",
            _ => "",
        }
    }
}

/// Which end of a pair a connection is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Host,
    Join,
}

struct Waiter {
    token: u64,
    tx: oneshot::Sender<Conn>,
}

#[derive(Default)]
struct IdEntry {
    hosts: VecDeque<Waiter>,
    joiners: VecDeque<Waiter>,
    conns: usize,
    /// When the pace has caught up with what was sent (a generic-cell-rate clock).
    tat: Option<Instant>,
    month: u32,
    month_bytes: u64,
}

impl IdEntry {
    fn queue(&mut self, side: Side) -> &mut VecDeque<Waiter> {
        match side {
            Side::Host => &mut self.hosts,
            Side::Join => &mut self.joiners,
        }
    }

    fn idle(&self, keep_month: bool) -> bool {
        self.hosts.is_empty()
            && self.joiners.is_empty()
            && self.conns == 0
            && !(keep_month && self.month_bytes > 0)
    }
}

/// What `rendezvous` found.
pub enum Match {
    /// Someone of the other kind was waiting: give them your connection.
    Found(oneshot::Sender<Conn>),
    /// Nobody; you are queued and the receiver gets the other side's connection when it comes.
    Queued(u64, oneshot::Receiver<Conn>),
    /// Nobody, and you did not want to queue.
    Nobody,
    Refused(Refusal),
}

#[derive(Default)]
pub struct Stats {
    pub forwarded: AtomicU64,
    pub buffered: AtomicU64,
    pub buffered_peak: AtomicU64,
    pub pairs_open: AtomicU64,
    pub pairs_total: AtomicU64,
    pub waiting_hosts: AtomicU64,
    pub waiting_joiners: AtomicU64,
    pub connections: AtomicU64,
    pub refused: AtomicU64,
    pub stalled: AtomicU64,
    pub idle_closed: AtomicU64,
    pub dead_closed: AtomicU64,
    pub capped: AtomicU64,
    pub stun_answered: AtomicU64,
    pub stun_ignored: AtomicU64,
}

/// The numbers, copied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub forwarded: u64,
    pub buffered: u64,
    pub buffered_peak: u64,
    pub pairs_open: u64,
    pub pairs_total: u64,
    pub waiting_hosts: u64,
    pub waiting_joiners: u64,
    pub connections: u64,
    pub refused: u64,
    pub stalled: u64,
    pub idle_closed: u64,
    pub dead_closed: u64,
    pub capped: u64,
    pub stun_answered: u64,
    pub stun_ignored: u64,
    pub ids: u64,
    pub mailboxes: u64,
    pub mailbox_messages: u64,
}

pub struct Shared {
    pub limits: Limits,
    pub stats: Stats,
    pub mailboxes: Mailboxes,
    ids: Mutex<HashMap<IdKey, IdEntry>>,
    addrs: Mutex<HashMap<[u8; 16], usize>>,
    next_token: AtomicU64,
}

/// Counts one connection of an address; gives it back when dropped.
pub struct AddrGuard {
    shared: Arc<Shared>,
    key: [u8; 16],
}

impl Drop for AddrGuard {
    fn drop(&mut self) {
        let mut m = self.shared.addrs.lock().unwrap();
        if let Some(n) = m.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.key);
            }
        }
        self.shared
            .stats
            .connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

/// Counts one connection of a pair (waiting or relaying); gives it back when dropped.
pub struct IdGuard {
    shared: Arc<Shared>,
    pub id: IdKey,
}

impl Drop for IdGuard {
    fn drop(&mut self) {
        let keep = self.shared.limits.monthly_bytes.is_some();
        let mut m = self.shared.ids.lock().unwrap();
        if let Some(e) = m.get_mut(&self.id) {
            e.conns = e.conns.saturating_sub(1);
            if e.idle(keep) {
                m.remove(&self.id);
            }
        }
    }
}

/// Removes a queued connection from its queue when dropped (the caller gave up or went away).
pub struct Queued {
    shared: Arc<Shared>,
    id: IdKey,
    side: Side,
    token: u64,
}

impl Drop for Queued {
    fn drop(&mut self) {
        let keep = self.shared.limits.monthly_bytes.is_some();
        let mut m = self.shared.ids.lock().unwrap();
        if let Some(e) = m.get_mut(&self.id) {
            let q = e.queue(self.side);
            if let Some(i) = q.iter().position(|w| w.token == self.token) {
                q.remove(i);
                self.shared.waiting(self.side, false);
            }
            if e.idle(keep) {
                m.remove(&self.id);
            }
        }
    }
}

/// The calendar month of a time, as `year * 12 + month0` (UTC).
pub fn month_of(secs: u64) -> u32 {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // 1..=12
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y * 12 + (m - 1)) as u32
}

impl Shared {
    pub fn new(limits: Limits) -> Arc<Shared> {
        Arc::new(Shared {
            mailboxes: Mailboxes::new(limits.mailbox.clone()),
            limits,
            stats: Stats::default(),
            ids: Mutex::default(),
            addrs: Mutex::default(),
            next_token: AtomicU64::new(1),
        })
    }

    fn month(&self) -> u32 {
        month_of((self.limits.now_secs)())
    }

    fn waiting(&self, side: Side, up: bool) {
        let c = match side {
            Side::Host => &self.stats.waiting_hosts,
            Side::Join => &self.stats.waiting_joiners,
        };
        if up {
            c.fetch_add(1, Ordering::Relaxed);
        } else {
            c.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Count a new connection of `ip`.
    pub fn count_address(self: &Arc<Self>, ip: IpAddr) -> Result<AddrGuard, Refusal> {
        let mut key = [0u8; 16];
        match ip {
            IpAddr::V4(a) => key[..4].copy_from_slice(&a.octets()),
            IpAddr::V6(a) => key[..8].copy_from_slice(&a.octets()[..8]),
        }
        if ip.is_ipv4() {
            key[15] = 4;
        }
        let mut m = self.addrs.lock().unwrap();
        let n = m.entry(key).or_insert(0);
        if *n >= self.limits.per_address {
            if *n == 0 {
                m.remove(&key);
            }
            self.stats.refused.fetch_add(1, Ordering::Relaxed);
            return Err(Refusal::Address);
        }
        *n += 1;
        self.stats.connections.fetch_add(1, Ordering::Relaxed);
        Ok(AddrGuard {
            shared: self.clone(),
            key,
        })
    }

    /// A new connection of a pair: refused when the pair has used its month or the hub tracks as many pairs as it will.
    pub fn admit(self: &Arc<Self>, id: IdKey) -> Result<IdGuard, Refusal> {
        let month = self.month();
        let mut m = self.ids.lock().unwrap();
        if !m.contains_key(&id) && m.len() >= self.limits.max_ids {
            self.stats.refused.fetch_add(1, Ordering::Relaxed);
            return Err(Refusal::Full);
        }
        let e = m.entry(id).or_default();
        if let Some(cap) = self.limits.monthly_bytes {
            if e.month != month {
                e.month = month;
                e.month_bytes = 0;
            }
            if e.month_bytes >= cap {
                let keep = true;
                if e.idle(keep) {
                    m.remove(&id);
                }
                self.stats.refused.fetch_add(1, Ordering::Relaxed);
                self.stats.capped.fetch_add(1, Ordering::Relaxed);
                return Err(Refusal::MonthlyBytes);
            }
        }
        e.conns += 1;
        Ok(IdGuard {
            shared: self.clone(),
            id,
        })
    }

    /// Meet the other kind: take a waiting one of the opposite side, or (when `queue`) wait in line.
    pub fn rendezvous(
        self: &Arc<Self>,
        id: &IdKey,
        side: Side,
        queue: bool,
    ) -> (Match, Option<Queued>) {
        let other = match side {
            Side::Host => Side::Join,
            Side::Join => Side::Host,
        };
        let mut m = self.ids.lock().unwrap();
        let Some(e) = m.get_mut(id) else {
            return (Match::Nobody, None);
        };
        if let Some(w) = e.queue(other).pop_front() {
            self.waiting(other, false);
            return (Match::Found(w.tx), None);
        }
        if !queue {
            return (Match::Nobody, None);
        }
        if e.queue(side).len() >= self.limits.max_waiting_per_id {
            self.stats.refused.fetch_add(1, Ordering::Relaxed);
            return (Match::Refused(Refusal::Waiting), None);
        }
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        e.queue(side).push_back(Waiter { token, tx });
        self.waiting(side, true);
        (
            Match::Queued(token, rx),
            Some(Queued {
                shared: self.clone(),
                id: *id,
                side,
                token,
            }),
        )
    }

    /// Count `n` relayed bytes against the pair's month. `Err` when that goes past the cap.
    pub fn account(&self, id: &IdKey, n: usize) -> Result<(), Refusal> {
        self.stats.forwarded.fetch_add(n as u64, Ordering::Relaxed);
        let Some(cap) = self.limits.monthly_bytes else {
            return Ok(());
        };
        let month = self.month();
        let mut m = self.ids.lock().unwrap();
        let Some(e) = m.get_mut(id) else {
            return Ok(());
        };
        if e.month != month {
            e.month = month;
            e.month_bytes = 0;
        }
        e.month_bytes += n as u64;
        if e.month_bytes > cap {
            self.stats.capped.fetch_add(1, Ordering::Relaxed);
            return Err(Refusal::MonthlyBytes);
        }
        Ok(())
    }

    /// How long to hold back a message of `n` bytes to keep the pair at its pace.
    pub fn delay(&self, id: &IdKey, n: usize) -> Duration {
        let Some(rate) = self.limits.bytes_per_sec.filter(|r| *r > 0) else {
            return Duration::ZERO;
        };
        let now = Instant::now();
        let mut m = self.ids.lock().unwrap();
        let Some(e) = m.get_mut(id) else {
            return Duration::ZERO;
        };
        let cost = Duration::from_secs_f64(n as f64 / rate as f64);
        // a burst of a tenth of a second (at least 64 KiB) goes through at once
        let burst = Duration::from_secs_f64((rate as f64 / 10.0).max(65_536.0) / rate as f64);
        let tat = e.tat.map_or(now, |t| t.max(now)) + cost;
        e.tat = Some(tat);
        tat.saturating_duration_since(now).saturating_sub(burst)
    }

    /// Bytes handed to the hub by one side and not yet written to the other.
    pub fn buffer(&self, n: usize) -> Buffered<'_> {
        let now = self.stats.buffered.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        self.stats.buffered_peak.fetch_max(now, Ordering::Relaxed);
        Buffered {
            stats: &self.stats,
            n,
        }
    }

    /// Forget what is not needed any more: pairs of an older month with nothing open.
    pub fn sweep(&self) {
        let month = self.month();
        let keep = self.limits.monthly_bytes.is_some();
        let mut m = self.ids.lock().unwrap();
        m.retain(|_, e| {
            if e.month != month {
                e.month_bytes = 0;
            }
            !e.idle(keep)
        });
    }

    pub fn snapshot(&self) -> Snapshot {
        let s = &self.stats;
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Snapshot {
            forwarded: g(&s.forwarded),
            buffered: g(&s.buffered),
            buffered_peak: g(&s.buffered_peak),
            pairs_open: g(&s.pairs_open),
            pairs_total: g(&s.pairs_total),
            waiting_hosts: g(&s.waiting_hosts),
            waiting_joiners: g(&s.waiting_joiners),
            connections: g(&s.connections),
            refused: g(&s.refused),
            stalled: g(&s.stalled),
            idle_closed: g(&s.idle_closed),
            dead_closed: g(&s.dead_closed),
            capped: g(&s.capped),
            stun_answered: g(&s.stun_answered),
            stun_ignored: g(&s.stun_ignored),
            ids: self.ids.lock().unwrap().len() as u64,
            mailboxes: self.mailboxes.len() as u64,
            mailbox_messages: self.mailboxes.messages(),
        }
    }
}

pub struct Buffered<'a> {
    stats: &'a Stats,
    n: usize,
}

impl Drop for Buffered<'_> {
    fn drop(&mut self) {
        self.stats
            .buffered
            .fetch_sub(self.n as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_numbers_follow_the_calendar() {
        // 1970-01-01, 2026-11-27, 2026-12-01, 2027-01-01, a leap day
        assert_eq!(month_of(0), 1970 * 12);
        assert_eq!(month_of(1_795_000_000), 2026 * 12 + 10); // 2026-11-18
        assert_eq!(month_of(1_796_083_200), 2026 * 12 + 11); // 2026-12-01 00:00:00
        assert_eq!(month_of(1_796_083_199), 2026 * 12 + 10);
        assert_eq!(month_of(1_798_761_600), 2027 * 12); // 2027-01-01
        assert_eq!(month_of(951_782_400), 2000 * 12 + 1); // 2000-02-29
    }

    #[tokio::test]
    async fn a_pair_that_used_its_month_is_refused_until_the_month_turns() {
        let now = Arc::new(Mutex::new(1_795_000_000u64));
        let n = now.clone();
        let s = Shared::new(Limits {
            monthly_bytes: Some(1000),
            now_secs: Arc::new(move || *n.lock().unwrap()),
            ..Limits::default()
        });
        let id = [7u8; 32];
        let g = s.admit(id).unwrap();
        assert!(s.account(&id, 600).is_ok());
        assert_eq!(s.account(&id, 600), Err(Refusal::MonthlyBytes));
        drop(g);
        assert_eq!(s.admit(id).err(), Some(Refusal::MonthlyBytes));
        *now.lock().unwrap() = 1_796_083_200; // next month
        assert!(s.admit(id).is_ok());
    }

    #[tokio::test]
    async fn the_address_cap_counts_open_connections_and_forgets_closed_ones() {
        let s = Shared::new(Limits {
            per_address: 2,
            ..Limits::default()
        });
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        let (a, _b) = (s.count_address(ip).unwrap(), s.count_address(ip).unwrap());
        assert_eq!(s.count_address(ip).err(), Some(Refusal::Address));
        assert!(s.count_address("203.0.113.6".parse().unwrap()).is_ok());
        drop(a);
        assert!(s.count_address(ip).is_ok());
        // IPv6: the whole /64 is one address
        let v6: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let w6: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let (_x, _y) = (s.count_address(v6).unwrap(), s.count_address(w6).unwrap());
        assert!(s.count_address(v6).is_err());
    }

    #[tokio::test]
    async fn nothing_is_kept_once_the_last_connection_is_gone() {
        let s = Shared::new(Limits::default());
        let ip: IpAddr = "198.51.100.1".parse().unwrap();
        let (a, g) = (s.count_address(ip).unwrap(), s.admit([1; 32]).unwrap());
        assert_eq!(s.snapshot().ids, 1);
        drop((a, g));
        let snap = s.snapshot();
        assert_eq!((snap.ids, snap.connections), (0, 0));
        assert!(s.addrs.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_pace_holds_a_pair_back_after_its_burst() {
        let s = Shared::new(Limits {
            bytes_per_sec: Some(100_000),
            ..Limits::default()
        });
        let id = [2u8; 32];
        let _g = s.admit(id).unwrap();
        assert_eq!(s.delay(&id, 10_000), Duration::ZERO);
        let d = s.delay(&id, 100_000);
        // 0.1 s already owed, 1 s more for this message, minus the 0.655 s burst that goes through at once
        assert!(
            d > Duration::from_millis(400) && d < Duration::from_millis(500),
            "{d:?}"
        );
    }
}
