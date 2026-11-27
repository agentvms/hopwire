// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What is connected to a paired computer right now (`hopwire route <peer>`, `status --detail`).
//!
//! Every program that holds sessions with a paired computer (the background service answering it, a command or a mount reaching out)
//! writes what it holds to `<config dir>/live/<peer id>.<pid>.<n>` every half second while it holds any: one line per session with its
//! route (`direct` or `relay`), the two addresses and the bytes the session has sent and received, taken from the session's own
//! counters. The file is the program's own, 0600, replaced whole; the program removes it when it stops, and a reader ignores one that is
//! not fresh. Nothing listens and nothing is sent anywhere: `route` and `status` are other processes that only read these files.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use link_core::{PublicKey, Route, Session};

use crate::{peers, store};

/// Folder (in the config folder) the files live in.
pub const DIR: &str = "live";
/// How often a program writes what it holds.
pub const EVERY: Duration = Duration::from_millis(500);
/// A file older than this was left by a program that is gone.
pub const FRESH: Duration = Duration::from_secs(4);

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Which side started the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// This computer reached out (a command, a mount).
    Out,
    /// The peer reached this computer (the background service answered).
    In,
}

impl Way {
    fn word(self) -> &'static str {
        match self {
            Way::Out => "out",
            Way::In => "in",
        }
    }
}

/// One live session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub way: Way,
    /// `direct` or `relay`.
    pub route: String,
    pub local: Option<SocketAddr>,
    pub remote: Option<SocketAddr>,
    pub sent: u64,
    pub received: u64,
    /// Seconds the session has been up.
    pub age: u64,
}

/// The words of a session's route toward a paired computer: the hub's relay is "relay".
pub fn route_word(r: Route) -> &'static str {
    match r {
        Route::Direct => "direct",
        Route::Platform => "relay",
    }
}

fn row_of(way: Way, s: &Session) -> Row {
    let (c, a) = (s.counters(), s.addrs());
    Row {
        way,
        route: route_word(s.route()).to_string(),
        local: a.local,
        remote: a.remote,
        sent: c.sent,
        received: c.received,
        age: s.age().as_secs(),
    }
}

fn addr_word(a: Option<SocketAddr>) -> String {
    a.map_or("-".to_string(), |a| a.to_string())
}

fn render(key: &PublicKey, rows: &[Row], note: Option<(Way, &str)>) -> String {
    let mut t = format!("hopwire-live 1\npeer {key}\n");
    if let Some((way, n)) = note {
        t.push_str(&format!("note {} {}\n", way.word(), n.replace('\n', " ")));
    }
    for r in rows {
        t.push_str(&format!(
            "conn {} {} {} {} {} {} {}\n",
            r.way.word(),
            r.route,
            addr_word(r.local),
            addr_word(r.remote),
            r.sent,
            r.received,
            r.age
        ));
    }
    t
}

/// What one program wrote about one paired computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub key: PublicKey,
    pub rows: Vec<Row>,
    /// Why the connection is not direct, in words, per side (`out: relay (direct failed: ...)`).
    pub notes: Vec<String>,
}

fn parse(text: &str) -> Option<Held> {
    let mut lines = text.lines();
    if lines.next()? != "hopwire-live 1" {
        return None;
    }
    let key = PublicKey::from_hex(lines.next()?.strip_prefix("peer ")?)?;
    let lines: Vec<&str> = lines.collect();
    let notes = lines
        .iter()
        .filter_map(|l| l.strip_prefix("note "))
        .map(|n| n.replacen(' ', ": ", 1))
        .collect();
    let rows = lines
        .into_iter()
        .filter_map(|l| {
            let mut w = l.strip_prefix("conn ")?.split_whitespace();
            let way = match w.next()? {
                "out" => Way::Out,
                "in" => Way::In,
                _ => return None,
            };
            let route = w.next()?.to_string();
            let addr = |s: &str| s.parse::<SocketAddr>().ok();
            let (local, remote) = (addr(w.next()?), addr(w.next()?));
            Some(Row {
                way,
                route,
                local,
                remote,
                sent: w.next()?.parse().ok()?,
                received: w.next()?.parse().ok()?,
                age: w.next()?.parse().ok()?,
            })
        })
        .collect();
    Some(Held { key, rows, notes })
}

fn live_dir(dir: &Path) -> PathBuf {
    dir.join(DIR)
}

fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = temp_of(path);
    link_core::keys::write_private(&tmp, text.as_bytes(), false)?;
    std::fs::rename(&tmp, path)
}

/// Where `path` is written before it replaces the published file: one name per destination (never shared between two keepers), and
/// `read` skips it.
fn temp_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Keeps the files of one program up to date while it lives; its files go when this is dropped.
pub struct Keeper {
    task: Option<tokio::task::JoinHandle<()>>,
    written: std::sync::Arc<std::sync::Mutex<HashSet<PathBuf>>>,
}

