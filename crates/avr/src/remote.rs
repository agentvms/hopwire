// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `avr run -- <command>`, `avr shell` and `avr cp`: each invocation dials its own connection (the platform's
//! front door with this computer's credential, then the device-key handshake against the pinned machine key; the
//! direct route when it comes up). No local socket to the background service, nothing listens. This side registers
//! no channel handlers: the machine cannot ask this computer to run or write anything.

use std::path::{Path, PathBuf};
use std::time::Duration;

use std::sync::Arc;

use link_core::{
    Client, ClientConfig, KeyPair, PublicKey, Registry, RelayDialer, RendezvousId, Secret, Side,
    Stream,
};
use link_remote::connect::{self, LINK_FAILED};
use tokio::sync::mpsc;

use crate::app::Target;
use crate::{config, route};

/// A connection for one invocation: one session, direct route offered when the settings allow it.
pub struct Conn {
    pub client: Client,
    want_direct: bool,
    /// A paired computer: the config folder and the peer's key, looked up again at every open.
    peer: Option<(PathBuf, PublicKey)>,
    _watch: Option<StopOnDrop>,
    /// A paired computer: what this connection holds is written for `route` and `status --detail` while it lives.
    _live: Option<crate::live::Keeper>,
}

/// How often a connection to a paired computer asks whether it is still paired.
const PEER_WATCH: Duration = Duration::from_secs(1);

struct StopOnDrop(tokio::task::JoinHandle<()>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Conn {
    pub fn dial(key: KeyPair, to: Target, dir: &Path) -> Conn {
        Conn::dial_with(key, to, dir, |_| {})
    }

    /// Like `dial`, with the connection settings adjusted first (`avr mount` keeps two sessions and waits less to retry).
    pub fn dial_with(
        key: KeyPair,
        to: Target,
        dir: &Path,
        tune: impl FnOnce(&mut ClientConfig),
    ) -> Conn {
        let mut cfg = ClientConfig::new(to.url, key.clone());
        cfg.machine_key = Some(to.machine_key);
        cfg.pool_size = 1;
        match to.relay {
            // a paired computer: the hub's join side under the pair's id; the hub's own words, no platform; a direct route is tried
            // too (STUN at the hub, `docs/direct.md`) unless it is off
            Some(hub) => {
                cfg.direct = to
                    .peers_dir
                    .as_deref()
                    .map(config::Config::load_peers)
                    .and_then(|c| route::peer_direct_config(&c, &hub));
                if let Some(id) = RendezvousId::derive(&key, &to.machine_key) {
                    cfg.dialer = Some(Arc::new(RelayDialer::new(
                        &hub,
                        &id,
                        Side::Join,
                        cfg.answers,
                    )));
                }
            }
            None => {
                cfg.answers = crate::provider::provider().answers();
                cfg.credential = to.credential.map(Secret::new);
                cfg.direct = route::direct_config(&config::Config::load(dir));
            }
        }
        tune(&mut cfg);
        let want_direct = cfg.direct.is_some();
        let client = Client::start(cfg, Registry::new());
        // unpairing here ends what is open toward the peer: every session with its key, on the tick, whatever opened the streams on it
        // (a command through `open`, or the mount through the session pool)
        let peer = to.peers_dir.map(|d| (d, to.machine_key));
        let watch = peer.clone().map(|(dir, key)| {
            let sessions = client.sessions().clone();
            StopOnDrop(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(PEER_WATCH).await;
                    if !crate::peers::allowed(&dir, &key) {
                        crate::peers::close_sessions(&key, &sessions.sessions());
                    }
                }
            }))
        });
        let live = peer.as_ref().map(|(d, _)| {
            let sessions = client.sessions().clone();
            let route = client.watch_route();
            crate::live::keep(
                d,
                crate::live::Way::Out,
                move || sessions.sessions(),
                move || crate::live::note_of(&route.borrow()),
            )
        });
        Conn {
            client,
            want_direct,
            peer,
            _watch: watch,
            _live: live,
        }
    }

    pub async fn open(&self, channel: &str) -> Result<Stream, String> {
        // AVR_CONNECT_TIMEOUT (seconds) shortens the wait for scripts and tests.
        let wait = std::env::var("AVR_CONNECT_TIMEOUT")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(connect::ONLINE_WAIT);
        self.open_with(channel, wait, self.want_direct).await
    }

    /// Every channel this connection opens goes through here: a peer that is no longer paired is refused (and its sessions closed)
    /// before anything is sent, whatever wait and route the caller chose.
    pub async fn open_with(
        &self,
        channel: &str,
        wait: Duration,
        direct: bool,
    ) -> Result<Stream, String> {
        if let Some((dir, key)) = &self.peer {
            if !crate::peers::allowed(dir, key) {
                crate::peers::close_sessions(key, &self.client.sessions().sessions());
                return Err("not paired".into());
            }
        }
        connect::open_channel(&self.client, channel, wait, direct).await
    }

    /// Leave politely (bounded), then drop.
    pub async fn finish(self) {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.client.shutdown()).await;
    }
}

