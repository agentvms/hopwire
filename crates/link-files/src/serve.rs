// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Person side: answer the machine's file requests against the shared folder, in place.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use link_core::msg::MsgStream;
use link_core::{PublicKey, Registry, Stream};
use notify::{RecursiveMode, Watcher};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};

use crate::proto::{Code, Entry, Kind, Reply, Request, CHANNEL, PIECE};
use crate::root::{Root, IGNORE_FILE, TMP_PREFIX};

/// Changes are grouped for this long, then sent. Short enough for the 2 s promise.
const DEBOUNCE: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
enum Event {
    Reply(Reply),
    /// Something the machine cannot follow incrementally (ignore file changed, watcher overflow).
    Resync,
}

/// Keeps the file watcher alive; dropping it stops watching.
pub struct Service {
    _watcher: Option<notify::RecommendedWatcher>,
    stats: Arc<Stats>,
}

/// Counters for tests and diagnostics.
#[derive(Default)]
pub struct Stats {
    /// File reads served (a download of file contents).
    pub reads: AtomicUsize,
    /// Tree listings served.
    pub trees: AtomicUsize,
}

impl Service {
    pub fn stats(&self) -> &Stats {
        &self.stats
    }
}

/// Register the `fs` channel on `registry` for `root`. Works on every connection, now and after reconnects.
pub fn serve(registry: &Registry, root: Arc<Root>) -> notify::Result<Service> {
    serve_on(registry, CHANNEL, root, true)
}

/// Like [`serve`], on any channel. With `need_watch` false a folder that cannot be watched (too many files for the
/// system's watch limit) is still served: reads, writes and listings work, only the live change reports stay silent,
/// and whoever follows the folder lists it again from time to time.
pub fn serve_on(
    registry: &Registry,
    channel: &str,
    root: Arc<Root>,
    need_watch: bool,
) -> notify::Result<Service> {
    let (tx, _) = broadcast::channel::<Event>(4096);
    let watcher = match start_watcher(root.clone(), tx.clone()) {
        Ok(w) => Some(w),
        Err(e) if !need_watch => {
            tracing::warn!("cannot watch the folder for changes ({e}); it is served without live change reports");
            None
        }
        Err(e) => return Err(e),
    };
    let stats = Arc::new(Stats::default());
    let st = stats.clone();
    registry.handle(channel, move |stream| {
        let (root, rx, st) = (root.clone(), tx.subscribe(), st.clone());
        tokio::spawn(async move {
            handle(root, stream, Events::Shared(rx), st, false).await;
        });
    });
    Ok(Service {
        _watcher: watcher,
        stats,
    })
}

/// What one signed-in computer may do with a folder right now.
pub struct Access {
    pub root: Arc<Root>,
    /// Writes, creates, renames and deletes are answered `Denied`; reads and listings work.
    pub read_only: bool,
}

/// Asked for the stream's authenticated key at every stream open and every tick; `None`: nothing is served.
pub type AccessOf = Arc<dyn Fn(&PublicKey) -> Option<Access> + Send + Sync>;

/// Like [`serve_on`], for a folder that is the host's own to give to whom it names (`docs/anyend.md`): each stream is answered only if
/// `access` says so for its key, from the folder and with the rights it says, read again at every open. A long-lived change report ends
/// Every stream, whatever it asks for, ends at the first `tick` where `access` no longer gives the same folder and rights, so a write
/// begun on a stream opened before `deny` or read-only never finishes (its half-written temp file is removed). Each change report watches
/// the folder on its own, so no watcher runs for a folder nobody follows.
pub fn serve_for(registry: &Registry, channel: &str, access: AccessOf, tick: Duration) {
    registry.handle(channel, move |stream| {
        let key = stream.remote_key();
        let Some(now) = access(&key) else {
            return; // dropped: closed with no answer
        };
        let (canon, read_only) = (now.root.canonical().to_path_buf(), now.read_only);
        let (again, closer) = (access.clone(), stream.closer());
        // one monitor for the stream's whole life, the same shape as `link_remote::gate`
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(tick).await;
                if !closer.is_open() {
                    return;
                }
                let same = again(&key)
                    .is_some_and(|a| a.read_only == read_only && a.root.canonical() == canon);
                if !same {
                    closer.close().await;
                    return;
                }
            }
        });
        tokio::spawn(handle(
            now.root,
            stream,
            Events::Own,
            Arc::new(Stats::default()),
            now.read_only,
        ));
    });
}

