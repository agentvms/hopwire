// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Any paired computer can be the far end (`docs/anyend.md`): what this computer lets each peer do, the commands that say so, and the
//! background service that answers the peers.
//!
//! Nothing here listens. The service (`host`) dials out to the hub and waits there, one connection per peer.

use std::io::{BufRead, IsTerminal};
use std::path::Path;
use std::time::Duration;

use link_core::server::HostConfig;
use link_core::{KeyPair, Liveness, Registry, RendezvousId, Server};
use link_host::grants::Folder;

use crate::app::Target;
use crate::config::Config;
use crate::peers;
use crate::route;
use crate::service::{ServiceDef, ServiceManager, HOST_ID};
use crate::store;

/// How often a stream a peer holds open is checked against what the peer may do (the liveness interval).
pub const TICK: Duration = Duration::from_secs(10);
/// Where the hub's address is kept: one line, as `pair` was given it.
pub const HUB_FILE: &str = "hub";
/// How often the host service looks at the peer list again.
const RECONCILE: Duration = Duration::from_secs(5);

fn bin() -> &'static str {
    crate::provider::words().bin
}

// ---- the hub ----

/// The hub for this computer: the first line of `<config dir>/hub` (as `pair` was given it), else the program's default hub
/// (`Provider::default_hub`; the neutral program has one, a flavour with a platform of its own has none).
pub fn written_hub(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(HUB_FILE))
        .ok()
        .and_then(|t| {
            t.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(String::from)
        })
        .or_else(|| crate::provider::provider().default_hub())
}

/// The hub's relay address (`wss://<hub>`): `written_hub` without the `/v1/pair` tail `pair` was given.
pub fn hub_base(dir: &Path) -> Result<String, String> {
    let file = dir.join(HUB_FILE);
    let line = written_hub(dir)
        .ok_or_else(|| {
            format!(
                "no hub is known: pair through one (`{} pair --hub wss://<hub>/v1/pair`), or put its address on one line in {}",
                bin(),
                file.display()
            )
        })?;
    let line = line.trim_end_matches('/');
    Ok(line.strip_suffix("/v1/pair").unwrap_or(line).to_string())
}

/// Keep the hub `pair` went through, unless a hub is already written down.
pub fn remember_hub(dir: &Path, url: &str) {
    let file = dir.join(HUB_FILE);
    if !file.exists() {
        let _ = link_core::keys::write_private(&file, format!("{url}\n").as_bytes(), false);
    }
}

// ---- the host service ----

/// Start answering the peers: dial out to `hub`, one waiting connection for each paired peer, and register what they may be given.
/// The peer list is read again every few seconds, so a new peer gets a connection and an unpaired one loses it.
pub fn start_host(
    dir: &Path,
    key: KeyPair,
    hub: &str,
    tick: Duration,
    liveness: Liveness,
) -> Server {
    let direct = route::peer_direct_config(&Config::load_peers(dir), hub);
    start_host_with(dir, key, hub, tick, liveness, direct)
}

/// `start_host` with the direct-route settings handed in (`None`: the relay only). A direct session is only ever started by a paired
/// computer that asks over a relayed session, and only for that computer: a UDP socket exists for the length of its attempt or session
/// (`docs/direct.md`).
pub fn start_host_with(
    dir: &Path,
    key: KeyPair,
    hub: &str,
    tick: Duration,
    liveness: Liveness,
    direct: Option<link_core::direct::DirectConfig>,
) -> Server {
    let registry = Registry::new();
    link_host::peer::serve(&registry, peers::grant_fn(dir), dir, tick);
    let (ids_dir, ids_key) = (dir.to_path_buf(), key.clone());
    let mut cfg = HostConfig::new(hub, move || {
        peers::list(&ids_dir)
            .iter()
            .filter_map(|(k, _)| RendezvousId::derive(&ids_key, k))
            .collect()
    });
    cfg.waiting = 1; // one waiting connection per peer; a new one is made at once when a peer arrives
    cfg.reconcile = RECONCILE;
    let server = Server::host(cfg, key, peers::allow(dir), registry, liveness);
    let route = direct.map(|d| server.enable_direct(d).watch_route());
    let sessions = server.sessions().clone();
    crate::live::keep(
        dir,
        crate::live::Way::In,
        move || sessions.sessions(),
        move || {
            route
                .as_ref()
                .and_then(|r| crate::live::note_of(&r.borrow()))
        },
    )
    .bind_to(&server);
    server
}

/// `<bin> host`: the service the unit runs, until it is told to stop.
pub async fn run_host(dir: &Path, key: KeyPair) -> Result<u8, String> {
    let hub = hub_base(dir)?;
    let n = peers::list(dir).len();
    let server = start_host(dir, key, &hub, TICK, Liveness::default());
    eprintln!("waiting for paired computers at the hub ({n} paired now)");
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let term_wait = async {
        term.recv().await;
    };
    #[cfg(not(unix))]
    let term_wait = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term_wait => {}
    }
    eprintln!("stopping");
    drop(server);
    crate::live::clear(dir);
    Ok(0)
}

