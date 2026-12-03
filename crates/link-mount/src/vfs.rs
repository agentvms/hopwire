// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The shared folder as the machine sees it, without any kernel in the way (the FUSE adapter in
//! `fuse.rs` is a thin shell over this).
//!
//! - The whole tree is listed once (and kept current by change events), so names and sizes are
//!   all there at once and `readdir`/`getattr` never touch the network.
//! - A file's content is fetched when it is opened, into a cache on this machine. A cached file
//!   opens with the computer gone. A never-fetched file fails with a clear error within the
//!   request deadline. Every wait here has a deadline; nothing can hang the mount.
//! - Writes go to the cache and are pushed to the computer a moment after the file goes still
//!   (and at once on close). If both sides changed a file, the computer's version stays at the
//!   original name and the machine's version is kept next to it under a conflict name.

use std::collections::{BTreeSet, HashMap, HashSet};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use link_core::msg::MsgStream;
use link_core::set::SessionSet;
use link_core::Registry;
use link_files::proto::{Code, Entry, Kind, Reply, Request, Version, CHANNEL, PIECE};
use tokio::sync::Notify;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VfsError {
    /// The other side (the computer when the machine mounts its folder, the cloud machine for `avr mount`) is not connected right now.
    #[error("not connected")]
    NotConnected,
    /// The other side did not answer in time.
    #[error("no answer in time")]
    TimedOut,
    #[error("{0}")]
    Remote(Code),
    #[error("local cache error: {0}")]
    Cache(String),
}

impl VfsError {
    /// errno for the kernel.
    pub fn errno(&self) -> i32 {
        match self {
            VfsError::NotConnected => 107, // ENOTCONN
            VfsError::TimedOut => 110,     // ETIMEDOUT
            VfsError::Cache(_) => 5,       // EIO
            VfsError::Remote(c) => match c {
                Code::NotFound => 2,
                Code::Exists => 17,
                Code::Denied => 13,
                Code::NotEmpty => 39,
                Code::IsDir => 21,
                Code::NotDir => 20,
                _ => 5,
            },
        }
    }
}

type Res<T> = Result<T, VfsError>;

fn cache_err(e: std::io::Error) -> VfsError {
    VfsError::Cache(e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub kind: Kind,
    pub size: u64,
    pub mtime_ns: i64,
    pub mode: u32,
}

struct Node {
    kind: Kind,
    mode: u32,
    /// Latest version known on the computer.
    remote: Version,
    /// The version our content (and any edit of it) started from; `None` = new here.
    base: Option<Version>,
    /// Cache file id holding the full content (valid only if `cached`).
    cache: Option<u64>,
    cached: bool,
    local_size: u64,
    local_mtime_ns: i64,
    dirty: bool,
    generation: u64,
    last_write: Instant,
    fetch: Arc<tokio::sync::Mutex<()>>,
    /// Held while this file is being pushed, so two pushes never send the same generation.
    push: Arc<tokio::sync::Mutex<()>>,
}

impl Node {
    fn new(kind: Kind, mode: u32, remote: Version) -> Node {
        Node {
            kind,
            mode,
            remote,
            base: Some(remote),
            cache: None,
            cached: false,
            local_size: remote.size,
            local_mtime_ns: remote.mtime_ns,
            dirty: false,
            generation: 0,
            last_write: Instant::now(),
            fetch: Arc::default(),
            push: Arc::default(),
        }
    }

    fn attr(&self) -> Attr {
        let (size, mtime_ns) = if self.dirty || self.cached && self.base.is_none() {
            (self.local_size, self.local_mtime_ns)
        } else {
            (self.remote.size, self.remote.mtime_ns)
        };
        Attr {
            kind: self.kind,
            size: if self.kind == Kind::Dir { 0 } else { size },
            mtime_ns,
            mode: self.mode,
        }
    }
}

#[derive(Default)]
struct State {
    nodes: HashMap<String, Node>,
    children: HashMap<String, BTreeSet<String>>,
    /// Files that left the view (deleted or renamed away), with the computer-side version they had. The computer's
    /// watcher reports our own changes back a little later; a report taken before the delete can arrive after it and
    /// would bring the file back until the "gone" report follows. A report of exactly the version we removed is stale.
    tombs: HashMap<String, (Version, Instant)>,
}

/// How long a removed file remembers its last version. Longer than any report is in flight.
const TOMB_TTL: Duration = Duration::from_secs(60);

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

impl State {
    fn insert(&mut self, path: &str, node: Node) {
        let (dir, name) = split(path);
        // ancestors must exist as directories
        let mut acc = String::new();
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            let parent = acc.clone();
            acc = join(&acc, part);
            if !self.nodes.contains_key(&acc) {
                self.nodes
                    .insert(acc.clone(), Node::new(Kind::Dir, 0o755, Version::default()));
                self.children
                    .entry(parent)
                    .or_default()
                    .insert(part.to_string());
            }
        }
        self.children
            .entry(dir.to_string())
            .or_default()
            .insert(name.to_string());
        self.nodes.insert(path.to_string(), node);
    }

    /// Remove one path. `bury` is true only for a delete or rename made here: then the file leaves a tombstone.
    fn remove_one_as(&mut self, path: &str, bury: bool) -> Option<Node> {
        let (dir, name) = split(path);
        if let Some(c) = self.children.get_mut(dir) {
            c.remove(name);
        }
        self.children.remove(path);
        let node = self.nodes.remove(path);
        if let Some(n) = node.as_ref().filter(|_| bury) {
            if n.kind == Kind::File && n.remote != Version::default() {
                self.tombs
                    .insert(path.to_string(), (n.remote, Instant::now()));
            }
        }
        node
    }

    /// Remove a path and everything below it. Returns the nodes removed. Leaves no tombstones: the computer, not
    /// we, removed it (or it is being replaced).
    fn remove_tree(&mut self, path: &str) -> Vec<Node> {
        self.remove_tree_as(path, false)
    }

    /// Like `remove_tree`, for a delete or rename made here: the files are remembered until the computer confirms
    /// with "gone" (or the lifetime runs out). Expired tombstones are dropped once per batch, not per file.
    fn remove_tree_local(&mut self, path: &str) -> Vec<Node> {
        self.tombs.retain(|_, (_, at)| at.elapsed() < TOMB_TTL);
        self.remove_tree_as(path, true)
    }

    fn remove_tree_as(&mut self, path: &str, bury: bool) -> Vec<Node> {
        let mut out = Vec::new();
        let prefix = format!("{path}/");
        let below: Vec<String> = self
            .nodes
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in below {
            out.extend(self.remove_one_as(&k, bury));
        }
        out.extend(self.remove_one_as(path, bury));
        out
    }

    fn apply(&mut self, e: &Entry, cache_dir: &Path) {
        match self.nodes.get_mut(&e.path) {
            None => {
                let stale = self.tombs.get(&e.path).is_some_and(|(v, at)| {
                    e.kind == Kind::File && *v == e.version && at.elapsed() < TOMB_TTL
                });
                if !stale {
                    self.tombs.remove(&e.path);
                    self.insert(&e.path, Node::new(e.kind, e.mode, e.version));
                }
            }
            Some(n) if n.kind != e.kind => {
                if !n.dirty {
                    for old in self.remove_tree(&e.path) {
                        drop_cache(cache_dir, &old);
                    }
                    self.insert(&e.path, Node::new(e.kind, e.mode, e.version));
                }
            }
            Some(n) => {
                n.mode = e.mode;
                if n.remote != e.version {
                    n.remote = e.version;
                    if !n.dirty {
                        // not edited here: follow the computer and refetch on next open
                        n.base = Some(e.version);
                        n.cached = false;
                        n.local_size = e.version.size;
                        n.local_mtime_ns = e.version.mtime_ns;
                    }
                }
            }
        }
    }
}