/// Local standard input as a channel: a plain thread reads (it cannot be cancelled, and need not be: the
/// process exits when the command is done). The channel closes at end of input.
pub fn stdin_channel() -> mpsc::Receiver<Vec<u8>> {
    use std::io::Read;
    let (tx, rx) = mpsc::channel(4);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        let mut stdin = std::io::stdin().lock();
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// Run `argv` on the machine; the exit status is the command's (128 + N for a signal), 127/126 when it
/// could not start, 255 when the link failed.
pub async fn run_command(key: KeyPair, to: Target, dir: &Path, argv: Vec<String>) -> i32 {
    use link_remote::exec::{run, Ended};
    let conn = Conn::dial(key, to, dir);
    let stream = match conn.open(link_remote::EXEC).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{bin}: {e}", bin = crate::provider::bin());
            return LINK_FAILED;
        }
    };
    let ended = run(
        stream,
        argv,
        Some(stdin_channel()),
        tokio::io::stdout(),
        tokio::io::stderr(),
    )
    .await;
    let code = match ended {
        Ended::Exit(c) => c,
        Ended::Failed { code, text } => {
            eprintln!("{bin}: {text}", bin = crate::provider::bin());
            code
        }
        Ended::Closed {
            started,
            on_purpose,
        } => {
            eprintln!(
                "{bin}: {}",
                connect::gone_words(started, on_purpose, "running commands"),
                bin = crate::provider::bin()
            );
            LINK_FAILED
        }
    };
    conn.finish().await;
    code
}

