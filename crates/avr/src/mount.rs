// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `avr mount` and `avr unmount`: the cloud machine's folder, open in place on this computer.
//!
//! `avr mount` wakes the cloud machine like `avr wait`, then starts itself again as a background process
//! (`avr mount <machine> <dir> --serve`, our own argv, never a shell) and returns the prompt once the folder is
//! open. That process dials like every other command (front-door credential, then the device-key handshake against
//! the pinned machine key), asks the machine for its folder on the `mfs` channel through `link-mount` (files are
//! fetched when opened and cached, writes go back), and mounts it: with FUSE on Linux, and on a Mac through a small WebDAV server on this computer's loopback (127.0.0.1 only, a secret path, only
//! while the folder is open) opened with the system's own `mount_webdav`, so no installer step is needed there. Nothing else listens; this side
//! registers no channel handler, so the cloud machine can never ask this computer to serve or write anything.
//!
//! What the person sees when the cloud machine goes away: files already opened keep opening, files not fetched yet
//! fail within 10 seconds ("Transport endpoint is not connected"), the listing stays, and `avr mount` says
//! "cloud machine stopped; reconnects by itself". Nothing has to be mounted again when it is back. When this
//! computer sleeps, the connection is found dead within about 30 seconds of waking and made again by itself.
//!
//! On Windows the folder is a drive letter: the same loopback server is opened with the system's own WebDAV client (`net use`, see `winmount.rs`),
//! and `avr unmount` asks the background process to close it with a file (`mount.close`) instead of a signal. A process that keeps a folder open
//! holds `mount.lock` open without sharing it, which is how another process sees it is still there.

use std::io::BufRead;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use link_core::msg::MsgStream;
use link_core::{KeyPair, LinkState};
use link_files::proto::{Reply, Request, MACHINE_CHANNEL};

use crate::app::Target;
use crate::provider::{self, provider};
use crate::toolrun::scratch;
use crate::{macmount, remote, store, winmount};

/// The file system type the kernel lists for our mounts (`fuse.` + the subtype).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const FS_TYPE: &str = "fuse.avr";
/// The one line the background process prints when the folder is open and listed.
const READY: &str = "mounted";
/// How long `avr mount` waits for the background process to open the folder (after the cloud machine is up).
const READY_WAIT: Duration = Duration::from_secs(60);
/// How long the listing may take before the folder is shown anyway (a huge folder, a slow link).
const LISTING_WAIT: Duration = Duration::from_secs(30);
/// How long `avr unmount` waits for unsent changes to go to the cloud machine.
const FLUSH_WAIT: Duration = Duration::from_secs(10);

// ---- what is mounted ----

/// One mount of ours, from `/proc/self/mountinfo`: the folder it is at and the machine id in its name (`avr:<id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    pub point: PathBuf,
    pub id: String,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn unescape(s: &str) -> String {
    // mountinfo writes space, tab, newline and backslash as \040 \011 \012 \134
    let mut out = String::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| ('0'..='7').contains(c))
        {
            let n = b[i + 1..i + 4]
                .iter()
                .fold(0u32, |a, c| a * 8 + (*c as u32 - '0' as u32));
            out.push(char::from_u32(n).unwrap_or('?'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// The mounts of ours in a `/proc/self/mountinfo` text.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_mountinfo(text: &str) -> Vec<Mounted> {
    text.lines()
        .filter_map(|l| {
            let (left, right) = l.split_once(" - ")?;
            let point = left.split_whitespace().nth(4)?;
            let mut r = right.split_whitespace();
            let (fstype, source) = (r.next()?, r.next()?);
            let id = source.strip_prefix("avr:")?;
            (fstype == FS_TYPE).then(|| Mounted {
                point: PathBuf::from(unescape(point)),
                id: unescape(id),
            })
        })
        .collect()
}

/// Where each of these machines' folders is open now (on a Mac the system's own list is asked, and a folder counts when it is at the place and
/// on the port of the server this program made for it; on Linux the kernel's list of our mounts, all of them).
pub fn current_mounts(entries: &[store::Entry]) -> Vec<Mounted> {
    match platform() {
        #[cfg(target_os = "linux")]
        Ok(Platform::Fuse) => std::fs::read_to_string("/proc/self/mountinfo")
            .map(|t| parse_mountinfo(&t))
            .unwrap_or_default(),
        Ok(Platform::Mac(t)) => {
            let text = macmount::list(&t, &scratch("list")).unwrap_or_default();
            entries
                .iter()
                .filter_map(|e| mac_mounted(&text, e))
                .collect()
        }
        Ok(Platform::Win(h)) => {
            let text = winmount::list(&*h).unwrap_or_default();
            entries
                .iter()
                .filter_map(|e| win_mounted(&text, e))
                .collect()
        }
        Err(_) => Vec::new(),
    }
}

/// The mount of this machine's folder on a Mac: the port and the place the background process wrote down, found in the system's list.
fn mac_mounted(text: &str, e: &store::Entry) -> Option<Mounted> {
    let port: u16 = std::fs::read_to_string(port_file(e))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let point = PathBuf::from(
        std::fs::read_to_string(point_file(e))
            .ok()?
            .trim_end_matches('\n'),
    );
    macmount::is_open(text, port, &point).then(|| Mounted {
        point,
        id: e.id.clone(),
    })
}

/// The mount of this computer's folder on Windows: the port and the drive letter the background process wrote down, found in `net use`.
fn win_mounted(text: &str, e: &store::Entry) -> Option<Mounted> {
    let port: u16 = std::fs::read_to_string(port_file(e))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let letter = winmount::parse_letter(&std::fs::read_to_string(point_file(e)).ok()?).ok()?;
    winmount::is_open(text, port, letter).then(|| Mounted {
        point: PathBuf::from(format!("{letter}:")),
        id: e.id.clone(),
    })
}

// ---- where ----

/// A name safe to use as a folder name: letters, digits, `-`, `_` and `.`, no spaces.
fn folder_word(name: &str) -> String {
    let w: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let w = w.trim_matches(|c| c == '-' || c == '.').to_string();
    if w.is_empty() {
        "machine".into()
    } else {
        w
    }
}

/// Where the folder opens when no place is given: `~/cloud-<name>`.
#[cfg(unix)]
pub fn default_point(home: &Path, name: &str) -> PathBuf {
    home.join(format!("cloud-{}", folder_word(name)))
}

#[cfg(unix)]
fn same_or_inside(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b)
}

/// May the folder open at `point`? Never inside a folder this computer shares with a cloud machine (the two would feed
/// each other), never around one, never the provider's own folder, and only on a folder that is empty (or not there yet).
#[cfg(unix)]
pub fn check_point(point: &Path, home: &Path, shared: &[PathBuf]) -> Result<(), String> {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    let real_home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let own = crate::provider::words().own_folder;
    if lower(point) == lower(&home.join(own)) || lower(point) == lower(&real_home.join(own)) {
        return Err(format!(
            "{} is the {own} folder; choose another place for the cloud machine's folder",
            point.display()
        ));
    }
    for s in shared {
        let s = s.canonicalize().unwrap_or_else(|_| s.clone());
        if same_or_inside(point, &s) || same_or_inside(&s, point) {
            return Err(format!(
                "{} overlaps {}, the folder this computer shares with a cloud machine; choose a place outside it",
                point.display(),
                s.display()
            ));
        }
    }
    match std::fs::read_dir(point).map(|mut d| d.next().is_some()) {
        Ok(true) => Err(format!(
            "{} is not empty; choose an empty folder (or a new one)",
            point.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", point.display())),
    }
}

/// The place for the mount, made absolute and (when it exists) canonical. The last part is created if missing; the flag
/// says whether it was made here (and so may be removed again if the folder does not open).
#[cfg(unix)]
fn prepare_point(
    arg: Option<&Path>,
    home: &Path,
    name: &str,
    shared: &[PathBuf],
) -> Result<(PathBuf, bool), String> {
    let wanted = match arg {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => std::env::current_dir().map_err(|e| e.to_string())?.join(p),
        None => default_point(home, name),
    };
    // Resolve through symlinks before judging the place: an alias into the shared folder is the shared folder. A place that is
    // not there yet is its existing parent (resolved) plus its own name.
    let point = match wanted.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = wanted.file_name().ok_or_else(|| {
                format!("{} is not a place a folder can open at", wanted.display())
            })?;
            let parent = wanted.parent().unwrap_or(Path::new("."));
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            let parent = parent
                .canonicalize()
                .map_err(|e| format!("the folder above {} is not usable: {e}", wanted.display()))?;
            parent.join(name)
        }
        Err(e) => return Err(format!("{}: {e}", wanted.display())),
    };
    check_point(&point, home, shared)?;
    let made = !point.exists();
    if made {
        std::fs::create_dir(&point).map_err(|e| format!("cannot make {}: {e}", point.display()))?;
    }
    Ok((point, made))
}

// ---- what this computer needs ----

/// What `avr mount` and `avr unmount` say on a system that is not Linux, a Mac or Windows.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn not_here() -> String {
    format!(
        "{bin} mount works on Linux, on a Mac and on Windows only. Your shared folder keeps working as before.",
        bin = crate::provider::bin()
    )
}