/// Where a stream's change reports come from.
enum Events {
    /// The watcher of the one served folder.
    Shared(broadcast::Receiver<Event>),
    /// A watcher started for this stream alone, if it asks to follow.
    Own,
}

fn start_watcher(
    root: Arc<Root>,
    out: broadcast::Sender<Event>,
) -> notify::Result<notify::RecommendedWatcher> {
    // a Mac's watcher keeps one descriptor per file and folder; the Terminal's default limit is 256 (see `limits`)
    if let Err(e) = crate::limits::raise_open_files() {
        tracing::debug!("cannot read the open-file limit: {e}");
    }
    let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<notify::Event>();
    let mut w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        if let Ok(ev) = ev {
            let _ = raw_tx.send(ev);
        }
    })?;
    w.watch(root.canonical(), RecursiveMode::Recursive)?;
    tokio::spawn(async move {
        let mut pending: Vec<(PathBuf, bool)> = Vec::new();
        loop {
            let Some(first) = raw_rx.recv().await else {
                break;
            };
            let mut batch = vec![first];
            tokio::time::sleep(DEBOUNCE).await;
            while let Ok(e) = raw_rx.try_recv() {
                batch.push(e);
            }
            for e in batch {
                let created = matches!(e.kind, notify::EventKind::Create(_));
                for p in e.paths {
                    pending.push((p, created));
                }
            }
            pending.sort();
            pending.dedup_by(|a, b| {
                a.0 == b.0 && {
                    b.1 |= a.1;
                    true
                }
            });
            let r = root.clone();
            let evs = tokio::task::spawn_blocking({
                let list = std::mem::take(&mut pending);
                move || events_for(&r, list)
            })
            .await
            .unwrap_or_default();
            for ev in evs {
                let _ = out.send(ev);
            }
        }
    });
    Ok(w)
}

fn events_for(root: &Root, paths: Vec<(PathBuf, bool)>) -> Vec<Event> {
    let mut out = Vec::new();
    for (p, created) in paths {
        let Ok(rel) = p.strip_prefix(root.canonical()) else {
            continue;
        };
        let Some(rel) = rel.to_str().map(str::to_string) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        if rel == IGNORE_FILE {
            root.reload_ignore();
            out.push(Event::Resync);
            continue;
        }
        if rel
            .rsplit('/')
            .next()
            .is_some_and(|n| n.starts_with(TMP_PREFIX))
        {
            continue;
        }
        match root.entry(&rel) {
            Some(e) => {
                let is_dir = e.kind == Kind::Dir;
                out.push(Event::Reply(Reply::Changed(e)));
                if is_dir && created {
                    // files made before the watcher reached the new directory
                    for sub in root.walk_below(&rel) {
                        out.push(Event::Reply(Reply::Changed(sub)));
                    }
                }
            }
            None => {
                if !root.is_ignored(&rel, false) {
                    out.push(Event::Reply(Reply::Gone(rel)));
                }
            }
        }
    }
    out
}

fn code_of(e: &std::io::Error) -> Code {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => Code::NotFound,
        AlreadyExists => Code::Exists,
        PermissionDenied => Code::Denied,
        DirectoryNotEmpty => Code::NotEmpty,
        IsADirectory => Code::IsDir,
        NotADirectory => Code::NotDir,
        _ => Code::Io,
    }
}

async fn reply(m: &MsgStream, r: Reply) -> bool {
    m.send(&r.encode()).await.is_ok()
}