impl Keeper {
    /// Hand the writing over to `server`: it goes on for as long as the server lives. Its files are left for a reader to find stale
    /// once the server is dropped (`clear` removes them when the program stops on purpose).
    pub fn bind_to(mut self, server: &link_core::Server) {
        if let Some(task) = self.task.take() {
            server.attach(task);
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        for f in self.written.lock().unwrap().drain() {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// Write, every `EVERY`, what `sessions()` holds, one file per paired computer. Call inside the tokio runtime.
pub fn keep(
    dir: &Path,
    way: Way,
    sessions: impl Fn() -> Vec<Session> + Send + 'static,
    note: impl Fn() -> Option<String> + Send + 'static,
) -> Keeper {
    let live = live_dir(dir);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let written: std::sync::Arc<std::sync::Mutex<HashSet<PathBuf>>> = Default::default();
    let w = written.clone();
    let task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(EVERY);
        loop {
            tick.tick().await;
            publish(&live, way, &sessions(), note().as_deref(), (pid, seq), &w);
        }
    });
    Keeper {
        task: Some(task),
        written,
    }
}

fn publish(
    live: &Path,
    way: Way,
    sessions: &[Session],
    note: Option<&str>,
    (pid, seq): (u32, u64),
    written: &std::sync::Mutex<HashSet<PathBuf>>,
) {
    let mut groups: Vec<(PublicKey, Vec<Row>)> = Vec::new();
    for s in sessions.iter().filter(|s| !s.is_closed()) {
        let key = s.remote_key();
        let row = row_of(way, s);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((key, vec![row])),
        }
    }
    let mut now = HashSet::new();
    if !groups.is_empty() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let _ = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(live);
        }
        #[cfg(not(unix))]
        let _ = std::fs::create_dir_all(live);
    }
    for (key, rows) in &groups {
        let path = live.join(format!("{}.{pid}.{seq}", store::id_of(&key.to_string())));
        if write_file(&path, &render(key, rows, note.map(|n| (way, n)))).is_ok() {
            now.insert(path);
        }
    }
    let mut w = written.lock().unwrap();
    for gone in w.difference(&now) {
        let _ = std::fs::remove_file(gone);
    }
    *w = now;
}