/// Install (or refresh) the background service for the peers. A note for the person on any trouble; never an error: the commands that
/// call this have done their work.
pub fn ensure_service(
    dir: &Path,
    mgr: &dyn ServiceManager,
    exe: &Path,
    home: &Path,
    default_dir: &Path,
) -> Option<String> {
    if let Err(e) = hub_base(dir) {
        return Some(format!("the background service was not started: {e}"));
    }
    let def = ServiceDef {
        exe: exe.to_path_buf(),
        config_dir: (dir != default_dir).then(|| dir.to_path_buf()),
        machine: Some(HOST_ID.to_string()),
        log: home.join("Library/Logs/avr.log"),
    };
    match mgr.install(&def) {
        Ok(()) => mgr.advice(),
        Err(e) => Some(format!(
            "the background service could not be started ({e}). Run `{} host` in a window to let paired computers reach this one",
            bin()
        )),
    }
}

// ---- what a peer may do ----

/// One thing a peer may be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thing {
    Shell,
    Ports,
    Folder,
}

pub fn parse_thing(s: &str) -> Result<Thing, String> {
    match s {
        "shell" => Ok(Thing::Shell),
        "ports" => Ok(Thing::Ports),
        "folder" => Ok(Thing::Folder),
        other => Err(format!(
            "\"{other}\" is not something to allow: use shell, ports or folder"
        )),
    }
}

/// Where a question goes and where its answer comes from.
pub trait Asker {
    /// Is a person at a terminal? Nothing is asked, and nothing allowed, when not.
    fn is_terminal(&self) -> bool;
    /// Show the question and read one line of the answer. `None`: no answer.
    fn ask(&mut self, question: &str) -> Option<String>;
}

/// The real terminal: standard input must be one.
pub struct Terminal;

impl Asker for Terminal {
    fn is_terminal(&self) -> bool {
        std::io::stdin().is_terminal()
    }
    fn ask(&mut self, question: &str) -> Option<String> {
        use std::io::Write;
        eprint!("{question} ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line),
        }
    }
}

/// The name of the user this program runs as.
fn user_name() -> String {
    #[cfg(unix)]
    {
        // SAFETY: getpwuid returns a pointer to static storage or null; the name is copied at once.
        unsafe {
            let pw = libc::getpwuid(libc::getuid());
            if !pw.is_null() {
                if let Ok(n) = std::ffi::CStr::from_ptr((*pw).pw_name).to_str() {
                    return n.to_string();
                }
            }
        }
    }
    let var = if cfg!(windows) { "USERNAME" } else { "USER" };
    std::env::var(var).unwrap_or_else(|_| "this user".into())
}

/// `<bin> allow <peer> shell|ports`: asks at a terminal. The bool is whether anything changed.
pub fn allow(
    dir: &Path,
    peer: &str,
    thing: Thing,
    asker: &mut dyn Asker,
) -> Result<(bool, String), String> {
    if thing == Thing::Folder {
        return Err(format!(
            "a folder is shared with: {} share <folder> --with {peer}",
            bin()
        ));
    }
    if cfg!(windows) && thing == Thing::Shell {
        return Err("a shell, commands and copies into a Windows computer are not available yet; ports can be allowed".into());
    }
    peers::find(dir, peer)?; // an unknown name is said before anything is asked
    if !asker.is_terminal() {
        return Err(format!(
            "allow needs you at a terminal to answer; nothing was changed. Run `{} allow {peer} {}` in a terminal window.",
            bin(),
            if thing == Thing::Shell { "shell" } else { "ports" }
        ));
    }
    let user = user_name();
    let question = match thing {
        Thing::Shell => format!("Let {peer} open a shell on this computer as {user}? (y/N)"),
        _ => {
            format!("Let {peer} forward network ports to and from this computer, as {user}? (y/N)")
        }
    };
    let yes = asker
        .ask(&question)
        .is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"));
    if !yes {
        return Ok((false, "Nothing was changed.".into()));
    }
    peers::change(dir, peer, |g| match thing {
        Thing::Shell => g.shell = true,
        _ => g.ports = true,
    })?;
    Ok((
        true,
        match thing {
            Thing::Shell => format!("{peer} may now open a shell, run commands and copy files here. Take it back with: {} deny {peer} shell", bin()),
            _ => format!("{peer} may now forward ports here. Take it back with: {} deny {peer} ports", bin()),
        },
    ))
}