async fn handle(
    root: Arc<Root>,
    stream: Stream,
    events: Events,
    stats: Arc<Stats>,
    read_only: bool,
) {
    let mut m = MsgStream::new(stream);
    let Some(first) = m.recv().await else { return };
    let Some(req) = Request::decode(&first) else {
        reply(&m, Reply::Err(Code::BadRequest)).await;
        return;
    };
    if read_only
        && matches!(
            req,
            Request::Put { .. }
                | Request::Mkdir { .. }
                | Request::Remove { .. }
                | Request::Rename { .. }
        )
    {
        reply(&m, Reply::Err(Code::Denied)).await;
        m.close().await;
        return;
    }
    match req {
        Request::Tree => {
            stats.trees.fetch_add(1, Ordering::SeqCst);
            tree(&root, &m).await
        }
        Request::Read { path, offset, len } => {
            stats.reads.fetch_add(1, Ordering::SeqCst);
            read(&root, &m, &path, offset, len).await
        }
        Request::Put { path, base, mode } => put(&root, &mut m, &path, base, mode).await,
        Request::Mkdir { path } => {
            let r = match root.resolve_pinned(&path, false) {
                Ok((p, _pin)) => tokio::fs::create_dir(p).await.map_err(|e| code_of(&e)),
                Err(c) => Err(c),
            };
            reply(&m, r.map_or_else(Reply::Err, |_| Reply::Ok)).await;
        }
        Request::Remove { path } => {
            let r = match root.resolve_pinned(&path, true) {
                Ok((p, _)) if p == root.canonical() => Err(Code::Denied),
                Ok((p, _pin)) => match tokio::fs::symlink_metadata(&p).await {
                    Ok(md) if md.is_dir() => {
                        tokio::fs::remove_dir(&p).await.map_err(|e| code_of(&e))
                    }
                    Ok(_) => tokio::fs::remove_file(&p).await.map_err(|e| code_of(&e)),
                    Err(e) => Err(code_of(&e)),
                },
                Err(c) => Err(c),
            };
            reply(&m, r.map_or_else(Reply::Err, |_| Reply::Ok)).await;
        }
        Request::Rename { from, to } => {
            let r = match (
                root.resolve_pinned(&from, true),
                root.resolve_pinned(&to, false),
            ) {
                (Ok((a, _pin_a)), Ok((b, _pin_b)))
                    if a != root.canonical() && b != root.canonical() =>
                {
                    let r2 = root.clone();
                    let (f2, t2) = (from.clone(), to.clone());
                    let ok = tokio::task::spawn_blocking(move || r2.check_move(&f2, &t2))
                        .await
                        .unwrap_or(Err(Code::Io));
                    match ok {
                        Ok(()) => tokio::fs::rename(a, b).await.map_err(|e| code_of(&e)),
                        Err(c) => Err(c),
                    }
                }
                (Err(c), _) | (_, Err(c)) => Err(c),
                _ => Err(Code::Denied),
            };
            reply(&m, r.map_or_else(Reply::Err, |_| Reply::Ok)).await;
        }
        Request::Subscribe => match events {
            Events::Shared(rx) => subscribe(&mut m, rx).await,
            Events::Own => {
                let (tx, _) = broadcast::channel::<Event>(4096);
                let rx = tx.subscribe();
                // a folder the system cannot watch is still followed: the other side lists it again now and then
                let _watcher = start_watcher(root.clone(), tx).ok();
                subscribe(&mut m, rx).await
            }
        },
    }
    m.close().await;
}

async fn tree(root: &Arc<Root>, m: &MsgStream) {
    let r = root.clone();
    let all = tokio::task::spawn_blocking(move || r.walk())
        .await
        .unwrap_or_default();
    for batch in all.chunks(crate::proto::BATCH) {
        if !reply(m, Reply::Batch(batch.to_vec())).await {
            return;
        }
    }
    reply(m, Reply::End).await;
}

async fn read(root: &Root, m: &MsgStream, path: &str, offset: u64, len: u64) {
    let opened = async {
        let (p, _pin) = root.resolve_pinned(path, true)?;
        let f = root.open_read(&p).map_err(|e| code_of(&e))?;
        let f = tokio::fs::File::from_std(f);
        let md = f.metadata().await.map_err(|e| code_of(&e))?;
        if md.is_dir() {
            return Err(Code::IsDir);
        }
        Ok(f)
    }
    .await;
    let mut f = match opened {
        Ok(f) => f,
        Err(c) => {
            reply(m, Reply::Err(c)).await;
            return;
        }
    };
    if f.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        reply(m, Reply::Err(Code::Io)).await;
        return;
    }
    let mut left = len;
    let mut buf = vec![0u8; PIECE];
    while left > 0 {
        let want = (left.min(PIECE as u64)) as usize;
        match f.read(&mut buf[..want]).await {
            Ok(0) => break,
            Ok(n) => {
                if !reply(m, Reply::Data(buf[..n].to_vec())).await {
                    return;
                }
                left -= n as u64;
            }
            Err(_) => {
                reply(m, Reply::Err(Code::Io)).await;
                return;
            }
        }
    }
    reply(m, Reply::End).await;
}