/// An interactive shell on the machine. Needs a terminal on this side; the terminal is put back
/// whatever way the shell ends (exit, lost connection, Ctrl-\, SIGTERM, panic).
pub async fn shell(key: KeyPair, to: Target, dir: &Path, shell: String) -> Result<i32, String> {
    use link_remote::exec::Ended;
    use link_remote::shell::{run, Event};
    use link_remote::term::{self, RawGuard};

    let (stdin, stdout) = (term::STDIN, term::STDOUT);
    if !term::is_tty(stdin) || !term::is_tty(stdout) {
        return Err(format!(
            "a shell needs a terminal here; in scripts use `{bin} run -- <command>` instead",
            bin = crate::provider::bin()
        ));
    }
    let conn = Conn::dial(key, to, dir);
    let stream = match conn.open(link_remote::SHELL).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{bin}: {e}", bin = crate::provider::bin());
            return Ok(LINK_FAILED);
        }
    };
    let size = term::window_size(stdout).unwrap_or((24, 80));
    let term_name = std::env::var("TERM").unwrap_or_else(|_| "xterm".into());
    term::restore_on_panic();
    let guard = RawGuard::new(stdin).map_err(|e| format!("cannot use this terminal: {e}"))?;

    let (ev_tx, ev_rx) = mpsc::channel::<link_remote::shell::Event>(64);
    // keys: a thread reads the terminal (it cannot be cancelled and need not be; the process exits after)
    {
        let ev_tx = ev_tx.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = vec![0u8; 4096];
            let mut si = std::io::stdin().lock();
            loop {
                match si.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if ev_tx
                            .blocking_send(Event::Input(buf[..n].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
    }
    let winch = tokio::spawn(window_changes(stdout, ev_tx));
    let hup = tokio::spawn(hangup_exit());

    let ended = run(stream, shell, term_name, size, ev_rx, tokio::io::stdout()).await;
    winch.abort();
    hup.abort();
    drop(guard);
    let code = match ended {
        Ended::Exit(c) => c,
        Ended::Failed { code, text } => {
            eprintln!("{bin}: {text}", bin = crate::provider::bin());
            code
        }
        Ended::Closed {
            started,
            on_purpose,
        } => {
            eprintln!(
                "\r\navr: {}",
                connect::gone_words(started, on_purpose, "shells")
            );
            LINK_FAILED
        }
    };
    conn.finish().await;
    Ok(code)
}

/// Tell the shell on the other side when this terminal's size changes: on Unix when the system says so (SIGWINCH).
#[cfg(unix)]
async fn window_changes(fd: link_remote::term::Fd, ev_tx: mpsc::Sender<link_remote::shell::Event>) {
    let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
    else {
        return;
    };
    while sig.recv().await.is_some() {
        if let Some((rows, cols)) = link_remote::term::window_size(fd) {
            if ev_tx
                .send(link_remote::shell::Event::Resize { rows, cols })
                .await
                .is_err()
            {
                break;
            }
        }
    }
}

/// The same on Windows, where the console sends no notice for a window that stays a terminal: look a few times a second.
#[cfg(windows)]
async fn window_changes(fd: link_remote::term::Fd, ev_tx: mpsc::Sender<link_remote::shell::Event>) {
    let mut last = link_remote::term::window_size(fd);
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let now = link_remote::term::window_size(fd);
        if now != last {
            last = now;
            if let Some((rows, cols)) = now {
                if ev_tx
                    .send(link_remote::shell::Event::Resize { rows, cols })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

/// SIGTERM / SIGHUP (Unix) or the console closing (Windows): put the terminal back, then go.
#[cfg(unix)]
async fn hangup_exit() {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut t), Ok(mut h)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return;
    };
    tokio::select! { _ = t.recv() => {}, _ = h.recv() => {} }
    link_remote::term::restore_now();
    std::process::exit(143);
}

#[cfg(windows)]
async fn hangup_exit() {
    let mut t = crate::sig::Terminate::new();
    t.recv().await;
    link_remote::term::restore_now();
    std::process::exit(143);
}

/// Which way a copy goes, from the `:` marks.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Up { sources: Vec<String>, dest: String },
    Down { paths: Vec<String>, dest: String },
}

/// `avr cp a b :dest` goes up, `avr cp :a :b dest` goes down; anything else is a mistake worth a plain message.
pub fn plan(mut paths: Vec<String>) -> Result<Plan, String> {
    let dest = paths.pop().ok_or("give what to copy and where")?;
    let remote = |s: &String| s.starts_with(':');
    match (paths.iter().all(remote), paths.iter().any(remote), remote(&dest)) {
        (false, false, true) => Ok(Plan::Up {
            sources: paths,
            dest: dest[1..].to_string(),
        }),
        (true, _, false) => Ok(Plan::Down {
            paths: paths.iter().map(|p| p[1..].to_string()).collect(),
            dest,
        }),
        (_, true, true) | (true, _, true) => {
            Err("both sides are on the machine; one side must be on this computer".into())
        }
        (false, true, _) => Err("mix of machine and local sources: give all sources on one side".into()),
        (false, false, false) => Err(
            format!("one side must be on the machine: start its name with `:` (for example `{bin} cp notes.txt :work/`)", bin = crate::provider::bin()),
        ),
    }
}

fn human(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut v, mut u) = (n as f64, 0);
    while v >= 1024.0 && u < 3 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[u])
    }
}