/// `<bin> deny <peer> shell|ports|folder`: asks nothing; takes effect for the next stream the peer opens, and ends open ones within a tick.
pub fn deny(dir: &Path, peer: &str, thing: Thing) -> Result<String, String> {
    peers::change(dir, peer, |g| match thing {
        Thing::Shell => g.shell = false,
        Thing::Ports => g.ports = false,
        Thing::Folder => g.folder = None,
    })?;
    Ok(match thing {
        Thing::Shell => {
            format!("{peer} may no longer open a shell, run commands or copy files here.")
        }
        Thing::Ports => format!("{peer} may no longer forward ports here."),
        Thing::Folder => format!("The folder is no longer shared with {peer}."),
    })
}

/// `<bin> share <folder> --with <peer> [--read-only]`.
pub fn share_with(
    dir: &Path,
    peer: &str,
    folder: &Path,
    read_only: bool,
) -> Result<String, String> {
    let canon = folder
        .canonicalize()
        .map_err(|e| format!("{}: {e}. Pick a folder that exists.", folder.display()))?;
    if !canon.is_dir() {
        return Err(format!("{}: not a folder. Pick a folder.", canon.display()));
    }
    if canon
        .to_str()
        .is_none_or(|p| p.contains('\n') || p.contains('\r'))
    {
        return Err(
            "A folder name with a line break cannot be shared. Pick another folder.".into(),
        );
    }
    let own = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    // a folder that holds the settings is fine (they are hidden); the settings folder itself, or one inside it, is not
    if canon.starts_with(&own) {
        return Err("This is where this program keeps its keys. Pick another folder.".into());
    }
    peers::change(dir, peer, |g| {
        g.folder = Some(Folder {
            path: canon.clone(),
            read_only,
        })
    })?;
    Ok(format!(
        "Sharing {} with {peer}, {}. It can open it with: {} mount <this computer's name>",
        canon.display(),
        if read_only {
            "read-only"
        } else {
            "read and write"
        },
        bin()
    ))
}

/// What `status` says about the paired computers; `None` when there are none (nothing is added to the output then).
pub fn status_text(dir: &Path, mgr: &dyn ServiceManager) -> Option<String> {
    let list = peers::list(dir);
    if list.is_empty() {
        return None;
    }
    let mut out = String::from("Paired computers\n");
    for (key, name) in &list {
        out.push_str(&format!(
            "  {name} (key {}) may: {}\n",
            key.fingerprint(),
            peers::grant_of(dir, key).describe()
        ));
    }
    out.push_str(&format!(
        "They reach this computer through the hub: {}\n",
        mgr.state(Some(HOST_ID)).words()
    ));
    Some(out)
}

// ---- toward a peer ----

/// A peer as the commands that reach out see it: a folder of its own for state (the mount keeps its files there) and where to dial.
pub struct Peer {
    pub entry: store::Entry,
    pub target: Target,
}

/// `name` is a paired computer and not one of the machines set up here (a machine's name wins). Nothing for no name.
pub fn is_peer(dir: &Path, name: Option<&str>) -> bool {
    let Some(n) = name else { return false };
    peers::find(dir, n).is_ok() && store::find(&store::load_all(dir), n).is_err()
}

/// Where to dial the peer called `name`, and the words the rest of this process says about it.
pub fn peer(dir: &Path, name: &str) -> Result<Peer, String> {
    let (key, name) = peers::find(dir, name)?;
    let hub = hub_base(dir)?;
    let id = store::id_of(&key.to_string());
    let state = dir.join("peers.d").join(&id);
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    link_remote::connect::set_far_end(&name);
    Ok(Peer {
        entry: store::Entry {
            id,
            name,
            dir: state,
            cfg: Config::default(),
        },
        target: Target {
            url: hub.clone(),
            machine_key: key,
            credential: None,
            relay: Some(hub),
            peers_dir: Some(dir.to_path_buf()),
        },
    })
}

/// The peers as mount entries (to find a mount by name or by id); no state folder is made. A computer unpaired while its folder was open
/// stays in the list under the name `unpaired-<id>` for as long as its state folder holds a mount, so `unmount` can still close it.
pub fn entries(dir: &Path) -> Vec<store::Entry> {
    let mut out: Vec<store::Entry> = peers::list(dir)
        .into_iter()
        .map(|(key, name)| {
            let id = store::id_of(&key.to_string());
            store::Entry {
                dir: dir.join("peers.d").join(&id),
                id,
                name,
                cfg: Config::default(),
            }
        })
        .collect();
    let Ok(rd) = std::fs::read_dir(dir.join("peers.d")) else {
        return out;
    };
    for e in rd.flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        // what a mount leaves in its state folder: the place and port on a Mac, the background process's pid and status on Linux
        let has_mount = ["mount.point", "mount.pid", "mount.status"]
            .iter()
            .any(|f| e.path().join(f).exists());
        if has_mount && id == store::id_of(&id) && !out.iter().any(|o| o.id == id) {
            out.push(store::Entry {
                name: format!("unpaired-{id}"),
                dir: e.path(),
                id,
                cfg: Config::default(),
            });
        }
    }
    out
}