/// How this computer opens a folder in place.
#[derive(Debug, Clone)]
enum Platform {
    /// Linux: FUSE, through link-mount's kernel shell.
    #[cfg(target_os = "linux")]
    Fuse,
    /// A Mac: link-mount's WebDAV server on the loopback, opened with the system's own `mount_webdav`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    // elsewhere only the tests play a Mac
    Mac(macmount::Tools),
    /// Windows: the same server, opened as a drive letter with the system's own WebDAV client (`net use`).
    #[cfg_attr(not(windows), allow(dead_code))] // elsewhere only the tests play Windows
    Win(winmount::Handle),
}

/// What this computer opens a folder with, or why it cannot.
fn platform() -> Result<Platform, String> {
    // the tests play a Mac on Linux with stand-in tools; a release build never looks at this
    #[cfg(debug_assertions)]
    {
        if let Some(dir) = std::env::var_os("AVR_MAC_TOOLS_DIR") {
            return Ok(Platform::Mac(macmount::Tools::from_dir(Path::new(&dir))));
        }
        if let Some(dir) = std::env::var_os("AVR_WIN_TOOLS_DIR") {
            return Ok(Platform::Win(Arc::new(winmount::Tools::from_dir(
                Path::new(&dir),
            ))));
        }
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Platform::Fuse)
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Platform::Mac(macmount::Tools::system()))
    }
    #[cfg(windows)]
    {
        Ok(Platform::Win(Arc::new(winmount::Tools::system())))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Err(not_here())
    }
}

/// Why a folder cannot be opened here at all, in plain words; `None` when the pieces are there.
pub fn missing_pieces() -> Option<String> {
    match platform() {
        Err(e) => Some(e),
        Ok(Platform::Mac(t)) => t.missing(),
        Ok(Platform::Win(h)) => {
            (h.webclient() == winmount::WebClient::Missing).then(winmount::missing_words)
        }
        #[cfg(target_os = "linux")]
        Ok(Platform::Fuse) => {
            let usable = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/fuse")
                .is_ok();
            if !usable || fusermount().is_none() {
                return Some(
                    "opening a folder in place needs FUSE, which is not available on this computer. Install it \
                     (Debian and Ubuntu: sudo apt install fuse3; Fedora: sudo dnf install fuse3; Arch: sudo pacman -S fuse3), then try again."
                        .into(),
                );
            }
            None
        }
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn fusermount() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    ["fusermount3", "fusermount"].iter().find_map(|n| {
        std::env::split_paths(&path)
            .map(|d| d.join(n))
            .find(|p| p.is_file())
    })
}

fn pid_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.pid")
}

fn status_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.status")
}

/// A Mac: the port of the local server and the place the folder is open at, written down while it is open (the system's list of
/// mounts shows only the address, so these say which folder is whose).
fn port_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.port")
}

fn point_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.point")
}

/// Windows: held open (shared with no one) by the background process while it keeps the folder open.
fn lock_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.lock")
}

/// Windows: `avr unmount` makes this file to ask the background process to close the folder (a signal cannot be sent to it there).
fn close_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.close")
}

fn log_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.log")
}

/// Where fetched files are kept while the folder is open: emptied each time it opens.
fn cache_dir(home: &Path, entry: &store::Entry) -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cache"))
        .join(crate::provider::words().cache_dir)
        .join(format!("mount-{}", folder_word(&entry.id)))
}

// ---- avr mount ----