fn conflict_name(path: &Path) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let (days, tod) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let stamp = format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        tod / 3600,
        tod % 3600 / 60,
        tod % 60
    );
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|s| s.to_str());
    let dir = path.parent().unwrap_or(Path::new(""));
    for n in 0.. {
        let tag = if n == 0 {
            String::new()
        } else {
            format!(" {n}")
        };
        let name = match ext {
            Some(e) => format!("{stem} (conflict from machine {stamp}{tag}).{e}"),
            None => format!("{stem} (conflict from machine {stamp}{tag})"),
        };
        let p = dir.join(name);
        if p.symlink_metadata().is_err() {
            return p;
        }
    }
    unreachable!()
}

async fn put(
    root: &Root,
    m: &mut MsgStream,
    path: &str,
    base: Option<crate::proto::Version>,
    mode: u32,
) {
    // the folders of the path stay held until the file is in place
    let (target, _pin) = match root.resolve_pinned(path, false) {
        Ok((p, pin)) if p != root.canonical() => (p, pin),
        Ok(_) => return drain_and_fail(m, Code::Denied).await,
        Err(c) => return drain_and_fail(m, c).await,
    };
    let Some(dir) = target.parent().map(Path::to_path_buf) else {
        return drain_and_fail(m, Code::Denied).await;
    };
    let tmp = dir.join(format!("{TMP_PREFIX}{:016x}", rand::random::<u64>()));
    let written = async {
        let mut f = tokio::fs::File::create(&tmp)
            .await
            .map_err(|e| code_of(&e))?;
        loop {
            let Some(msg) = m.recv().await else {
                return Err(Code::Io);
            };
            match Reply::decode(&msg) {
                Some(Reply::Data(d)) => f.write_all(&d).await.map_err(|e| code_of(&e))?,
                Some(Reply::End) => break,
                _ => return Err(Code::BadRequest),
            }
        }
        f.flush().await.map_err(|e| code_of(&e))?;
        Ok(())
    }
    .await;
    if let Err(c) = written {
        let _ = tokio::fs::remove_file(&tmp).await;
        reply(m, Reply::Err(c)).await;
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode & 0o777)).await;
    }
    let _ = mode;
    // (a link at the target is not looked through on an NTFS folder: renaming over it replaces the link, never what it points at)
    let there = root.stat(&target).ok();
    let current = there
        .as_ref()
        .map(|md| crate::root::entry_from("", md).version);
    let is_dir = there.as_ref().is_some_and(std::fs::Metadata::is_dir);
    if is_dir {
        let _ = tokio::fs::remove_file(&tmp).await;
        reply(m, Reply::Err(Code::IsDir)).await;
        return;
    }
    // Both sides changed it only when the file is there and is not what the machine started from.
    let conflict = match (current, base) {
        (Some(cur), Some(b)) => cur != b,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let dest = if conflict {
        conflict_name(&target)
    } else {
        target.clone()
    };
    if let Err(e) = tokio::fs::rename(&tmp, &dest).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        reply(m, Reply::Err(code_of(&e))).await;
        return;
    }
    let rel = dest
        .strip_prefix(root.canonical())
        .ok()
        .and_then(|p| p.to_str())
        .unwrap_or(path)
        .to_string();
    let Ok(md) = tokio::fs::metadata(&dest).await else {
        reply(m, Reply::Err(Code::Io)).await;
        return;
    };
    let entry: Entry = crate::root::entry_from(&rel, &md);
    reply(
        m,
        Reply::Put {
            entry,
            conflict: conflict.then_some(rel),
        },
    )
    .await;
}

async fn drain_and_fail(m: &mut MsgStream, c: Code) {
    reply(m, Reply::Err(c)).await;
}

async fn subscribe(m: &mut MsgStream, mut events: broadcast::Receiver<Event>) {
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(Event::Reply(r)) => {
                    if !reply(m, r).await { return }
                }
                // Missed events or an ignore-file change: end the stream; the machine re-lists.
                Ok(Event::Resync) | Err(_) => return,
            },
            gone = m.recv() => {
                if gone.is_none() { return }
            }
        }
    }
}