/// Copy files and folders to or from the machine. Returns the exit status (0, 1 or 255).
pub async fn copy(
    key: KeyPair,
    to: Target,
    dir: &Path,
    paths: Vec<String>,
    recursive: bool,
    quiet: bool,
) -> Result<i32, String> {
    use link_remote::cp::{download, upload, CpError, Progress};
    use std::io::{IsTerminal, Write};
    let plan = plan(paths)?;
    let conn = Conn::dial(key, to, dir);
    let stream = match conn.open(link_remote::CP).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{bin}: {e}", bin = crate::provider::bin());
            return Ok(LINK_FAILED);
        }
    };
    let show = !quiet && std::io::stderr().is_terminal();
    let started = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    let mut on = |p: &Progress| {
        if show && last.elapsed() >= Duration::from_millis(100) {
            last = std::time::Instant::now();
            let pct = (p.done_bytes * 100)
                .checked_div(p.total_bytes)
                .unwrap_or(100);
            let rate = p.done_bytes as f64 / started.elapsed().as_secs_f64().max(0.001);
            let name: String = p
                .file
                .chars()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            eprint!(
                "\r\x1b[K{name}  {pct}%  {}  {}/s",
                human(p.done_bytes),
                human(rate as u64)
            );
            let _ = std::io::stderr().flush();
        }
    };
    let result = match plan {
        Plan::Up { sources, dest } => {
            let sources = sources.into_iter().map(std::path::PathBuf::from).collect();
            upload(stream, sources, dest, recursive, &mut on).await
        }
        Plan::Down { paths, dest } => {
            let hint = link_remote::cp::dest_names_a_folder(&dest);
            download(
                stream,
                paths,
                std::path::PathBuf::from(dest),
                hint,
                recursive,
                &mut on,
            )
            .await
        }
    };
    if show {
        eprint!("\r\x1b[K");
    }
    let code = match result {
        Ok(s) => {
            for k in &s.skipped {
                eprintln!("{bin}: skipped {k}", bin = crate::provider::bin());
            }
            if !quiet {
                eprintln!("copied {} file(s), {}", s.files, human(s.bytes));
            }
            0
        }
        Err(CpError::Failed(t)) => {
            eprintln!("{bin}: {t}", bin = crate::provider::bin());
            1
        }
        Err(CpError::Closed {
            started,
            on_purpose,
        }) => {
            eprintln!(
                "{bin}: {}",
                connect::gone_words(started, on_purpose, "copying files"),
                bin = crate::provider::bin()
            );
            LINK_FAILED
        }
    };
    conn.finish().await;
    Ok(code)
}

/// How long a browser request waits for the machine once `avr desktop` is up (a stopped machine gets a 502 page, not a hang).
const DESKTOP_OPEN_WAIT: Duration = Duration::from_secs(8);

/// `avr desktop`: the machine's desktop in a browser on this computer. Prints the address, opens it unless
/// `no_browser`, and runs until Ctrl-C. Exit 1 when the machine has no desktop, 255 when the link failed.
pub async fn desktop(key: KeyPair, to: Target, dir: &Path, no_browser: bool, stats: bool) -> i32 {
    use link_remote::desktop::local::{probe, Local, OpenFn, Options};
    let conn = std::sync::Arc::new(Conn::dial(key, to, dir));
    let c = conn.clone();
    let open: OpenFn = std::sync::Arc::new(move || {
        let c = c.clone();
        Box::pin(async move {
            let wait = std::env::var("AVR_CONNECT_TIMEOUT")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map(Duration::from_secs)
                .unwrap_or(DESKTOP_OPEN_WAIT)
                .min(DESKTOP_OPEN_WAIT);
            c.open_with(link_remote::DESKTOP, wait, false).await
        })
    });
    // The first open waits as long as `avr shell` would (a stopped machine is waking).
    let c = conn.clone();
    let first: OpenFn = std::sync::Arc::new(move || {
        let c = c.clone();
        Box::pin(async move { c.open(link_remote::DESKTOP).await })
    });
    if let Err(why) = probe(&first).await {
        eprintln!("{bin}: {why}", bin = crate::provider::bin());
        return if why.contains("no desktop") {
            1
        } else {
            LINK_FAILED
        };
    }
    let local = match Local::start(Options {
        open,
        log: std::sync::Arc::new(|l| eprintln!("{l}")),
        bin: crate::provider::bin().to_string(),
    })
    .await
    {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "{bin}: cannot listen on this computer's loopback: {e}",
                bin = crate::provider::bin()
            );
            return 1;
        }
    };
    let url = local.url();
    println!("Your machine's desktop: {url}");
    println!("route: {}", conn.client.route().describe());
    println!("(this address works once, in one browser; Ctrl-C here closes the desktop)");
    if !no_browser {
        open_browser(&url);
    }
    let mut term = crate::sig::Terminate::new();
    let counters = local.stats();
    let conn2 = conn.clone();
    let ticker = async move {
        if !stats {
            return std::future::pending::<()>().await;
        }
        let mut t = tokio::time::interval(Duration::from_secs(2));
        loop {
            t.tick().await;
            eprintln!("{}", counters.line(&conn2.client.route().describe()));
        }
    };
    tokio::select! {
        _ = ticker => {}
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    drop(local);
    0
}