/// Read from `offset` of an open file (the file's own position is not what is read from).
fn read_at(f: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    return f.read_at(buf, offset);
    #[cfg(windows)]
    return f.seek_read(buf, offset);
}

/// Write all of `data` at `offset` of an open file.
#[cfg(unix)]
fn write_all_at(f: &std::fs::File, data: &[u8], offset: u64) -> std::io::Result<()> {
    f.write_all_at(data, offset)
}

/// Write all of `data` at `offset` of an open file.
#[cfg(windows)]
fn write_all_at(f: &std::fs::File, mut data: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !data.is_empty() {
        match f.seek_write(data, offset) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                data = &data[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn journal_file(cache_dir: &Path) -> PathBuf {
    cache_dir.join("unsent.list")
}

fn escape(p: &str) -> String {
    p.replace('%', "%25")
        .replace('\n', "%0A")
        .replace('\t', "%09")
}

fn unescape(p: &str) -> String {
    p.replace("%09", "\t")
        .replace("%0A", "\n")
        .replace("%25", "%")
}

/// A view that ended without sending some edits left a list of them (see `Vfs::journal`). Then the whole old cache is
/// renamed to a new folder `<cache dir>.unsent-<time>[-n]` (never one that exists), before anything else touches it, so no
/// later error can delete those edits; if the rename fails this fails, and the cache stays where it is. Afterwards, as far as
/// it goes, the files are also given their own paths under `files/` there (the list stays beside them). `Ok(None)` when
/// there was no list: nothing to save.
fn recover_unsent(cache_dir: &Path) -> std::io::Result<Option<(PathBuf, usize)>> {
    let text = match std::fs::read_to_string(journal_file(cache_dir)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // a list that cannot be read still means there may be edits: keep it all
        Err(_) => String::new(),
    };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // `create_dir` fails on an existing path, so an earlier recovery is never written into or replaced; the empty folder it
    // makes is what the cache is then renamed onto.
    let mut reserved = None;
    for n in 0..1000 {
        let mut name = cache_dir.as_os_str().to_os_string();
        name.push(if n == 0 {
            format!(".unsent-{secs}")
        } else {
            format!(".unsent-{secs}-{n}")
        });
        let dir = PathBuf::from(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                reserved = Some(dir);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let aside =
        reserved.ok_or_else(|| std::io::Error::other("no free folder to save unsent edits in"))?;
    if let Err(e) = std::fs::rename(cache_dir, &aside) {
        let _ = std::fs::remove_dir(&aside);
        return Err(e);
    }
    let mut saved = 0;
    for line in text.lines() {
        let Some((id, path)) = line.split_once('\t') else {
            continue;
        };
        let src = aside.join(id);
        if !src.is_file() {
            continue;
        }
        saved += 1;
        // only the normal parts of the path: nothing here can climb out of the folder it is put in
        let rel: PathBuf = Path::new(&unescape(path))
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(p) => Some(p.to_os_string()),
                _ => None,
            })
            .collect();
        let dest = aside.join("files").join(rel);
        if dest.exists() {
            continue;
        }
        // best effort: on any error the file stays where it is, under its number, with the list
        if let Some(dir) = dest.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                continue;
            }
        }
        let _ = std::fs::rename(&src, &dest);
    }
    Ok(Some((aside, saved)))
}

fn drop_cache(dir: &Path, n: &Node) {
    if let Some(id) = n.cache {
        let _ = std::fs::remove_file(dir.join(id.to_string()));
    }
}

pub struct Config {
    pub cache_dir: PathBuf,
    /// Deadline for any request to the computer (and between pieces of a download).
    pub deadline: Duration,
    /// A written file is pushed after it has been still for this long.
    pub quiet: Duration,
    /// Wait this long before retrying a failed push.
    pub retry: Duration,
    /// The channel the other side serves its folder on.
    pub channel: &'static str,
    /// List the whole tree again this often, as a safety net for a side that cannot watch its folder (`None`: only
    /// on a new connection and when the other side says so).
    pub poll: Option<Duration>,
}

impl Config {
    pub fn new(cache_dir: PathBuf) -> Config {
        Config {
            cache_dir,
            deadline: Duration::from_secs(8),
            quiet: Duration::from_millis(500),
            retry: Duration::from_secs(5),
            channel: CHANNEL,
            poll: None,
        }
    }
}

struct Inner {
    cfg: Config,
    remote: SessionSet,
    state: Mutex<State>,
    next_id: AtomicU64,
    /// Something to push, or a new connection to push over.
    wake: Notify,
    /// A session appeared.
    session: Notify,
    /// True once the whole tree has been listed at least once (so a first `ls` after mounting shows the folder).
    listed: tokio::sync::watch::Sender<bool>,
    /// Unsent edits found in the cache of a view that ended without sending them: where they were put and how many.
    recovered: Option<(PathBuf, usize)>,
}

#[derive(Clone)]
pub struct Vfs {
    i: Arc<Inner>,
}

impl Vfs {
    /// Create the view and start its background work (needs a tokio runtime). Hook it to the
    /// server's registry so each new connection triggers a fresh listing.
    pub fn start(cfg: Config, remote: SessionSet, registry: &Registry) -> std::io::Result<Vfs> {
        // Edits a view that died never sent are not thrown away with its cache: they are moved aside, whole.
        // If they cannot all be moved, `start` fails here and the old cache stays as it is.
        let recovered = recover_unsent(&cfg.cache_dir)?;
        let _ = std::fs::remove_dir_all(&cfg.cache_dir);
        std::fs::create_dir_all(&cfg.cache_dir)?;
        let i = Arc::new(Inner {
            cfg,
            remote,
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            wake: Notify::new(),
            session: Notify::new(),
            listed: tokio::sync::watch::channel(false).0,
            recovered,
        });
        let hook = i.clone();
        registry.on_session(move |_| {
            hook.session.notify_one();
            hook.wake.notify_one();
        });
        // A session that came up before the hook above was in place would otherwise go unnoticed.
        i.session.notify_one();
        let v = Vfs { i };
        let (a, b) = (v.clone(), v.clone());
        tokio::spawn(async move { a.maintain().await });
        tokio::spawn(async move { b.flusher().await });
        Ok(v)
    }

    // ---- talking to the computer ----

    async fn call(&self, req: &Request) -> Res<MsgStream> {
        let d = self.i.cfg.deadline;
        let work = async {
            let s = self
                .i
                .remote
                .open(self.i.cfg.channel, false)
                .await
                .map_err(|_| VfsError::NotConnected)?;
            let m = MsgStream::new(s);
            m.send(&req.encode())
                .await
                .map_err(|_| VfsError::NotConnected)?;
            Ok(m)
        };
        tokio::time::timeout(d, work)
            .await
            .map_err(|_| VfsError::TimedOut)?
    }

    async fn next(&self, m: &mut MsgStream, until: Instant) -> Res<Reply> {
        let left = until.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, m.recv()).await {
            Err(_) => Err(VfsError::TimedOut),
            Ok(None) => Err(VfsError::NotConnected),
            Ok(Some(b)) => Reply::decode(&b).ok_or(VfsError::Remote(Code::BadRequest)),
        }
    }

    async fn simple(&self, req: Request) -> Res<()> {
        let mut m = self.call(&req).await?;
        let r = self
            .next(&mut m, Instant::now() + self.i.cfg.deadline)
            .await;
        m.close().await;
        match r? {
            Reply::Ok => Ok(()),
            Reply::Err(c) => Err(VfsError::Remote(c)),
            _ => Err(VfsError::Remote(Code::BadRequest)),
        }
    }

    // ---- keeping the view current ----

    /// For ever: whenever a computer is connected, list its tree and follow its changes.
    async fn maintain(&self) {
        loop {
            if self.i.remote.is_empty() {
                self.i.session.notified().await;
                continue;
            }
            if self.sync_once().await.is_err() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }

    async fn sync_once(&self) -> Res<()> {
        // Subscribe first, list second: nothing that changes in between is missed.
        let mut sub = self.call(&Request::Subscribe).await?;
        let mut tree = self.call(&Request::Tree).await?;
        let until = Instant::now() + Duration::from_secs(120);
        let mut all: Vec<Entry> = Vec::new();
        loop {
            // a big tree may take a while, but each batch must keep coming
            let step = Instant::now() + self.i.cfg.deadline;
            match self.next(&mut tree, step.min(until)).await? {
                Reply::Batch(b) => all.extend(b),
                Reply::End => break,
                Reply::Err(c) => return Err(VfsError::Remote(c)),
                _ => return Err(VfsError::Remote(Code::BadRequest)),
            }
        }
        tree.close().await;
        self.apply_tree(all);
        self.i.listed.send_replace(true);
        // Follow changes until this connection ends (or, with `poll`, until it is time to list again).
        let again = self.i.cfg.poll.map(|p| Instant::now() + p);
        loop {
            let next = match again {
                Some(at) => match tokio::time::timeout_at(at.into(), sub.recv()).await {
                    Ok(b) => b,
                    Err(_) => break,
                },
                None => sub.recv().await,
            };
            let Some(b) = next else { break };
            match Reply::decode(&b) {
                Some(Reply::Changed(e)) => {
                    self.i
                        .state
                        .lock()
                        .unwrap()
                        .apply(&e, &self.i.cfg.cache_dir);
                }
                Some(Reply::Gone(p)) => self.gone(&p),
                _ => break,
            }
        }
        Ok(())
    }

    fn apply_tree(&self, entries: Vec<Entry>) {
        let mut st = self.i.state.lock().unwrap();
        let seen: HashSet<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        st.tombs.clear(); // a fresh full listing is the truth, not a late report
        for e in &entries {
            st.apply(e, &self.i.cfg.cache_dir);
        }
        let stale: Vec<String> = st
            .nodes
            .iter()
            .filter(|(p, n)| !seen.contains(p.as_str()) && !n.dirty && n.base.is_some())
            .map(|(p, _)| p.clone())
            .collect();
        for p in stale {
            if st.nodes.contains_key(&p) {
                for n in st.remove_tree(&p) {
                    drop_cache(&self.i.cfg.cache_dir, &n);
                }
            }
        }
    }

    fn gone(&self, path: &str) {
        let mut st = self.i.state.lock().unwrap();
        // an edit made here survives a delete there: it is pushed again as a new file
        if st.nodes.get(path).is_some_and(|n| n.dirty) {
            if let Some(n) = st.nodes.get_mut(path) {
                n.base = None;
            }
            return;
        }
        for n in st.remove_tree(path) {
            drop_cache(&self.i.cfg.cache_dir, &n);
        }
        // the computer confirmed the disappearance: anything reported after this is a real return, not a late report
        let prefix = format!("{path}/");
        st.tombs.retain(|k, _| k != path && !k.starts_with(&prefix));
    }

    // ---- reading the view ----

    pub fn getattr(&self, path: &str) -> Option<Attr> {
        if path.is_empty() {
            return Some(Attr {
                kind: Kind::Dir,
                size: 0,
                mtime_ns: 0,
                mode: 0o755,
            });
        }
        self.i.state.lock().unwrap().nodes.get(path).map(Node::attr)
    }

    pub fn readdir(&self, path: &str) -> Option<Vec<(String, Attr)>> {
        let st = self.i.state.lock().unwrap();
        if !path.is_empty() && st.nodes.get(path).map(|n| n.kind) != Some(Kind::Dir) {
            return None;
        }
        Some(
            st.children
                .get(path)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|n| {
                            st.nodes
                                .get(&join(path, n))
                                .map(|node| (n.clone(), node.attr()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        )
    }

    /// Where the unsent edits of an earlier view that ended unexpectedly were saved, and how many (`None`: there were none).
    pub fn recovered(&self) -> Option<(PathBuf, usize)> {
        self.i.recovered.clone()
    }

    /// Give up the edits that were never sent (the person said so). How many were dropped.
    pub fn discard_unsent(&self) -> usize {
        let mut n = 0;
        for node in self.i.state.lock().unwrap().nodes.values_mut() {
            if node.dirty {
                node.dirty = false;
                n += 1;
            }
        }
        self.journal();
        n
    }

    /// Keep a list of the files with unsent edits next to the cache, so a view that dies (killed, crashed) leaves them findable.
    /// Rewritten only when the list changes; removed when it is empty.
    fn journal(&self) {
        let _ = self.try_journal();
    }

    /// `journal`, saying whether the list on disk now matches the nodes. A caller that is about to delete a cache file the
    /// old list names must see this succeed first.
    fn try_journal(&self) -> std::io::Result<()> {
        let list: Vec<(u64, String)> = {
            let st = self.i.state.lock().unwrap();
            st.nodes
                .iter()
                .filter(|(_, n)| n.dirty)
                .filter_map(|(p, n)| n.cache.map(|id| (id, p.clone())))
                .collect()
        };
        let file = journal_file(&self.i.cfg.cache_dir);
        if list.is_empty() {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let text: String = list
            .iter()
            .map(|(id, p)| format!("{id}\t{}\n", escape(p)))
            .collect();
        let tmp = file.with_extension("new");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &file)
    }

    /// Wait until the tree has been listed once; false when it took longer than `within` (the other side is away).
    pub async fn wait_listed(&self, within: Duration) -> bool {
        let mut rx = self.i.listed.subscribe();
        tokio::time::timeout(within, rx.wait_for(|l| *l))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// Push every file with unsent changes, for at most `within`. How many are still unsent (0: everything is there).
    pub async fn flush_all(&self, within: Duration) -> usize {
        let _ = tokio::time::timeout(within, async {
            for p in self.dirty_paths() {
                let _ = self.flush(&p).await;
            }
        })
        .await;
        self.dirty_paths().len()
    }

    pub fn dirty_paths(&self) -> Vec<String> {
        let st = self.i.state.lock().unwrap();
        st.nodes
            .iter()
            .filter(|(_, n)| n.dirty)
            .map(|(p, _)| p.clone())
            .collect()
    }

    // ---- content ----

    fn cache_path(&self, id: u64) -> PathBuf {
        self.i.cfg.cache_dir.join(id.to_string())
    }

    /// Make sure the file's content is in the cache (fetching it if needed) and return the cache file.
    pub async fn open(&self, path: &str) -> Res<PathBuf> {
        for _ in 0..3 {
            let (lock, snapshot) = {
                let st = self.i.state.lock().unwrap();
                let n = st.nodes.get(path).ok_or(VfsError::Remote(Code::NotFound))?;
                if n.kind == Kind::Dir {
                    return Err(VfsError::Remote(Code::IsDir));
                }
                if n.cached {
                    return Ok(self.cache_path(n.cache.unwrap()));
                }
                (n.fetch.clone(), n.remote)
            };
            let _g = lock.lock().await;
            {
                let st = self.i.state.lock().unwrap();
                if let Some(n) = st.nodes.get(path) {
                    if n.cached {
                        return Ok(self.cache_path(n.cache.unwrap()));
                    }
                }
            }
            let id = self.i.next_id.fetch_add(1, Ordering::Relaxed);
            let target = self.cache_path(id);
            if let Err(e) = self.download(path, &target).await {
                let _ = std::fs::remove_file(&target);
                return Err(e);
            }
            let mut st = self.i.state.lock().unwrap();
            match st.nodes.get_mut(path) {
                Some(n) if n.remote == snapshot && !n.dirty => {
                    if let Some(old) = n.cache.replace(id) {
                        let _ = std::fs::remove_file(self.cache_path(old));
                    }
                    n.cached = true;
                    n.base = Some(snapshot);
                    n.local_size = snapshot.size;
                    n.local_mtime_ns = snapshot.mtime_ns;
                    return Ok(target);
                }
                Some(_) => {
                    // changed while we fetched: fetch again
                    let _ = std::fs::remove_file(&target);
                }
                None => {
                    let _ = std::fs::remove_file(&target);
                    return Err(VfsError::Remote(Code::NotFound));
                }
            }
        }
        Err(VfsError::TimedOut)
    }

    async fn download(&self, path: &str, target: &Path) -> Res<()> {
        let start = Instant::now() + self.i.cfg.deadline;
        let mut m = self
            .call(&Request::Read {
                path: path.to_string(),
                offset: 0,
                len: u64::MAX,
            })
            .await?;
        let mut f = tokio::fs::File::create(target).await.map_err(cache_err)?;
        let mut deadline = start;
        let result = async {
            loop {
                match self.next(&mut m, deadline).await? {
                    Reply::Data(d) => {
                        tokio::io::AsyncWriteExt::write_all(&mut f, &d)
                            .await
                            .map_err(cache_err)?;
                        deadline = Instant::now() + self.i.cfg.deadline; // progress resets the clock
                    }
                    Reply::End => {
                        // tokio queues file writes; without this the last one may still be pending when a reader opens the file
                        tokio::io::AsyncWriteExt::flush(&mut f)
                            .await
                            .map_err(cache_err)?;
                        return Ok(());
                    }
                    Reply::Err(c) => return Err(VfsError::Remote(c)),
                    _ => return Err(VfsError::Remote(Code::BadRequest)),
                }
            }
        }
        .await;
        m.close().await;
        result
    }

    pub async fn read(&self, path: &str, offset: u64, size: usize) -> Res<Vec<u8>> {
        let p = self.open(path).await?;
        tokio::task::spawn_blocking(move || {
            let f = std::fs::File::open(p).map_err(cache_err)?;
            let mut buf = vec![0u8; size];
            let mut got = 0;
            while got < size {
                let n = read_at(&f, &mut buf[got..], offset + got as u64).map_err(cache_err)?;
                if n == 0 {
                    break;
                }
                got += n;
            }
            buf.truncate(got);
            Ok(buf)
        })
        .await
        .map_err(|e| VfsError::Cache(e.to_string()))?
    }

    // ---- changing things ----

    fn mark_dirty(n: &mut Node, size: u64) {
        n.dirty = true;
        n.generation += 1;
        n.last_write = Instant::now();
        n.local_size = size;
        n.local_mtime_ns = now_ns();
    }

    /// Mark a file as changed here; true when it was not changed before (the list of unsent files grew).
    fn mark(&self, path: &str, size: u64) -> bool {
        match self.i.state.lock().unwrap().nodes.get_mut(path) {
            Some(n) => {
                let newly = !n.dirty;
                Self::mark_dirty(n, size);
                newly
            }
            None => false,
        }
    }

    pub async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Res<usize> {
        let p = self.open(path).await?;
        let (d, o) = (data.to_vec(), offset);
        let size = tokio::task::spawn_blocking(move || {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .map_err(cache_err)?;
            write_all_at(&f, &d, o).map_err(cache_err)?;
            Ok::<u64, VfsError>(f.metadata().map_err(cache_err)?.len())
        })
        .await
        .map_err(|e| VfsError::Cache(e.to_string()))??;
        let newly = self.mark(path, size);
        if newly {
            self.journal();
        }
        self.i.wake.notify_one();
        Ok(data.len())
    }

    pub async fn truncate(&self, path: &str, size: u64) -> Res<()> {
        let p = if size == 0 {
            self.make_empty_cache(path)?
        } else {
            self.open(path).await?
        };
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(p)
            .map_err(cache_err)?;
        f.set_len(size).map_err(cache_err)?;
        if self.mark(path, size) {
            self.journal();
        }
        self.i.wake.notify_one();
        Ok(())
    }

    /// Put a whole file, already received into `staged`, at `path`: the old content of a file stays whole until the new one
    /// replaces it in one step. The new content is first made into a cache file of its own (renamed from `staged` when they are on the
    /// same filesystem, else copied); only when that is complete does the file point at it, under the view's lock. A failure at
    /// any point before that (no room, a read error, the process ending) leaves the old cache file, and so what the flusher
    /// sends, as it was; a file made this way appears whole or not at all. `mode` is for a file that is new here.
    pub async fn install(&self, path: &str, staged: &Path, mode: u32) -> Res<()> {
        {
            let st = self.i.state.lock().unwrap();
            let (dir, _) = split(path);
            if !dir.is_empty() && st.nodes.get(dir).map(|n| n.kind) != Some(Kind::Dir) {
                return Err(VfsError::Remote(Code::NotFound));
            }
            match st.nodes.get(path).map(|n| n.kind) {
                Some(Kind::Dir) => return Err(VfsError::Remote(Code::IsDir)),
                Some(Kind::File) | None => {}
            }
        }
        let id = self.i.next_id.fetch_add(1, Ordering::Relaxed);
        let target = self.cache_path(id);
        let (from, to) = (staged.to_path_buf(), target.clone());
        let made = tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            if from.file_name().is_some_and(|n| n == tests::BREAKS_OFF) {
                // a copy that broke off half way: some bytes are in the new file, the rest never come
                std::fs::write(&to, b"partial")?;
                return Err(std::io::Error::other("injected: the copy broke off"));
            }
            if std::fs::rename(&from, &to).is_ok() {
                return std::fs::metadata(&to).map(|m| m.len());
            }
            std::fs::copy(&from, &to)
        })
        .await
        .map_err(|e| VfsError::Cache(e.to_string()))?;
        let size = match made {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_file(&target);
                return Err(cache_err(e));
            }
        };
        let old = {
            let mut st = self.i.state.lock().unwrap();
            let (dir, _) = split(path);
            let parent_ok = dir.is_empty() || st.nodes.get(dir).map(|n| n.kind) == Some(Kind::Dir);
            match st.nodes.get_mut(path) {
                _ if !parent_ok => {
                    drop(st);
                    let _ = std::fs::remove_file(&target);
                    return Err(VfsError::Remote(Code::NotFound));
                }
                Some(n) if n.kind == Kind::Dir => {
                    drop(st);
                    let _ = std::fs::remove_file(&target);
                    return Err(VfsError::Remote(Code::IsDir));
                }
                Some(n) => {
                    // the swap: the file's content is now the new file, in one step under the lock
                    let old = n.cache.replace(id);
                    n.cached = true;
                    Self::mark_dirty(n, size);
                    old
                }
                None => {
                    let mut n = Node::new(Kind::File, mode & 0o777, Version::default());
                    n.base = None;
                    n.cache = Some(id);
                    n.cached = true;
                    Self::mark_dirty(&mut n, size);
                    st.insert(path, n);
                    None
                }
            }
        };
        // the list of unsent files names the cache file by number: the old file goes only once the list is rewritten. When
        // it cannot be, the old file stays, so the list on disk still names a file that holds the path's earlier content.
        if self.try_journal().is_ok() {
            if let Some(old) = old {
                let _ = std::fs::remove_file(self.cache_path(old));
            }
        }
        self.i.wake.notify_one();
        Ok(())
    }

    fn make_empty_cache(&self, path: &str) -> Res<PathBuf> {
        let mut st = self.i.state.lock().unwrap();
        let n = st
            .nodes
            .get_mut(path)
            .ok_or(VfsError::Remote(Code::NotFound))?;
        if let (true, Some(id)) = (n.cached, n.cache) {
            return Ok(self.cache_path(id));
        }
        let id = self.i.next_id.fetch_add(1, Ordering::Relaxed);
        let p = self.cache_path(id);
        std::fs::File::create(&p).map_err(cache_err)?;
        n.cache = Some(id);
        n.cached = true;
        Ok(p)
    }

    /// Create an empty file here; it reaches the computer shortly.
    pub fn create(&self, path: &str, mode: u32) -> Res<()> {
        {
            let st = self.i.state.lock().unwrap();
            let (dir, _) = split(path);
            if !dir.is_empty() && st.nodes.get(dir).map(|n| n.kind) != Some(Kind::Dir) {
                return Err(VfsError::Remote(Code::NotFound));
            }
            if st.nodes.contains_key(path) {
                return Err(VfsError::Remote(Code::Exists));
            }
        }
        let id = self.i.next_id.fetch_add(1, Ordering::Relaxed);
        std::fs::File::create(self.cache_path(id)).map_err(cache_err)?;
        let mut n = Node::new(Kind::File, mode & 0o777, Version::default());
        n.base = None;
        n.cache = Some(id);
        n.cached = true;
        Self::mark_dirty(&mut n, 0);
        self.i.state.lock().unwrap().insert(path, n);
        self.journal();
        self.i.wake.notify_one();
        Ok(())
    }

    pub async fn mkdir(&self, path: &str) -> Res<()> {
        self.simple(Request::Mkdir {
            path: path.to_string(),
        })
        .await?;
        let mut st = self.i.state.lock().unwrap();
        if !st.nodes.contains_key(path) {
            st.insert(path, Node::new(Kind::Dir, 0o755, Version::default()));
        }
        Ok(())
    }

    /// Delete a file or an empty directory (on the computer too).
    pub async fn remove(&self, path: &str) -> Res<()> {
        let never_pushed = self
            .i
            .state
            .lock()
            .unwrap()
            .nodes
            .get(path)
            .is_some_and(|n| n.base.is_none() && n.kind == Kind::File);
        if !never_pushed {
            self.simple(Request::Remove {
                path: path.to_string(),
            })
            .await?;
        }
        {
            let mut st = self.i.state.lock().unwrap();
            for n in st.remove_tree_local(path) {
                drop_cache(&self.i.cfg.cache_dir, &n);
            }
        }
        self.journal();
        Ok(())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Res<()> {
        // a file made here and not pushed yet has to exist there before it can move
        self.flush(from).await.ok();
        self.simple(Request::Rename {
            from: from.to_string(),
            to: to.to_string(),
        })
        .await?;
        let mut st = self.i.state.lock().unwrap();
        let prefix = format!("{from}/");
        let moving: Vec<String> = st
            .nodes
            .keys()
            .filter(|k| *k == from || k.starts_with(&prefix))
            .cloned()
            .collect();
        for n in st.remove_tree(to) {
            drop_cache(&self.i.cfg.cache_dir, &n);
        }
        st.tombs.retain(|_, (_, at)| at.elapsed() < TOMB_TTL);
        let mut taken: Vec<(String, Node)> = Vec::new();
        for k in moving {
            if let Some(n) = st.remove_one_as(&k, true) {
                taken.push((format!("{to}{}", &k[from.len()..]), n));
            }
        }
        taken.sort_by_key(|(p, _)| p.len());
        for (p, n) in taken {
            st.insert(&p, n);
        }
        drop(st);
        self.journal();
        Ok(())
    }

    // ---- pushing writes to the computer ----

    /// Push one file now if it has unsent changes. Failure leaves it dirty for a later retry.
    pub async fn flush(&self, path: &str) -> Res<()> {
        let r = self.flush_one(path).await;
        self.journal();
        r
    }

    async fn flush_one(&self, path: &str) -> Res<()> {
        let push = {
            let st = self.i.state.lock().unwrap();
            match st.nodes.get(path) {
                Some(n) if n.dirty => n.push.clone(),
                _ => return Ok(()),
            }
        };
        let _guard = push.lock().await;
        let (generation, base, mode, cache) = {
            let st = self.i.state.lock().unwrap();
            let Some(n) = st.nodes.get(path) else {
                return Ok(());
            };
            if !n.dirty {
                return Ok(());
            }
            (n.generation, n.base, n.mode, n.cache)
        };
        let Some(id) = cache else { return Ok(()) };
        let mut m = self
            .call(&Request::Put {
                path: path.to_string(),
                base,
                mode,
            })
            .await?;
        let sent = async {
            let mut f = tokio::fs::File::open(self.cache_path(id))
                .await
                .map_err(cache_err)?;
            let mut buf = vec![0u8; PIECE];
            loop {
                let n = tokio::io::AsyncReadExt::read(&mut f, &mut buf)
                    .await
                    .map_err(cache_err)?;
                if n == 0 {
                    break;
                }
                let d = Reply::Data(buf[..n].to_vec()).encode();
                tokio::time::timeout(self.i.cfg.deadline, m.send(&d))
                    .await
                    .map_err(|_| VfsError::TimedOut)?
                    .map_err(|_| VfsError::NotConnected)?;
            }
            m.send(&Reply::End.encode())
                .await
                .map_err(|_| VfsError::NotConnected)?;
            self.next(&mut m, Instant::now() + self.i.cfg.deadline)
                .await
        }
        .await;
        m.close().await;
        match sent? {
            Reply::Put {
                entry,
                conflict: None,
            } => {
                let mut st = self.i.state.lock().unwrap();
                if let Some(n) = st.nodes.get_mut(path) {
                    n.remote = entry.version;
                    n.base = Some(entry.version);
                    if n.generation == generation {
                        n.dirty = false;
                        n.local_size = entry.version.size;
                        n.local_mtime_ns = entry.version.mtime_ns;
                    } // else: edited again while pushing; stays dirty on the new base
                }
                Ok(())
            }
            Reply::Put {
                entry,
                conflict: Some(copy),
            } => {
                // Both sides changed it. The computer's file stays at `path`; our version is now
                // at `copy` on the computer. Show it here too, and let `path` follow the computer.
                let mut st = self.i.state.lock().unwrap();
                let mut kept = Node::new(Kind::File, entry.mode, entry.version);
                kept.cache = st.nodes.get(path).and_then(|n| n.cache);
                kept.cached = kept.cache.is_some();
                st.insert(&copy, kept);
                if let Some(n) = st.nodes.get_mut(path) {
                    if n.generation == generation {
                        n.cache = None; // its cache file now belongs to the conflict copy
                        n.cached = false;
                        n.dirty = false;
                        n.base = Some(n.remote);
                        n.local_size = n.remote.size;
                        n.local_mtime_ns = n.remote.mtime_ns;
                    }
                }
                Ok(())
            }
            Reply::Err(c) => Err(VfsError::Remote(c)),
            _ => Err(VfsError::Remote(Code::BadRequest)),
        }
    }

    async fn flusher(&self) {
        loop {
            self.i.wake.notified().await;
            let mut retry = false;
            loop {
                tokio::time::sleep(self.i.cfg.quiet).await;
                let (ready, hot): (Vec<String>, bool) = {
                    let st = self.i.state.lock().unwrap();
                    let dirty: Vec<(&String, &Node)> =
                        st.nodes.iter().filter(|(_, n)| n.dirty).collect();
                    let hot = dirty
                        .iter()
                        .any(|(_, n)| n.last_write.elapsed() < self.i.cfg.quiet);
                    (
                        dirty
                            .iter()
                            .filter(|(_, n)| n.last_write.elapsed() >= self.i.cfg.quiet)
                            .map(|(p, _)| (*p).clone())
                            .collect(),
                        hot,
                    )
                };
                for p in ready {
                    if self.flush(&p).await.is_err() {
                        retry = true;
                    }
                }
                if !hot {
                    break;
                }
            }
            if retry {
                tokio::select! {
                    _ = tokio::time::sleep(self.i.cfg.retry) => {}
                    _ = self.i.session.notified() => {}
                }
                self.i.wake.notify_one();
            }
        }
    }
}

fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An upload with this file name makes `Vfs::install` break off half way through making the new cache file.
    pub(super) const BREAKS_OFF: &str = "breaks-off";

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("link-vfs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A view with no connection, holding one file "a.txt" whose content is cached and unchanged.
    fn view_with_file(dir: &Path, content: &str) -> Vfs {
        let vfs = Vfs::start(
            Config::new(dir.join("cache")),
            SessionSet::default(),
            &Registry::new(),
        )
        .unwrap();
        let id = vfs.i.next_id.fetch_add(1, Ordering::Relaxed);
        std::fs::write(vfs.cache_path(id), content).unwrap();
        let mut n = Node::new(
            Kind::File,
            0o644,
            Version {
                size: content.len() as u64,
                mtime_ns: 5,
            },
        );
        n.cache = Some(id);
        n.cached = true;
        vfs.i.state.lock().unwrap().insert("a.txt", n);
        vfs
    }

    fn cached_content(vfs: &Vfs, path: &str) -> String {
        let id = vfs.i.state.lock().unwrap().nodes[path].cache.unwrap();
        std::fs::read_to_string(vfs.cache_path(id)).unwrap()
    }

    /// The new content of a file is made whole before the file points at it: when making it fails (an error, or the process
    /// ending half way) the cached file keeps its old content and is not marked as changed, so nothing partial can be sent.
    #[tokio::test]
    async fn an_install_that_fails_half_way_leaves_the_cached_file_whole() {
        let dir = tmp_dir("install-fail");
        let vfs = view_with_file(&dir, "the complete original");
        let staged = dir.join(BREAKS_OFF);
        std::fs::write(&staged, "the new content").unwrap();

        let r = vfs.install("a.txt", &staged, 0o644).await;
        assert!(matches!(r, Err(VfsError::Cache(_))), "{r:?}");
        assert_eq!(cached_content(&vfs, "a.txt"), "the complete original");
        assert!(vfs.dirty_paths().is_empty(), "nothing to send");
        assert!(staged.exists(), "the upload is still there to retry");
        // and nothing was left behind in the cache but the one file (and the list, if any)
        let left: Vec<_> = std::fs::read_dir(dir.join("cache"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");

        // a new file that fails to install does not appear
        let r = vfs.install("b.txt", &staged, 0o644).await;
        assert!(r.is_err());
        assert!(vfs.getattr("b.txt").is_none());

        // the same call with an upload that arrived whole replaces the content in one step; the file is then to be sent
        let staged = dir.join("whole");
        std::fs::write(&staged, "the new content").unwrap();
        vfs.install("a.txt", &staged, 0o644).await.unwrap();
        assert_eq!(cached_content(&vfs, "a.txt"), "the new content");
        assert_eq!(vfs.dirty_paths(), vec!["a.txt".to_string()]);
        assert_eq!(vfs.getattr("a.txt").unwrap().size, 15);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file already waiting to be sent, replaced again: the list of unsent files follows the new cache file.
    #[tokio::test]
    async fn installing_over_an_unsent_file_keeps_the_list_of_unsent_files_right() {
        let dir = tmp_dir("install-journal");
        let vfs = view_with_file(&dir, "one");
        for (i, text) in ["two", "three"].iter().enumerate() {
            let staged = dir.join(format!("staged-{i}"));
            std::fs::write(&staged, text).unwrap();
            vfs.install("a.txt", &staged, 0o644).await.unwrap();
            let list = std::fs::read_to_string(journal_file(&dir.join("cache"))).unwrap();
            let id = vfs.i.state.lock().unwrap().nodes["a.txt"].cache.unwrap();
            assert_eq!(list, format!("{id}\ta.txt\n"));
            assert_eq!(cached_content(&vfs, "a.txt"), *text);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The list of unsent files cannot be rewritten: the old cache file it names is not deleted, so recovery still finds it.
    #[tokio::test]
    async fn installing_over_an_unsent_file_keeps_the_old_cache_when_the_list_cannot_be_rewritten()
    {
        let dir = tmp_dir("install-journal-fail");
        let vfs = view_with_file(&dir, "one");
        let cache = dir.join("cache");
        let staged = dir.join("staged-0");
        std::fs::write(&staged, "two").unwrap();
        vfs.install("a.txt", &staged, 0o644).await.unwrap();
        let list = std::fs::read_to_string(journal_file(&cache)).unwrap();
        // a folder where the list's temporary file goes: the rewrite fails
        std::fs::create_dir(journal_file(&cache).with_extension("new")).unwrap();
        std::fs::write(&staged, "three").unwrap();
        vfs.install("a.txt", &staged, 0o644).await.unwrap();
        assert_eq!(cached_content(&vfs, "a.txt"), "three");
        assert_eq!(std::fs::read_to_string(journal_file(&cache)).unwrap(), list);
        let (aside, n) = recover_unsent(&cache).unwrap().expect("edits saved");
        assert_eq!(n, 1);
        assert_eq!(
            std::fs::read_to_string(aside.join("files/a.txt")).unwrap(),
            "two",
            "the path is found with the content the list recorded"
        );
        let _ = std::fs::remove_dir_all(&aside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn entry(path: &str, size: u64, mtime_ns: i64) -> Entry {
        Entry {
            path: path.to_string(),
            kind: Kind::File,
            version: Version { size, mtime_ns },
            mode: 0o644,
        }
    }

    /// Edits a view died holding are moved aside under their own paths; a path cannot climb out of the folder they go in.
    #[test]
    fn unsent_edits_of_a_dead_view_are_moved_aside_whole_and_safely() {
        let base = std::env::temp_dir().join(format!("link-recover-{}", std::process::id()));
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("7"), "seven").unwrap();
        std::fs::write(cache.join("8"), "eight").unwrap();
        std::fs::write(cache.join("9"), "never listed").unwrap();
        let journal = format!(
            "7\t{}\n8\t../../escape.txt\n99\tmissing.txt\n",
            escape("dir/a b%.txt")
        );
        std::fs::write(journal_file(&cache), journal).unwrap();
        let (aside, n) = recover_unsent(&cache).unwrap().expect("edits saved");
        assert_eq!(n, 2);
        assert_eq!(
            std::fs::read_to_string(aside.join("files/dir/a b%.txt")).unwrap(),
            "seven"
        );
        assert_eq!(
            std::fs::read_to_string(aside.join("files/escape.txt")).unwrap(),
            "eight"
        );
        assert!(
            !base.join("escape.txt").exists()
                && !base.parent().unwrap().join("escape.txt").exists()
        );
        assert!(!cache.exists(), "the whole old cache moved aside");
        assert_eq!(
            std::fs::read_to_string(aside.join("9")).unwrap(),
            "never listed",
            "what the list does not name is kept too"
        );
        assert!(recover_unsent(&base.join("none")).unwrap().is_none());
        let _ = std::fs::remove_dir_all(base);
    }

    /// The whole old cache moves aside first. A blocked destination for the readable paths leaves the edit where it is, and
    /// a folder an earlier recovery made is never written into or replaced.
    #[test]
    fn recovery_keeps_every_edit_even_when_it_cannot_tidy_and_never_reuses_a_folder() {
        let base = std::env::temp_dir().join(format!("link-recover-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("1"), "one").unwrap();
        std::fs::write(cache.join("2"), "two").unwrap();
        // the second path needs a folder where the first is a plain file: that move is blocked
        std::fs::write(journal_file(&cache), "1\tx.txt\n2\tx.txt/y.txt\n").unwrap();
        // folders of earlier recoveries, for every second the test could run in
        let name = |tail: String| {
            let mut n = cache.as_os_str().to_os_string();
            n.push(tail);
            PathBuf::from(n)
        };
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let earlier: Vec<PathBuf> = (secs - 2..=secs + 2)
            .map(|s| name(format!(".unsent-{s}")))
            .collect();
        for e in &earlier {
            std::fs::create_dir_all(e).unwrap();
            std::fs::write(e.join("keep"), "earlier").unwrap();
        }
        let (aside, n) = recover_unsent(&cache).unwrap().expect("saved");
        assert_eq!(n, 2);
        assert!(!cache.exists(), "the whole old cache moved");
        assert!(!earlier.contains(&aside));
        for e in &earlier {
            assert_eq!(std::fs::read_to_string(e.join("keep")).unwrap(), "earlier");
            assert_eq!(std::fs::read_dir(e).unwrap().count(), 1);
        }
        assert_eq!(
            std::fs::read_to_string(aside.join("files/x.txt")).unwrap(),
            "one"
        );
        assert_eq!(
            std::fs::read_to_string(aside.join("2")).unwrap(),
            "two",
            "the blocked one stays under its number"
        );
        assert!(journal_file(&aside).is_file());
        let _ = std::fs::remove_dir_all(base);
    }

    /// If the old cache cannot be moved aside, recovery fails and the cache is untouched (`Vfs::start` then stops).
    #[test]
    fn recovery_that_cannot_move_the_cache_fails_and_leaves_it() {
        let base = std::env::temp_dir().join(format!("link-recover-stuck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("1"), "one").unwrap();
        std::fs::write(journal_file(&cache), "1\ta.txt\n").unwrap();
        // the cache's own folder cannot be renamed when its parent cannot be written to
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o500)).unwrap();
            let denied = std::fs::create_dir(base.join("probe")).is_err();
            let r = recover_unsent(&cache);
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
            if denied {
                assert!(r.is_err());
                assert_eq!(std::fs::read_to_string(cache.join("1")).unwrap(), "one");
                assert!(journal_file(&cache).is_file());
            }
        }
        let _ = std::fs::remove_dir_all(base);
    }

    /// The computer reports our own push back a little later. A report taken before we deleted the file can be
    /// applied after the delete; it must not bring the deleted file back. Deterministic: the report is applied by hand
    /// after the delete.
    #[test]
    fn a_report_older_than_our_delete_does_not_bring_the_file_back() {
        let dir = std::env::temp_dir();
        let mut st = State::default();
        let e = entry("old.txt", 3, 100);
        st.apply(&e, &dir);
        assert!(st.nodes.contains_key("old.txt"));
        // we delete it (the computer has done the same)
        st.remove_tree_local("old.txt");
        // the watcher's report of the version it had before the delete arrives late
        st.apply(&e, &dir);
        assert!(
            !st.nodes.contains_key("old.txt"),
            "the deleted file came back"
        );
        assert!(st.children.get("").is_none_or(|c| !c.contains("old.txt")));
    }

    /// The computer confirms our delete with "gone"; a later report of the same version is a real return (the file
    /// was moved out and back, which keeps its version) and must show.
    #[test]
    fn a_return_after_the_gone_report_shows_even_with_the_same_version() {
        let dir = std::env::temp_dir();
        let mut st = State::default();
        let e = entry("f.txt", 3, 100);
        st.apply(&e, &dir);
        st.remove_tree_local("f.txt");
        st.tombs.retain(|k, _| k != "f.txt"); // what gone() does after removing
        st.apply(&e, &dir);
        assert!(st.nodes.contains_key("f.txt"));
    }

    /// A file made again on the computer after our delete is a new version and must show.
    #[test]
    fn a_new_version_after_our_delete_still_shows() {
        let dir = std::env::temp_dir();
        let mut st = State::default();
        st.apply(&entry("f.txt", 3, 100), &dir);
        st.remove_tree_local("f.txt");
        st.apply(&entry("f.txt", 5, 200), &dir);
        assert_eq!(
            st.nodes["f.txt"].remote,
            Version {
                size: 5,
                mtime_ns: 200
            }
        );
    }

    /// The same for a file we renamed away: a late report of its old name must not show it there again.
    #[test]
    fn a_late_report_of_the_old_name_after_a_rename_does_not_show() {
        let dir = std::env::temp_dir();
        let mut st = State::default();
        let e = entry("a.txt", 3, 100);
        st.apply(&e, &dir);
        let n = st.remove_one_as("a.txt", true).unwrap();
        st.insert("b.txt", n);
        st.apply(&e, &dir);
        assert!(!st.nodes.contains_key("a.txt"));
    }
}