pub struct StartArgs<'a> {
    pub root: &'a Path,
    pub entry: &'a store::Entry,
    pub dir_arg: Option<PathBuf>,
    pub home: &'a Path,
    pub exe: &'a Path,
    /// `Some`: wake the cloud machine first (`avr mount`, a person asked). `None`: never send a wake request and
    /// never ask the platform anything (the background service, which only opens what is already running).
    pub wake: Option<provider::Wake>,
    /// The names the platform may know this machine by (what was typed, then its address name).
    pub names: Vec<String>,
    pub wake_timeout: Duration,
}

/// `avr mount`: wake the cloud machine, open its folder in the background and return. Exit status 0 when it is open.
pub async fn start(a: StartArgs<'_>) -> Result<u8, String> {
    if let Some(why) = missing_pieces() {
        return Err(why);
    }
    if let Some(m) = current_mounts(std::slice::from_ref(a.entry))
        .into_iter()
        .find(|m| m.id == a.entry.id)
    {
        let state = std::fs::read_to_string(status_file(a.entry)).unwrap_or_default();
        println!(
            "The folder of {} is already open at {}{}.",
            a.entry.name,
            m.point.display(),
            if state.trim().is_empty() {
                String::new()
            } else {
                format!(" ({})", state.trim())
            }
        );
        println!(
            "Close it with: {bin} unmount {}",
            a.entry.name,
            bin = crate::provider::bin()
        );
        return Ok(0);
    }
    let (point, made) = choose_place(&a)?;
    // wake it first (like `avr wait`), so a stopped cloud machine does not make the folder fail to open
    if let Some(wake) = &a.wake {
        let say = |l: &str| eprintln!("{l}");
        if let Err(f) = provider()
            .wake(
                wake,
                &a.names,
                true,
                a.entry.cfg.platform_id.as_deref(),
                a.wake_timeout,
                &say,
            )
            .await
        {
            return Err(f.why);
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let log = opts
        .open(log_file(a.entry))
        .map_err(|e| format!("{}: {e}", log_file(a.entry).display()))?;
    let mut cmd = Command::new(a.exe);
    cmd.arg("--config-dir")
        .arg(a.root)
        .arg("mount")
        .arg(&a.entry.name)
        .arg(&point)
        .arg("--serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log));
    // its own group: Ctrl-C here, or closing this window, does not close the folder
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start the background process: {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or("no output from the background process")?;
    let wait_ready = tokio::task::spawn_blocking(move || {
        let mut notes = Vec::new();
        let mut out = std::io::BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match out.read_line(&mut line) {
                Ok(0) | Err(_) => return (false, notes),
                Ok(_) => match line.trim() {
                    READY => return (true, notes),
                    l => notes.extend(l.strip_prefix("NOTE ").map(str::to_string)),
                },
            }
        }
    });
    match tokio::time::timeout(READY_WAIT, wait_ready).await {
        Ok(Ok((true, notes))) => {
            for n in notes {
                println!("{n}");
            }
            match link_remote::connect::far_end() {
                Some(name) => println!("The folder {name} shares is open at {}", point.display()),
                None => println!("The cloud machine's folder is open at {}", point.display()),
            }
            if matches!(platform(), Ok(Platform::Win(_))) {
                for l in winmount::limits_words() {
                    println!("{l}");
                }
            }
            println!(
                "Files are fetched when you open them. Close it with: {bin} unmount {}",
                a.entry.name,
                bin = crate::provider::bin()
            );
            Ok(0)
        }
        other => {
            let _ = child.kill();
            let _ = child.wait();
            if made {
                let _ = std::fs::remove_dir(&point); // only a folder made for this, and only if still empty
            }
            let log = std::fs::read_to_string(log_file(a.entry)).unwrap_or_default();
            let last: Vec<&str> = log.lines().rev().take(6).collect();
            let why = last.into_iter().rev().collect::<Vec<_>>().join("\n");
            Err(match other {
                Err(_) => format!(
                    "the folder did not open within {} seconds{}",
                    READY_WAIT.as_secs(),
                    if why.is_empty() {
                        String::new()
                    } else {
                        format!(":\n{why}")
                    }
                ),
                _ if why.is_empty() => "the folder could not be opened".into(),
                _ => why,
            })
        }
    }
}

/// Where the folder opens, and whether the place was made here: a folder on Linux and on a Mac, a drive letter on Windows (the one asked for, or the first free one).
fn choose_place(a: &StartArgs<'_>) -> Result<(PathBuf, bool), String> {
    if let Platform::Win(h) = platform()? {
        let asked = a
            .dir_arg
            .as_deref()
            .map(|p| winmount::parse_letter(&p.to_string_lossy()))
            .transpose()?;
        let letter = winmount::choose(&*h, asked)?;
        return Ok((PathBuf::from(format!("{letter}:")), false));
    }
    #[cfg(unix)]
    {
        let shared: Vec<PathBuf> = store::load_all(a.root)
            .into_iter()
            .filter_map(|e| e.cfg.folder)
            .collect();
        prepare_point(a.dir_arg.as_deref(), a.home, &a.entry.name, &shared)
    }
    #[cfg(not(unix))]
    {
        Err("this computer has no place to open a folder at".into())
    }
}

/// Files of the background process that are removed when it ends, however it ends.
struct Files(Vec<PathBuf>);

impl Drop for Files {
    fn drop(&mut self) {
        for f in &self.0 {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// The right to serve a machine's folder, and the files that say so. Fields drop in order: the lock is let go first, so its file can then be removed.
struct Claim<L> {
    _lock: L,
    _files: Files,
}

/// Become the one process serving this machine's folder: take `hold` (on Windows the lock) FIRST, and only then touch what other processes read (the pid,
/// the port, the place, the status) or register it for removal. A second process that loses is refused before it has changed or will delete anything
/// of the first one's.
fn claim<L>(
    entry: &store::Entry,
    hold: impl FnOnce(&store::Entry) -> Result<L, String>,
) -> Result<Claim<L>, String> {
    let lock = hold(entry)?;
    let _ = std::fs::write(pid_file(entry), format!("{}\n", std::process::id()));
    // gone on every way out
    let files = Files(vec![
        pid_file(entry),
        status_file(entry),
        port_file(entry),
        point_file(entry),
        close_file(entry),
        lock_file(entry),
    ]);
    let _ = std::fs::remove_file(close_file(entry)); // a request from before is not this folder's
    Ok(Claim {
        _lock: lock,
        _files: files,
    })
}

fn say_state(entry: &store::Entry, words: &str) {
    eprintln!("{words}");
    let _ = std::fs::write(status_file(entry), format!("{words}\n"));
}

fn state_words(s: &LinkState) -> String {
    if let (Some(name), false) = (
        link_remote::connect::far_end(),
        matches!(s, LinkState::Online),
    ) {
        return match s {
            LinkState::Connecting => format!("connecting to {name}"),
            _ => format!("cannot reach {name} (off, offline or not running its background service); reconnects by itself"),
        };
    }
    match s {
        LinkState::Online => "connected".into(),
        LinkState::Connecting => "connecting to the cloud machine".into(),
        LinkState::Unavailable => "cloud machine stopped; reconnects by itself".into(),
        LinkState::Offline(why) => {
            format!("cannot reach the cloud machine ({why}); reconnects by itself")
        }
        // the platform's own words for these, the same as the other commands say
        other => link_core::answer::of_state(other)
            .map(crate::cmds::answer_line)
            .unwrap_or_else(|| "cannot reach the cloud machine; reconnects by itself".into()),
    }
}

/// The folder, open: what is kept until the process ends. On a Mac and on Windows it holds the loopback server (dropped last, so nothing listens
/// after the folder is closed).
enum Opened {
    #[cfg(target_os = "linux")]
    Fuse(tokio::task::JoinHandle<()>),
    Dav {
        _listener: link_mount::webdav::Listener,
        watch: tokio::task::JoinHandle<()>,
    },
}

impl Opened {
    /// Resolves when someone else closed the folder (Finder's eject, `umount`, `fusermount`).
    async fn ended(&mut self) {
        match self {
            #[cfg(target_os = "linux")]
            Opened::Fuse(h) => {
                let _ = h.await;
            }
            Opened::Dav { watch, .. } => {
                let _ = watch.await;
            }
        }
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        match self {
            #[cfg(target_os = "linux")]
            Opened::Fuse(_) => {}
            Opened::Dav { watch, .. } => watch.abort(),
        }
    }
}

/// Run a blocking tool call without holding up the runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

/// Open the folder at `point`: FUSE on Linux; on a Mac the loopback server, then `mount_webdav` on its address. Nothing is left
/// listening when the Mac's mount fails.
async fn attach(
    platform: &Platform,
    vfs: &link_mount::vfs::Vfs,
    entry: &store::Entry,
    point: &Path,
) -> Result<Opened, String> {
    match platform {
        #[cfg(target_os = "linux")]
        Platform::Fuse => {
            let session = link_mount::fuse::mount_as(
                vfs.clone(),
                point,
                &format!("avr:{}", entry.id),
                Some("avr"),
            )
            .map_err(|e| format!("cannot open the folder at {}: {e}", point.display()))?;
            Ok(Opened::Fuse(tokio::spawn(async move {
                let _ = tokio::task::spawn_blocking(move || session.join()).await;
            })))
        }
        Platform::Mac(tools) => {
            let (t, p, name) = (tools.clone(), point.to_path_buf(), entry.name.clone());
            attach_dav(
                vfs,
                entry,
                point,
                Dav {
                    mount: Box::new({
                        let (t, p) = (t.clone(), p.clone());
                        move |url| macmount::mount_webdav(&t, &url, &p, &name, &scratch("mount"))
                    }),
                    open_now: Arc::new({
                        let (t, p) = (t.clone(), p.clone());
                        move |port| macmount::open_now(&t, &scratch("list"), port, &p)
                    }),
                    force_close: Box::new(move || {
                        let _ = macmount::umount(&t, &p, true, &scratch("umount"));
                    }),
                    not_opened: "macOS did not open the folder",
                },
            )
            .await
        }
        Platform::Win(h) => {
            let letter = win_letter(point)?;
            attach_dav(
                vfs,
                entry,
                point,
                Dav {
                    mount: Box::new({
                        let h = h.clone();
                        move |url| winmount::mount(&*h, &url, letter)
                    }),
                    open_now: Arc::new({
                        let h = h.clone();
                        move |port| winmount::open_now(&*h, port, letter)
                    }),
                    force_close: Box::new({
                        let h = h.clone();
                        move || {
                            let _ = winmount::unmount(&*h, letter, true);
                        }
                    }),
                    not_opened: "Windows did not open the folder",
                },
            )
            .await
        }
    }
}

/// What a system's own WebDAV client needs to open and close the folder of the loopback server.
struct Dav {
    /// Open this address (it holds the server's secret: it goes to the client and nowhere else).
    mount: Box<dyn FnOnce(String) -> Result<(), String> + Send>,
    /// Is the folder of the server on this port open now? `None`: the system could not be asked.
    open_now: Arc<dyn Fn(u16) -> Option<bool> + Send + Sync>,
    /// Take back what may have been made, even with files open in it.
    force_close: Box<dyn FnOnce() + Send>,
    /// Said when the client answered yes and the system does not list the folder.
    not_opened: &'static str,
}

/// The loopback server, then the system's client on its address. Nothing is left listening when the folder does not open.
async fn attach_dav(
    vfs: &link_mount::vfs::Vfs,
    entry: &store::Entry,
    point: &Path,
    dav: Dav,
) -> Result<Opened, String> {
    let listener = link_mount::webdav::serve_vfs(vfs.clone())
        .await
        .map_err(|e| format!("cannot start the local server for the folder: {e}"))?;
    let port = listener.addr().port();
    let url = listener.url(); // holds a secret: handed to the client and nowhere else
    let Dav {
        mount,
        open_now,
        force_close,
        not_opened,
    } = dav;
    blocking(move || mount(url)).await??; // on a failure the listener goes with this return
    let _ = std::fs::write(port_file(entry), format!("{port}\n"));
    let _ = std::fs::write(point_file(entry), format!("{}\n", point.display()));
    let up = blocking({
        let open_now = open_now.clone();
        move || open_now(port)
    })
    .await?;
    if up != Some(true) {
        // the client said yes but the system does not list the folder: take back what may have been made
        let _ = blocking(force_close).await;
        return Err(not_opened.into());
    }
    // someone else closing it (Finder's eject, `net use /delete`) ends the process; found by looking now and then
    let watch = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let open_now = open_now.clone();
            let open = tokio::task::spawn_blocking(move || open_now(port)).await;
            // a list that could not be had is not an eject: only a list without the folder is
            if matches!(open, Ok(Some(false))) {
                break;
            }
        }
    });
    Ok(Opened::Dav {
        _listener: listener,
        watch,
    })
}

/// The drive letter of a Windows mount point (`Z:`).
fn win_letter(point: &Path) -> Result<char, String> {
    winmount::parse_letter(&point.to_string_lossy())
}

/// What asks the background process to close the folder or to carry on.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    /// `avr unmount` (or Ctrl-C): send what is unsent, then close.
    Close,
    /// The terminal that started it was closed: the folder stays open.
    Hangup,
}

/// The signals the background process listens to (Unix).
#[cfg(unix)]
struct Stops {
    term: tokio::signal::unix::Signal,
    int: tokio::signal::unix::Signal,
    hup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Stops {
    fn new(_entry: &store::Entry) -> Result<Stops, String> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Stops {
            term: signal(SignalKind::terminate()).map_err(|e| e.to_string())?,
            int: signal(SignalKind::interrupt()).map_err(|e| e.to_string())?,
            hup: signal(SignalKind::hangup()).map_err(|e| e.to_string())?,
        })
    }

    async fn next(&mut self) -> Stop {
        tokio::select! {
            _ = self.term.recv() => Stop::Close,
            _ = self.int.recv() => Stop::Close,
            _ = self.hup.recv() => Stop::Hangup,
        }
    }
}

/// Ctrl-C, and the file `avr unmount` makes (Windows has no signal to send to a process with no console).
#[cfg(windows)]
struct Stops {
    // a process with no console may not get these two; the file is the way that always works
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
    ctrl_break: Option<tokio::signal::windows::CtrlBreak>,
    tick: tokio::time::Interval,
    close: PathBuf,
}

#[cfg(windows)]
impl Stops {
    fn new(entry: &store::Entry) -> Result<Stops, String> {
        Ok(Stops {
            ctrl_c: tokio::signal::windows::ctrl_c().ok(),
            ctrl_break: tokio::signal::windows::ctrl_break().ok(),
            tick: tokio::time::interval(Duration::from_millis(250)),
            close: close_file(entry),
        })
    }

    async fn next(&mut self) -> Stop {
        loop {
            tokio::select! {
                _ = ctrl_c_or_wait(&mut self.ctrl_c) => return Stop::Close,
                _ = ctrl_break_or_wait(&mut self.ctrl_break) => return Stop::Close,
                _ = self.tick.tick() => {
                    // taking the file away is how the request is seen once
                    if std::fs::remove_file(&self.close).is_ok() {
                        return Stop::Close;
                    }
                }
            }
        }
    }
}

/// Wait for Ctrl-C, or for ever when this process could not ask for it.
#[cfg(windows)]
async fn ctrl_c_or_wait(h: &mut Option<tokio::signal::windows::CtrlC>) {
    match h {
        Some(h) => {
            h.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Wait for Ctrl-Break, or for ever when this process could not ask for it.
#[cfg(windows)]
async fn ctrl_break_or_wait(h: &mut Option<tokio::signal::windows::CtrlBreak>) {
    match h {
        Some(h) => {
            h.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Windows: keep `mount.lock` open, shared with no one, for as long as the folder is open.
#[cfg(windows)]
fn hold_lock(entry: &store::Entry) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .share_mode(0)
        .open(lock_file(entry))
        .map_err(|e| format!("{}: {e}", lock_file(entry).display()))
}

/// Windows: is a process keeping this machine's folder open (is its lock held)?
#[cfg(windows)]
fn lock_held(entry: &store::Entry) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    matches!(std::fs::File::open(lock_file(entry)), Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// The background process (`avr mount <machine> <dir> --serve`): open the folder and keep it open until it is
/// unmounted or this process is told to stop.
pub async fn serve(
    key: KeyPair,
    to: Target,
    entry: &store::Entry,
    point: &Path,
    home: &Path,
) -> Result<u8, String> {
    use link_mount::vfs::{Config, Vfs};
    let platform = platform()?;
    #[cfg(windows)]
    let _claim = claim(entry, hold_lock)?;
    #[cfg(not(windows))]
    let _claim = claim(entry, |_| Ok(()))?;
    let conn = remote::Conn::dial_with(key, to, &entry.dir, |c| {
        c.pool_size = 2;
        c.unavailable_pause = Duration::from_secs(5 * 60);
    });
    // Is the folder served at all? An older program on the machine closes the stream unanswered.
    probe(&conn).await?;
    let mut cfg = Config::new(cache_dir(home, entry));
    cfg.channel = MACHINE_CHANNEL;
    // a cloud machine that cannot watch its folder reports nothing; looking again now and then is the safety net
    cfg.poll = Some(Duration::from_secs(60));
    let vfs = Vfs::start(cfg, conn.client.sessions().clone(), &conn.client.registry)
        .map_err(|e| format!("cache: {e}"))?;
    if let Some((dir, n)) = vfs.recovered() {
        let said = format!(
            "{n} unsent change{} from a folder that closed unexpectedly {} saved in {}",
            plural(n),
            if n == 1 { "was" } else { "were" },
            dir.display()
        );
        eprintln!("{said}");
        println!("NOTE {said}");
    }
    if !vfs.wait_listed(LISTING_WAIT).await {
        eprintln!("the cloud machine's folder is still being listed; opening it anyway");
    }
    let mut opened = attach(&platform, &vfs, entry, point).await?;
    say_state(entry, "connected");
    {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{READY}");
        let _ = out.flush();
    }
    // from here on messages go to the log (stdout may be gone)
    let mut state = conn.client.watch_state();
    let mut stops = Stops::new(entry)?;
    let mut last = state_words(&LinkState::Online);
    loop {
        tokio::select! {
            stop = stops.next() => {
                // closing a terminal does not close the folder
                if stop == Stop::Close && close_ours(&platform, &vfs, entry, point, &state.borrow()).await { break }
            }
            _ = opened.ended() => break, // someone else unmounted it
            changed = state.changed() => {
                if changed.is_err() { break }
                let words = state_words(&state.borrow());
                if words != last {
                    say_state(entry, &words);
                    last = words;
                }
            }
        }
    }
    // Whatever is still unsent is not given up: keep trying for a while. (A stop request while waiting ends the wait; the
    // files are then saved aside by the next `avr mount`, see `Vfs::recovered`.)
    let end = tokio::time::Instant::now() + Duration::from_secs(10 * 60);
    loop {
        let left = vfs.flush_all(FLUSH_WAIT).await;
        if left == 0 || tokio::time::Instant::now() > end {
            if left > 0 {
                eprintln!("{left} changed file(s) never reached the cloud machine; they are saved aside the next time the folder is opened");
            }
            break;
        }
        eprintln!("{left} changed file(s) not sent yet; trying again");
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            stop = stops.next() => if stop == Stop::Close { break },
        }
    }
    conn.finish().await;
    drop(opened); // on a Mac and on Windows the loopback server stops here, after the last change was sent
    Ok(0)
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

fn refused_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.refused")
}

fn discard_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.discard")
}

fn dropped_file(entry: &store::Entry) -> PathBuf {
    entry.dir.join("mount.dropped")
}

/// A request to close the folder (`avr unmount` signals this process). Unsent changes go to the cloud machine first; while
/// they cannot, the folder stays open and `mount.refused` says why. `--discard` (the file `mount.discard`) drops them instead.
/// True when the folder is closed.
async fn close_ours(
    platform: &Platform,
    vfs: &link_mount::vfs::Vfs,
    entry: &store::Entry,
    point: &Path,
    state: &LinkState,
) -> bool {
    let _ = std::fs::remove_file(refused_file(entry));
    let discard = std::fs::remove_file(discard_file(entry)).is_ok();
    let refuse = |why: String| {
        eprintln!("{why}");
        let _ = std::fs::write(refused_file(entry), why);
        false
    };
    if discard {
        let n = vfs.discard_unsent();
        let _ = std::fs::write(dropped_file(entry), n.to_string());
    } else {
        let n = vfs.flush_all(FLUSH_WAIT).await;
        if n > 0 {
            let why = if matches!(state, LinkState::Unavailable) {
                "is stopped"
            } else {
                "cannot be reached"
            };
            return refuse(format!(
                "{n} change{} you saved {} not reached the cloud machine yet, and the cloud machine {why}. Start it with `{bin} wait {}`, then run `{bin} unmount` again. To close the folder anyway and drop {}, run `{bin} unmount --discard`.",
                plural(n),
                if n == 1 { "has" } else { "have" },
                entry.name,
                if n == 1 { "it" } else { "them" },
                bin = crate::provider::bin()
            ));
        }
    }
    let busy = |text: &str| {
        if text.contains("busy") {
            format!("{} is in use; close what is open in it (a terminal in that folder counts) and try again", point.display())
        } else {
            format!("could not close {}: {}", point.display(), text.trim())
        }
    };
    match platform {
        #[cfg(target_os = "linux")]
        Platform::Fuse => {
            let Some(fm) = fusermount() else {
                return refuse("cannot find fusermount; is FUSE installed?".into());
            };
            match Command::new(fm).arg("-u").arg(point).output() {
                Ok(o) if o.status.success() => true,
                Ok(o) => refuse(busy(&String::from_utf8_lossy(&o.stderr))),
                Err(e) => refuse(format!("cannot run fusermount: {e}")),
            }
        }
        // the changes are sent: now the folder is closed, and only then does the local server stop (when this process ends)
        Platform::Mac(tools) => {
            let (t, p, tmp) = (tools.clone(), point.to_path_buf(), scratch("umount"));
            match blocking(move || macmount::umount(&t, &p, false, &tmp)).await {
                Ok(Ok(())) => true,
                Ok(Err(e)) => refuse(busy(&e)),
                Err(e) => refuse(e),
            }
        }
        Platform::Win(h) => {
            let h = h.clone();
            let port = std::fs::read_to_string(port_file(entry))
                .ok()
                .and_then(|t| t.trim().parse::<u16>().ok());
            let closed = match (win_letter(point), port) {
                (Ok(letter), Some(port)) => {
                    blocking(move || winmount::unmount_ours(&*h, letter, port, false))
                        .await
                        .and_then(|r| r)
                }
                _ => Err("cannot tell which drive is this folder's".into()),
            };
            match closed {
                Ok(()) => true,
                Err(e) => refuse(e), // says by itself when files are open in it
            }
        }
    }
}

/// Ask for nothing and see whether the cloud machine answers on `mfs`: any reply (even a refusal of an empty
/// request) means it serves its folder; a stream that closes with no reply means its program does not know the channel.
async fn probe(conn: &remote::Conn) -> Result<(), String> {
    let s = conn.open(MACHINE_CHANNEL).await?;
    let mut m = MsgStream::new(s);
    let ask = Request::Read {
        path: String::new(),
        offset: 0,
        len: 0,
    };
    // A program that does not know the channel closes it at once, and under load that can beat our first write:
    // a failed write on a channel we just opened is the same answer as a close with no reply.
    let answer = match m.send(&ask.encode()).await {
        Ok(()) => tokio::time::timeout(Duration::from_secs(10), m.recv()).await,
        Err(_) => Ok(None),
    };
    match answer {
        Ok(Some(b)) if Reply::decode(&b).is_some() => Ok(()),
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(match link_remote::connect::far_end() {
            Some(name) => format!("{name} does not share a folder with this computer (its owner can run: {bin} share <folder> --with <this computer's name>)", bin = crate::provider::bin()),
            None => too_old_words(),
        }),
        Err(_) => Err(match link_remote::connect::far_end() {
            Some(name) => format!("{name} did not answer in time"),
            None => "the cloud machine did not answer in time".into(),
        }),
    }
}

/// Said when the cloud machine's program does not know the channel the folder is served on.
pub fn too_old_words() -> String {
    format!(
        "the cloud machine needs updating before its folder can be opened here (its {} is too old)",
        crate::provider::words().machine_program
    )
}

// ---- avr unmount ----

/// `avr unmount [<machine>|<folder>]`: close the folder and wait for unsent changes to reach the cloud machine.
pub async fn unmount(root: &Path, what: Option<&str>, discard: bool) -> Result<u8, String> {
    // closing needs no FUSE check: with nothing open it says so; only a system that cannot open folders at all is refused
    platform()?;
    let mut all = store::load_all(root);
    all.extend(crate::anyend::entries(root)); // the folders paired computers share
                                              // only the folders of machines set up with this config (another config directory has its own)
    let mounts: Vec<Mounted> = current_mounts(&all)
        .into_iter()
        .filter(|m| all.iter().any(|e| e.id == m.id))
        .collect();
    let chosen: Vec<&Mounted> = match what {
        None => mounts.iter().collect(),
        Some(w) => {
            let by_machine = store::find(&all, w).ok().map(|e| e.id.clone());
            // a dead mount cannot be resolved (ENOTCONN): then the path as typed has to match
            let by_path = Some(typed_point(w));
            mounts
                .iter()
                .filter(|m| {
                    by_machine.as_deref() == Some(m.id.as_str())
                        || by_path.as_deref() == Some(m.point.as_path())
                })
                .collect()
        }
    };
    match (chosen.as_slice(), what) {
        ([], None) => {
            println!("No cloud machine folder is open.");
            Ok(0)
        }
        ([], Some(w)) => Err(format!("no open cloud machine folder matches \"{w}\"")),
        ([one], _) => close(&all, one, discard).await,
        (many, None) => Err(format!(
            "several folders are open; say which: {}",
            many.iter()
                .map(|m| m.point.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        (many, Some(_)) => {
            let mut code = 0;
            for m in many {
                code = code.max(close(&all, m, discard).await?);
            }
            Ok(code)
        }
    }
}

/// The place typed to `avr unmount`: where it leads when that can be told; on Windows a drive letter (`z`, `Z:`).
fn typed_point(w: &str) -> PathBuf {
    if let (Ok(Platform::Win(_)), Ok(l)) = (platform(), winmount::parse_letter(w)) {
        return PathBuf::from(format!("{l}:"));
    }
    Path::new(w)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(w))
}

/// The background process behind a mount, if it is there: the pid file names it, and its command line must be ours for this folder.
#[cfg(unix)]
fn live_process(entry: &store::Entry, point: &Path) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(pid_file(entry))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    // `/proc` where there is one; elsewhere (a Mac) `ps` with its own arguments, and the command line is one text
    let args: Vec<Vec<u8>> = match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(c) => c.split(|b| *b == 0).map(<[u8]>::to_vec).collect(),
        Err(_) => {
            let out = Command::new("/bin/ps")
                .args(["-p", &pid.to_string(), "-o", "command="])
                .stdin(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())?;
            vec![out.stdout]
        }
    };
    let has = |s: &[u8]| {
        args.iter()
            .any(|a| a == s || a.windows(s.len()).any(|w| w == s))
    };
    (has(b"--serve") && has(b"mount") && has(point.as_os_str().as_encoded_bytes())).then_some(pid)
}

/// The background process behind a mount, if it is there: it holds `mount.lock` (Windows lets no one else open a file held that way).
#[cfg(windows)]
fn live_process(entry: &store::Entry, _point: &Path) -> Option<i32> {
    lock_held(entry).then(|| {
        std::fs::read_to_string(pid_file(entry))
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0)
    })
}

/// What the settings folder keeps of a mount whose process is gone.
fn forget(entry: &store::Entry) {
    for f in [
        pid_file(entry),
        port_file(entry),
        point_file(entry),
        status_file(entry),
        close_file(entry),
        lock_file(entry),
    ] {
        let _ = std::fs::remove_file(f);
    }
}

async fn close(all: &[store::Entry], m: &Mounted, discard: bool) -> Result<u8, String> {
    let Some(entry) = all.iter().find(|e| e.id == m.id) else {
        return Err(format!(
            "that folder belongs to another setup of {bin}",
            bin = crate::provider::bin()
        ));
    };
    let still_open = || {
        current_mounts(all)
            .iter()
            .any(|x| x.point == m.point && x.id == m.id)
    };
    match live_process(entry, &m.point) {
        None => {
            // nothing runs behind this mount any more (it was killed): detach the dead mount
            match platform()? {
                #[cfg(target_os = "linux")]
                Platform::Fuse => {
                    let fm = fusermount().ok_or("cannot find fusermount; is FUSE installed?")?;
                    let out = Command::new(fm)
                        .arg("-u")
                        .arg("-z")
                        .arg(&m.point)
                        .output()
                        .map_err(|e| format!("cannot run fusermount: {e}"))?;
                    if !out.status.success() {
                        return Err(format!(
                            "could not close {}: {}",
                            m.point.display(),
                            String::from_utf8_lossy(&out.stderr).trim()
                        ));
                    }
                }
                Platform::Mac(tools) => {
                    let (p, tmp) = (m.point.clone(), scratch("umount"));
                    blocking(move || macmount::umount(&tools, &p, true, &tmp))
                        .await?
                        .map_err(|e| format!("could not close {}: {e}", m.point.display()))?;
                    forget(entry);
                }
                Platform::Win(h) => {
                    let letter = win_letter(&m.point)?;
                    let port = std::fs::read_to_string(port_file(entry))
                        .ok()
                        .and_then(|t| t.trim().parse::<u16>().ok())
                        .ok_or("cannot tell which drive is this folder's")?;
                    blocking(move || winmount::unmount_ours(&*h, letter, port, true))
                        .await?
                        .map_err(|e| format!("could not close {}: {e}", m.point.display()))?;
                    forget(entry);
                }
            }
            println!(
                "Closed {} (the process that kept it open was no longer running).",
                m.point.display()
            );
            return Ok(0);
        }
        Some(pid) => {
            let _ = std::fs::remove_file(refused_file(entry));
            let _ = std::fs::remove_file(dropped_file(entry));
            if discard {
                std::fs::write(discard_file(entry), "")
                    .map_err(|e| format!("{}: {e}", discard_file(entry).display()))?;
            } else {
                let _ = std::fs::remove_file(discard_file(entry));
            }
            #[cfg(unix)]
            {
                // SAFETY: a plain signal to the process whose command line was just checked to be this folder's mount.
                if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
                    return Err(
                        "cannot ask the process that keeps the folder open to close it".into(),
                    );
                }
            }
            #[cfg(windows)]
            {
                // the process holding the lock of this folder looks for this file
                let _ = pid;
                std::fs::write(close_file(entry), "")
                    .map_err(|e| format!("{}: {e}", close_file(entry).display()))?;
            }
        }
    }
    // the process sends what is unsent, then detaches; it says no (mount.refused) when it cannot
    let end = tokio::time::Instant::now() + FLUSH_WAIT + Duration::from_secs(20);
    while still_open() {
        if let Ok(why) = std::fs::read_to_string(refused_file(entry)) {
            return Err(why.trim().to_string());
        }
        if tokio::time::Instant::now() > end {
            return Err("the folder did not close in time; its messages are in mount.log next to the machine's settings".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // the process leaves once everything is sent (it is still trying when a change cannot go: then it says so)
    let leave = tokio::time::Instant::now() + FLUSH_WAIT + Duration::from_secs(5);
    while live_process(entry, &m.point).is_some() && tokio::time::Instant::now() < leave {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if live_process(entry, &m.point).is_some() {
        eprintln!(
            "The folder is closed, but some changes are still being sent to the cloud machine."
        );
    }
    if let Some(n) = std::fs::read_to_string(dropped_file(entry))
        .ok()
        .and_then(|t| t.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
    {
        println!(
            "Dropped {n} change{} that had not reached the cloud machine.",
            plural(n)
        );
    }
    println!("Closed {}", m.point.display());
    Ok(0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn claim_entry(name: &str) -> store::Entry {
        let dir = std::env::temp_dir().join(format!("avr-claim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        store::Entry {
            id: format!("id-{name}"),
            name: name.into(),
            dir,
            cfg: Default::default(),
        }
    }

    /// A second process that does not get the lock changes nothing of the first one's, and nothing of it is removed when the second one ends.
    #[test]
    fn a_process_that_does_not_get_the_lock_leaves_the_first_ones_files_alone() {
        let e = claim_entry("second");
        let theirs = [
            (pid_file(&e), "4242\n"),
            (port_file(&e), "50123\n"),
            (point_file(&e), "Z:\n"),
            (status_file(&e), "connected\n"),
            (close_file(&e), "asked\n"),
        ];
        for (f, text) in &theirs {
            std::fs::write(f, text).unwrap();
        }
        let refused = claim::<()>(&e, |_| Err("mount.lock: in use by another process".into()));
        assert!(refused.is_err());
        drop(refused);
        for (f, text) in &theirs {
            assert_eq!(
                &std::fs::read_to_string(f).unwrap(),
                text,
                "{}",
                f.display()
            );
        }
        // the one that gets it writes its pid and, when it ends, takes its files away
        let got = claim(&e, |_| Ok(())).unwrap();
        assert_eq!(
            std::fs::read_to_string(pid_file(&e)).unwrap(),
            format!("{}\n", std::process::id())
        );
        assert!(
            !close_file(&e).exists(),
            "a request from before is not this folder's"
        );
        drop(got);
        assert!(!pid_file(&e).exists() && !port_file(&e).exists());
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn mountinfo_lists_only_our_mounts_and_decodes_spaces() {
        let text = "\
36 35 98:0 / /home/me/cloud-bear rw,nosuid shared:1 - fuse.avr avr:env-7f3a rw,user_id=1000\n\
37 35 98:1 / /home/me/My\\040Files rw shared:2 - fuse.avr avr:env-9 rw\n\
38 35 98:2 / /mnt/other rw - fuse.sshfs me@host:/ rw\n\
39 35 98:3 / /home/me/shared rw - fuse other-share rw\n\
40 35 8:1 / / rw - ext4 /dev/sda1 rw\n";
        assert_eq!(
            parse_mountinfo(text),
            vec![
                Mounted {
                    point: "/home/me/cloud-bear".into(),
                    id: "env-7f3a".into()
                },
                Mounted {
                    point: "/home/me/My Files".into(),
                    id: "env-9".into()
                },
            ]
        );
    }

    /// A place that does not exist yet is judged by where it really lands: through an alias into the shared folder it is inside it.
    #[test]
    fn a_new_place_under_an_alias_is_judged_by_where_the_alias_leads() {
        let base = std::env::temp_dir().join(format!("avr-mount-alias-{}", std::process::id()));
        let (shared, outside) = (base.join("shared"), base.join("outside"));
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&shared, base.join("alias-shared")).unwrap();
        std::os::unix::fs::symlink(&outside, base.join("alias-outside")).unwrap();
        let home = base.canonicalize().unwrap();
        let list = [shared.clone()];
        let e =
            prepare_point(Some(&base.join("alias-shared/new")), &home, "bear", &list).unwrap_err();
        assert!(e.contains("overlaps"), "{e}");
        assert!(
            !shared.join("new").exists(),
            "nothing was made inside the shared folder"
        );
        let e = prepare_point(
            Some(&base.join("alias-shared/../shared/new")),
            &home,
            "bear",
            &list,
        )
        .unwrap_err();
        assert!(e.contains("overlaps"), "{e}");
        // outside is fine, and is made where the alias leads
        let (p, made) =
            prepare_point(Some(&base.join("alias-outside/new")), &home, "bear", &list).unwrap();
        assert!(made && p == outside.canonicalize().unwrap().join("new") && p.is_dir());
        // the folder above must be there
        assert!(prepare_point(Some(&base.join("nope/new")), &home, "bear", &list).is_err());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_default_place_has_no_spaces() {
        assert_eq!(
            default_point(Path::new("/home/me"), "Dev Box #2"),
            PathBuf::from("/home/me/cloud-Dev-Box--2")
        );
        assert_eq!(
            default_point(Path::new("/h"), "   "),
            PathBuf::from("/h/cloud-machine")
        );
    }

    #[test]
    fn a_place_inside_around_or_equal_to_a_shared_folder_or_the_providers_own_folder_is_refused() {
        let base = std::env::temp_dir().join(format!("avr-mount-point-{}", std::process::id()));
        let shared = base.join("work/shared");
        std::fs::create_dir_all(&shared).unwrap();
        let shared = shared.canonicalize().unwrap();
        let home = base.canonicalize().unwrap();
        let list = [shared.clone()];
        for bad in [
            shared.clone(),
            shared.join("sub"),
            shared.parent().unwrap().to_path_buf(),
            home.clone(),
        ] {
            let e = check_point(&bad, &home, &list).unwrap_err();
            assert!(e.contains("overlaps"), "{bad:?}: {e}");
        }
        let own = crate::provider::words().own_folder;
        for name in [own.to_string(), own.to_lowercase(), own.to_uppercase()] {
            let e = check_point(&home.join(&name), &home, &[]).unwrap_err();
            assert!(e.contains(&format!("{own} folder")), "{name}: {e}");
        }
        // fine: a new or empty folder beside it
        assert!(check_point(&home.join("work/cloud-bear"), &home, &list).is_ok());
        let full = home.join("full");
        std::fs::create_dir_all(&full).unwrap();
        std::fs::write(full.join("x"), "x").unwrap();
        assert!(check_point(&full, &home, &[])
            .unwrap_err()
            .contains("not empty"));
        let _ = std::fs::remove_dir_all(base);
    }
}