/// One `avr forward` argument: the machine's `host:port` (host empty = the machine itself) and the local port.
#[derive(Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub host: String,
    pub port: u16,
    /// `None`: the same number as `port` if it is free, else any free port.
    pub local: Option<u16>,
}

fn port_of(t: &str, what: &str) -> Result<u16, String> {
    match t.parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(format!("`{t}` is not a port number ({what})")),
    }
}

/// `PORT`, `PORT:LOCAL`, `HOST:PORT` or `HOST:PORT:LOCAL`. A number first means a port on the machine itself.
pub fn parse_forward(arg: &str) -> Result<ForwardSpec, String> {
    let parts: Vec<&str> = arg.split(':').collect();
    let (host, rest) = if parts[0].bytes().all(|b| b.is_ascii_digit()) {
        ("", &parts[..])
    } else {
        (parts[0], &parts[1..])
    };
    if rest.is_empty() || rest.len() > 2 || host.contains(char::is_whitespace) {
        return Err(format!(
            "`{arg}` is not PORT, PORT:LOCALPORT, HOST:PORT or HOST:PORT:LOCALPORT"
        ));
    }
    Ok(ForwardSpec {
        host: host.to_string(),
        port: port_of(rest[0], "on the machine")?,
        local: rest
            .get(1)
            .map(|l| port_of(l, "on this computer"))
            .transpose()?,
    })
}

/// One `avr expose` argument: the machine's port and what on this computer it leads to.
#[derive(Debug, PartialEq, Eq)]
pub struct ExposeSpec {
    pub port: u16,
    /// `host:port` on this computer, or `unix:<path>`.
    pub target: String,
}

/// `PORT` (the same port on this computer), `PORT:LOCALPORT`, `PORT:HOST:LOCALPORT` or `PORT:/path/to/socket`.
pub fn parse_expose(arg: &str) -> Result<ExposeSpec, String> {
    let (port, rest) = arg.split_once(':').unwrap_or((arg, ""));
    let machine_port = port_of(port, "on the machine")?;
    let target = if rest.is_empty() {
        format!("127.0.0.1:{machine_port}")
    } else if rest.starts_with('/') || rest.starts_with("unix:") {
        format!("unix:{}", rest.trim_start_matches("unix:"))
    } else if rest.bytes().all(|b| b.is_ascii_digit()) {
        format!("127.0.0.1:{}", port_of(rest, "on this computer")?)
    } else {
        match rest.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => format!("{h}:{}", port_of(p, "on this computer")?),
            _ => {
                return Err(format!(
                    "`{arg}` is not PORT, PORT:LOCALPORT, PORT:HOST:PORT or PORT:/socket/path"
                ))
            }
        }
    };
    Ok(ExposeSpec {
        port: machine_port,
        target,
    })
}