/// Remove the files this process left (it is stopping on purpose).
pub fn clear(dir: &Path) {
    let suffix = format!(".{}.", std::process::id());
    let Ok(rd) = std::fs::read_dir(live_dir(dir)) else {
        return;
    };
    for e in rd.flatten() {
        if e.file_name().to_string_lossy().contains(&suffix) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Everything fresh, as (peer, its sessions), the sessions of every program together.
pub fn read(dir: &Path) -> Vec<Held> {
    let Ok(rd) = std::fs::read_dir(live_dir(dir)) else {
        return Vec::new();
    };
    let mut out: Vec<Held> = Vec::new();
    let mut names: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    names.sort();
    for p in names {
        if p.extension().is_some_and(|e| e == "tmp") {
            continue;
        }
        let fresh = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age <= FRESH);
        if !fresh {
            continue;
        }
        let Some(held) = std::fs::read_to_string(&p).ok().and_then(|t| parse(&t)) else {
            continue;
        };
        match out.iter_mut().find(|h| h.key == held.key) {
            Some(all) => {
                all.rows.extend(held.rows);
                all.notes.extend(held.notes);
            }
            None => out.push(held),
        }
    }
    out
}

fn table(rows: &[Row], indent: &str) -> String {
    let head = ["route", "way", "local", "remote", "sent", "received", "up"];
    let body: Vec<[String; 7]> = rows
        .iter()
        .map(|r| {
            [
                r.route.clone(),
                r.way.word().to_string(),
                addr_word(r.local),
                addr_word(r.remote),
                r.sent.to_string(),
                r.received.to_string(),
                format!("{}s", r.age),
            ]
        })
        .collect();
    let widths: Vec<usize> = (0..7)
        .map(|i| {
            body.iter()
                .map(|r| r[i].len())
                .chain(std::iter::once(head[i].len()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: Vec<&str>| {
        let mut s = String::from(indent);
        for (i, c) in cells.iter().enumerate() {
            if i > 0 {
                s.push_str("  ");
            }
            s.push_str(&format!("{c:<w$}", w = widths[i]));
        }
        format!("{}\n", s.trim_end())
    };
    let mut out = line(head.to_vec());
    for r in &body {
        out.push_str(&line(r.iter().map(String::as_str).collect()));
    }
    out
}

fn plural(n: usize) -> String {
    if n == 1 {
        "1 live connection".into()
    } else {
        format!("{n} live connections")
    }
}

/// `<bin> route <peer>`: every live connection to that paired computer, or the plain reason there is none.
pub fn route_text(dir: &Path, name: &str) -> Result<String, String> {
    let (key, name) = peers::find(dir, name)?;
    let held = read(dir).into_iter().find(|h| h.key == key);
    let (mut rows, notes) = held.map_or((Vec::new(), Vec::new()), |h| (h.rows, h.notes));
    if rows.is_empty() {
        return Err(format!(
            "no live connection to {name} right now: a mount, a command or the background service holds one while it works"
        ));
    }
    rows.sort_by(|a, b| {
        (&a.route, a.way.word(), a.remote).cmp(&(&b.route, b.way.word(), b.remote))
    });
    Ok(format!(
        "{name}: {}\n{}{}",
        plural(rows.len()),
        table(&rows, "  "),
        note_lines(&notes, "  ")
    ))
}

fn note_lines(notes: &[String], indent: &str) -> String {
    let mut seen: Vec<&String> = Vec::new();
    for n in notes {
        if !seen.contains(&n) {
            seen.push(n);
        }
    }
    seen.iter()
        .map(|n| format!("{indent}direct route, {n}\n"))
        .collect()
}

/// Why a paired computer is on the relay, in the words a person reads (`None` while the route is direct, or nothing was tried).
pub fn note_of(info: &link_core::direct::RouteInfo) -> Option<String> {
    info.why.as_ref()?;
    let said = info.describe();
    Some(
        said.replacen("platform", "relay", 1)
            .replace("the machine's program", "the other computer's program")
            .replace("the machine", "the other computer"),
    )
}

/// What `status --detail` adds: every live connection of every paired computer. `None` when there is none.
pub fn detail_text(dir: &Path) -> Option<String> {
    let names = peers::list(dir);
    let all = read(dir);
    if all.iter().all(|h| h.rows.is_empty()) {
        return None;
    }
    let mut out = String::from("Live connections\n");
    for h in all {
        let name = names.iter().find(|(k, _)| *k == h.key).map_or_else(
            || format!("(unpaired, key {})", h.key.fingerprint()),
            |(_, n)| n.clone(),
        );
        out.push_str(&format!(
            "  {name}: {}\n{}{}",
            plural(h.rows.len()),
            table(&h.rows, "    "),
            note_lines(&h.notes, "    ")
        ));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(way: Way, route: &str, sent: u64) -> Row {
        Row {
            way,
            route: route.into(),
            local: Some("10.0.0.5:4000".parse().unwrap()),
            remote: None,
            sent,
            received: sent / 2,
            age: 7,
        }
    }

    #[test]
    fn a_file_round_trips_and_a_foreign_one_is_ignored() {
        let key = link_core::KeyPair::generate().public();
        let rows = vec![row(Way::Out, "direct", 100), row(Way::In, "relay", 9)];
        let held = Held {
            key,
            rows,
            notes: vec![],
        };
        assert_eq!(parse(&render(&key, &held.rows, None)), Some(held.clone()));
        let said = "relay (direct not possible: no UDP got through)";
        let with = parse(&render(&key, &held.rows, Some((Way::Out, said)))).unwrap();
        assert_eq!(with.notes, vec![format!("out: {said}")]);
        assert_eq!(parse("something else\n"), None);
        assert_eq!(parse("hopwire-live 1\npeer nothex\n"), None);
    }

    #[test]
    fn the_reason_is_in_the_words_of_two_computers_not_a_machine() {
        use link_core::direct::{RouteInfo, Why};
        assert_eq!(note_of(&RouteInfo::platform()), None);
        assert_eq!(note_of(&RouteInfo::direct("host", None, None)), None);
        let n = note_of(&RouteInfo::platform_why(Why::cannot(
            "the machine offers no public address",
        )))
        .unwrap();
        assert_eq!(
            n,
            "relay (direct not possible: the other computer offers no public address)"
        );
    }

    #[test]
    fn two_keepers_for_one_peer_stage_apart_and_a_temp_file_is_not_read() {
        let a = Path::new("/x/live/abc.123.0");
        let b = Path::new("/x/live/abc.123.1");
        assert_ne!(temp_of(a), temp_of(b));
        assert_eq!(temp_of(a), Path::new("/x/live/abc.123.0.tmp"));

        let dir = std::env::temp_dir().join(format!("avr-live-{}-temp", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(live_dir(&dir)).unwrap();
        let key = link_core::KeyPair::generate().public();
        let text = render(&key, &[row(Way::Out, "direct", 5)], None);
        let file = live_dir(&dir).join("abc.123.0");
        write_file(&file, &text).unwrap();
        std::fs::write(temp_of(&file), &text).unwrap();
        let held = read(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].rows.len(), 1, "a temp file was counted: {held:?}");
    }

    #[test]
    fn the_table_names_every_row_with_the_numbers_as_they_are() {
        let t = table(&[row(Way::Out, "direct", 1234567)], "  ");
        assert!(
            t.contains("direct") && t.contains("1234567") && t.contains("617283"),
            "{t}"
        );
        assert!(t.lines().next().unwrap().contains("received"));
    }
}