pub fn forward_open(conn: &std::sync::Arc<Conn>, first_wait: bool) -> link_remote::forward::OpenFn {
    let c = conn.clone();
    std::sync::Arc::new(move |channel| {
        let c = c.clone();
        Box::pin(async move {
            if first_wait {
                return c.open(channel).await;
            }
            let wait = std::env::var("AVR_CONNECT_TIMEOUT")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map(Duration::from_secs)
                .unwrap_or(DESKTOP_OPEN_WAIT)
                .min(DESKTOP_OPEN_WAIT);
            c.open_with(channel, wait, false).await
        })
    })
}

fn refused_exit(r: link_remote::forward::Refused, what: &str) -> i32 {
    use link_remote::forward::Refused;
    match r {
        Refused::Failed(t) => {
            eprintln!("{bin}: {t}", bin = crate::provider::bin());
            1
        }
        Refused::Link(t) => {
            eprintln!("{bin}: {t}", bin = crate::provider::bin());
            LINK_FAILED
        }
        Refused::Closed { on_purpose } => {
            eprintln!(
                "{bin}: {}",
                connect::gone_words(false, on_purpose, what),
                bin = crate::provider::bin()
            );
            LINK_FAILED
        }
    }
}

async fn until_interrupted() {
    let mut term = crate::sig::Terminate::new();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// `avr forward`: ports on this computer's loopback that lead to ports on the machine (or a host it can reach),
/// until Ctrl-C. Exit 1 when a forward cannot start, 255 when the link failed.
pub async fn forward(key: KeyPair, to: Target, dir: &Path, specs: Vec<ForwardSpec>) -> i32 {
    use link_remote::forward::{probe, Forward};
    let conn = std::sync::Arc::new(Conn::dial(key, to, dir));
    if let Err(r) = probe(&forward_open(&conn, true)).await {
        return refused_exit(r, "forwarding ports");
    }
    let log: link_remote::forward::LogFn =
        std::sync::Arc::new(|l| eprintln!("{bin}: {l}", bin = crate::provider::bin()));
    let mut running = Vec::new();
    for s in &specs {
        let open = forward_open(&conn, false);
        let started = match s.local {
            Some(l) => Forward::start(open, s.host.clone(), s.port, l, log.clone()).await,
            None => match Forward::start(open.clone(), s.host.clone(), s.port, s.port, log.clone())
                .await
            {
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    Forward::start(open, s.host.clone(), s.port, 0, log.clone()).await
                }
                other => other,
            },
        };
        match started {
            Ok(f) => {
                let at = if s.host.is_empty() {
                    "the machine".to_string()
                } else {
                    s.host.clone()
                };
                println!("127.0.0.1:{} -> {at}:{}", f.addr().port(), s.port);
                running.push(f);
            }
            Err(e) => {
                eprintln!(
                    "{bin}: cannot listen on this computer's loopback for port {}: {e}",
                    s.port,
                    bin = crate::provider::bin()
                );
                return 1;
            }
        }
    }
    println!("route: {}", conn.client.route().describe());
    println!("(Ctrl-C here stops forwarding)");
    // The listeners live only while the connection does: leaving Online ends the command like ssh (255).
    let mut state = conn.client.watch_state();
    let lost = async {
        loop {
            if *state.borrow() != link_core::LinkState::Online {
                return;
            }
            if state.changed().await.is_err() {
                return;
            }
        }
    };
    let code = tokio::select! {
        _ = until_interrupted() => 0,
        _ = lost => {
            eprintln!("{bin}: {}", connect::gone_words(true, false, "forwarding ports"), bin = crate::provider::bin());
            LINK_FAILED
        }
    };
    drop(running);
    code
}

/// `avr expose`: ports on the machine's loopback that lead to a service on this computer, until Ctrl-C.
/// Exit 1 when the machine refuses a port, 255 when the link failed or the machine went away.
pub async fn expose(key: KeyPair, to: Target, dir: &Path, specs: Vec<ExposeSpec>) -> i32 {
    use link_remote::forward::Expose;
    let conn = std::sync::Arc::new(Conn::dial(key, to, dir));
    let log: link_remote::forward::LogFn =
        std::sync::Arc::new(|l| eprintln!("{bin}: {l}", bin = crate::provider::bin()));
    let (end_tx, mut end_rx) = tokio::sync::mpsc::channel(specs.len().max(1));
    for (i, s) in specs.iter().enumerate() {
        let open = forward_open(&conn, i == 0);
        let mut e = match Expose::start(open, s.port, s.target.clone(), log.clone()).await {
            Ok(e) => e,
            Err(r) => return refused_exit(r, "forwarding ports"),
        };
        let what = s
            .target
            .strip_prefix("unix:")
            .map(|p| format!("socket {p}"))
            .unwrap_or_else(|| s.target.clone());
        println!(
            "the machine's 127.0.0.1:{} -> {what} on this computer",
            s.port
        );
        let end_tx = end_tx.clone();
        tokio::spawn(async move {
            let end = e.ended().await;
            let _ = end_tx.send(end).await;
        });
    }
    println!("route: {}", conn.client.route().describe());
    println!("(Ctrl-C here closes them on the machine)");
    tokio::select! {
        _ = until_interrupted() => 0,
        end = end_rx.recv() => {
            let on_purpose = matches!(end, Some(link_remote::forward::End::Closed { on_purpose: true }));
            eprintln!("{bin}: {}", connect::gone_words(true, on_purpose, "forwarding ports"), bin = crate::provider::bin());
            LINK_FAILED
        }
    }
}

/// Ask the system to open `url`; a computer with no browser launcher just keeps the printed address.
fn open_browser(url: &str) {
    let launcher = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(launcher)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_arguments() {
        let f = |h: &str, p, l| ForwardSpec {
            host: h.into(),
            port: p,
            local: l,
        };
        assert_eq!(parse_forward("3000").unwrap(), f("", 3000, None));
        assert_eq!(parse_forward("3000:8080").unwrap(), f("", 3000, Some(8080)));
        assert_eq!(
            parse_forward("db.internal:5432").unwrap(),
            f("db.internal", 5432, None)
        );
        assert_eq!(
            parse_forward("10.0.0.5:22:2222").unwrap(),
            f("10.0.0.5", 22, Some(2222))
        );
        for bad in [
            "",
            "0",
            "70000",
            "a:b",
            "host:",
            "1:2:3",
            "host:1:2:3",
            "ho st:1",
        ] {
            assert!(parse_forward(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn expose_arguments() {
        let e = |p, t: &str| ExposeSpec {
            port: p,
            target: t.into(),
        };
        assert_eq!(parse_expose("3000").unwrap(), e(3000, "127.0.0.1:3000"));
        assert_eq!(
            parse_expose("3000:5173").unwrap(),
            e(3000, "127.0.0.1:5173")
        );
        assert_eq!(
            parse_expose("3000:myhost:5173").unwrap(),
            e(3000, "myhost:5173")
        );
        assert_eq!(
            parse_expose("3000:/run/app.sock").unwrap(),
            e(3000, "unix:/run/app.sock")
        );
        assert_eq!(
            parse_expose("3000:unix:/run/app.sock").unwrap(),
            e(3000, "unix:/run/app.sock")
        );
        for bad in ["", "0", "x", "3000:host", "3000:host:0"] {
            assert!(parse_expose(bad).is_err(), "{bad}");
        }
    }

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_colon_says_which_side_is_the_machine() {
        assert_eq!(
            plan(v(&["a", "b", ":dir/"])).unwrap(),
            Plan::Up {
                sources: v(&["a", "b"]),
                dest: "dir/".into()
            }
        );
        assert_eq!(
            plan(v(&[":x", ":y/z", "."])).unwrap(),
            Plan::Down {
                paths: v(&["x", "y/z"]),
                dest: ".".into()
            }
        );
        assert!(plan(v(&["a", "b"])).is_err());
        assert!(plan(v(&[":a", ":b"])).is_err());
        assert!(plan(v(&["a", ":b", "c"])).is_err());
    }
}
