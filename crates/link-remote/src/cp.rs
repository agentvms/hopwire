// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `cp`: copy files and folders both ways, with a SHA-256 per file checked by the receiver.
//!
//! The computer opens the stream. Upload: it sends `CpPut`, then the items; the machine answers `CpOk` or `Failed`.
//! Download: it sends `CpGet`; the machine sends the items. Items are `CpDir` / `CpFile` + `CpData`* + `CpFileEnd`,
//! parents before children, then `CpEnd`. The receiver writes each file to a temporary name beside its place,
//! re-computes the checksum, and only then renames it; a mismatch deletes the partial file and fails the copy.
//!
//! Every name the machine sends to the computer is cleaned (`link_files::root::clean`) and resolved with
//! `link_files::Root::resolve` under the destination folder: nothing is joined by hand, nothing lands outside, and names the
//! shared-folder rules always hide (`.ssh`, `.env*`, ...) are skipped and reported.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(any(unix, windows))]
use std::time::Duration;

#[cfg(any(unix, windows))]
use link_core::msg::MsgReceiver;
use link_core::msg::{self, MsgSender};
#[cfg(any(unix, windows))]
use link_core::Registry;
use link_core::Stream;
use link_files::root::clean;
use link_files::Root;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::fsmode;
#[cfg(any(unix, windows))]
use crate::proto::CP;
use crate::proto::{Msg, PIECE};

#[cfg(any(unix, windows))]
const FIRST: Duration = Duration::from_secs(10);

/// Test hook: flip one bit in the first data piece of every file sent (in this process).
#[doc(hidden)]
pub static CORRUPT_SENDING: AtomicBool = AtomicBool::new(false);

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// What a finished copy did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub files: u64,
    pub bytes: u64,
    /// Names not copied, each with the reason.
    pub skipped: Vec<String>,
}

pub struct Progress<'a> {
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub file: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CpError {
    /// The copy failed; the text is for the person.
    Failed(String),
    /// The stream ended without an answer (connection lost, machine went away, or an older machine).
    Closed { started: bool, on_purpose: bool },
}

impl CpError {
    fn failed(t: impl Into<String>) -> CpError {
        CpError::Failed(t.into())
    }
}

async fn send(tx: &MsgSender, m: &Msg) -> link_core::Result<()> {
    tx.send(&m.encode()).await
}

// ---------------------------------------------------------------------------------------------- walking

#[derive(Debug, Clone)]
struct Item {
    abs: PathBuf,
    rel: String,
    dir: bool,
    size: u64,
    mode: u32,
}

/// Flatten `tops` (path, name to send it under) into items, parents first. Symlinks inside folders are skipped.
fn walk(
    tops: &[(PathBuf, String)],
    recursive: bool,
    skipped: &mut Vec<String>,
) -> Result<Vec<Item>, String> {
    let mut out = Vec::new();
    for (path, name) in tops {
        let md =
            std::fs::metadata(path).map_err(|e| format!("{}: {}", path.display(), words(&e)))?;
        if md.is_dir() {
            if !recursive {
                return Err(format!(
                    "{} is a folder; use -r to copy folders",
                    path.display()
                ));
            }
            let mut stack = vec![(path.clone(), name.clone())];
            while let Some((dir, rel)) = stack.pop() {
                let dmd = std::fs::metadata(&dir)
                    .map_err(|e| format!("{}: {}", dir.display(), words(&e)))?;
                out.push(Item {
                    abs: dir.clone(),
                    rel: rel.clone(),
                    dir: true,
                    size: 0,
                    mode: fsmode::of(&dmd),
                });
                let mut kids: Vec<_> = std::fs::read_dir(&dir)
                    .map_err(|e| format!("{}: {}", dir.display(), words(&e)))?
                    .filter_map(Result::ok)
                    .collect();
                kids.sort_by_key(|k| k.file_name());
                // files first in name order, then folders (pushed reversed so they pop in order)
                let mut subdirs = Vec::new();
                for k in kids {
                    let Some(n) = k.file_name().to_str().map(str::to_string) else {
                        skipped.push(format!("{}: name is not text", k.path().display()));
                        continue;
                    };
                    let krel = format!("{rel}/{n}");
                    let Ok(kmd) = k.path().symlink_metadata() else {
                        continue;
                    };
                    if kmd.file_type().is_symlink() {
                        skipped.push(format!("{krel}: symbolic link"));
                    } else if kmd.is_dir() {
                        subdirs.push((k.path(), krel));
                    } else if kmd.is_file() {
                        out.push(Item {
                            abs: k.path(),
                            rel: krel,
                            dir: false,
                            size: kmd.len(),
                            mode: fsmode::of(&kmd),
                        });
                    } else {
                        skipped.push(format!("{krel}: not a regular file"));
                    }
                }
                stack.extend(subdirs.into_iter().rev());
            }
        } else if md.is_file() {
            out.push(Item {
                abs: path.clone(),
                rel: name.clone(),
                dir: false,
                size: md.len(),
                mode: fsmode::of(&md),
            });
        } else {
            return Err(format!("{}: not a regular file or folder", path.display()));
        }
    }
    Ok(out)
}

fn words(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "no such file or folder".into(),
        std::io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => e.to_string(),
    }
}

/// The name an item is sent under: the last part of its path.
fn top_name(path: &Path) -> Result<String, String> {
    let canon;
    let p = if path.file_name().is_some() {
        path
    } else {
        canon = path
            .canonicalize()
            .map_err(|e| format!("{}: {}", path.display(), words(&e)))?;
        &canon
    };
    p.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .ok_or_else(|| format!("{}: has no usable name", path.display()))
}

// ---------------------------------------------------------------------------------------------- sending

async fn send_items(
    tx: &MsgSender,
    items: &[Item],
    on: &mut (dyn FnMut(&Progress) + Send),
) -> Result<(), CpError> {
    match send_items_inner(tx, items, on).await {
        Err(CpError::Closed { started, .. }) => Err(CpError::Closed {
            started,
            on_purpose: crate::connect::left_on_purpose(|| tx.peer_left_on_purpose()).await,
        }),
        other => other,
    }
}

async fn send_items_inner(
    tx: &MsgSender,
    items: &[Item],
    on: &mut (dyn FnMut(&Progress) + Send),
) -> Result<(), CpError> {
    let gone = |_| CpError::Closed {
        started: true,
        on_purpose: false,
    };
    let files = items.iter().filter(|i| !i.dir).count() as u64;
    let total: u64 = items.iter().map(|i| i.size).sum();
    send(
        tx,
        &Msg::CpPlan {
            files,
            bytes: total,
        },
    )
    .await
    .map_err(gone)?;
    let mut done = 0u64;
    for it in items {
        if it.dir {
            send(
                tx,
                &Msg::CpDir {
                    rel: it.rel.clone(),
                    mode: it.mode,
                },
            )
            .await
            .map_err(gone)?;
            continue;
        }
        let mut f = tokio::fs::File::open(&it.abs)
            .await
            .map_err(|e| CpError::failed(format!("{}: {}", it.abs.display(), words(&e))))?;
        send(
            tx,
            &Msg::CpFile {
                rel: it.rel.clone(),
                size: it.size,
                mode: it.mode,
            },
        )
        .await
        .map_err(gone)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; PIECE];
        let mut first = true;
        loop {
            let n = f
                .read(&mut buf)
                .await
                .map_err(|e| CpError::failed(format!("{}: {}", it.abs.display(), words(&e))))?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            if first && CORRUPT_SENDING.load(Ordering::Relaxed) {
                buf[0] ^= 1; // after hashing: the checksum is of the real bytes
            }
            first = false;
            send(tx, &Msg::CpData(buf[..n].to_vec()))
                .await
                .map_err(gone)?;
            done += n as u64;
            on(&Progress {
                done_bytes: done,
                total_bytes: total,
                file: &it.rel,
            });
        }
        send(
            tx,
            &Msg::CpFileEnd {
                sha256: hash.finalize().into(),
            },
        )
        .await
        .map_err(gone)?;
    }
    send(tx, &Msg::CpEnd).await.map_err(gone)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------- receiving

/// Where received names land.
enum Place {
    /// The computer's side: every name goes through `Root::resolve` under the destination folder.
    Guarded(Root),
    /// The machine's side, for what the person's own computer sends to their own machine.
    #[cfg(any(unix, windows))]
    Plain(PathBuf),
}

struct Receiver {
    place: Place,
    /// The single top-level item takes this name instead of its own (`cp a.txt :b.txt`).
    rename_top: Option<String>,
    summary: Summary,
    total: u64,
    done: u64,
    /// The open file: temp path, final path, hash, size declared, bytes so far, mode.
    cur: Option<Cur>,
    /// Discarding the data of a file or folder that is being skipped.
    skipping: bool,
    skip_prefix: Option<String>,
    dirs: Vec<(PathBuf, u32)>,
    finished: bool,
}

struct Cur {
    file: tokio::fs::File,
    tmp: PathBuf,
    dest: PathBuf,
    rel: String,
    hash: Sha256,
    size: u64,
    got: u64,
    mode: u32,
}

impl Receiver {
    fn new(place: Place, rename_top: Option<String>) -> Receiver {
        Receiver {
            place,
            rename_top,
            summary: Summary::default(),
            total: 0,
            done: 0,
            cur: None,
            skipping: false,
            skip_prefix: None,
            dirs: Vec::new(),
            finished: false,
        }
    }

    fn rename(&self, rel: &str) -> String {
        match &self.rename_top {
            Some(new) => match rel.split_once('/') {
                Some((_, rest)) => format!("{new}/{rest}"),
                None => new.clone(),
            },
            None => rel.to_string(),
        }
    }

    /// `Ok(None)`: skip this name (with the reason noted). `Err`: the sender is not to be trusted; end the copy.
    fn resolve(&mut self, rel: &str) -> Result<Option<PathBuf>, String> {
        self.resolve_for(rel, cfg!(windows))
    }

    /// `resolve` for a system that does (`windows`) or does not hold the names Windows refuses: such a name is skipped and reported, not written.
    fn resolve_for(&mut self, rel: &str, windows: bool) -> Result<Option<PathBuf>, String> {
        let rel = self.rename(rel);
        let cleaned = clean(&rel).map_err(|_| {
            format!("the other side sent an unsafe name ({rel:?}); nothing more was written")
        })?;
        if cleaned.is_empty() {
            return Err("the other side sent an empty name".into());
        }
        if windows {
            if let Some(bad) = link_files::root::windows_unsafe_component(&cleaned) {
                self.summary.skipped.push(format!(
                    "{cleaned}: the name {bad:?} cannot be used on Windows, not copied"
                ));
                return Ok(None);
            }
        }
        match &self.place {
            Place::Guarded(root) => match root.resolve(&cleaned, false) {
                Ok(p) => Ok(Some(p)),
                Err(_) => {
                    self.summary.skipped.push(format!(
                        "{cleaned}: hidden or outside the destination, not copied"
                    ));
                    Ok(None)
                }
            },
            #[cfg(any(unix, windows))]
            Place::Plain(base) => Ok(Some(base.join(cleaned))),
        }
    }

    /// Handle one message from the sender. `Ok(true)` once `CpEnd` was handled.
    async fn feed(
        &mut self,
        m: Msg,
        on: &mut (dyn FnMut(&Progress) + Send),
    ) -> Result<bool, String> {
        match m {
            Msg::CpPlan { bytes, .. } => self.total = bytes,
            Msg::CpDir { rel, mode } => {
                if self.in_skipped(&rel) {
                    return Ok(false);
                }
                match self.resolve(&rel)? {
                    None => self.skip_prefix = Some(rel),
                    Some(p) => {
                        tokio::fs::create_dir_all(&p)
                            .await
                            .map_err(|e| format!("{}: {}", p.display(), words(&e)))?;
                        self.dirs.push((p, mode));
                    }
                }
            }
            Msg::CpFile { rel, size, mode } => {
                if self.cur.is_some() {
                    return Err("the other side started a file inside a file".into());
                }
                if self.in_skipped(&rel) {
                    self.skipping = true;
                    return Ok(false);
                }
                match self.resolve(&rel)? {
                    None => self.skipping = true,
                    Some(dest) => {
                        if dest.is_dir() {
                            return Err(format!(
                                "{} is a folder; not replacing it with a file",
                                dest.display()
                            ));
                        }
                        let parent = dest.parent().ok_or("no folder to write in")?;
                        let tmp = parent.join(format!(
                            ".avr-cp-{}-{}.part",
                            std::process::id(),
                            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
                        ));
                        let mut opts = tokio::fs::OpenOptions::new();
                        opts.write(true).create_new(true);
                        fsmode::private(&mut opts); // private while partial; the real mode is applied at the end
                        let file = opts
                            .open(&tmp)
                            .await
                            .map_err(|e| format!("{}: {}", dest.display(), words(&e)))?;
                        self.cur = Some(Cur {
                            file,
                            tmp,
                            dest,
                            rel,
                            hash: Sha256::new(),
                            size,
                            got: 0,
                            mode,
                        });
                    }
                }
            }
            Msg::CpData(b) => {
                if self.skipping {
                    return Ok(false);
                }
                let c = self.cur.as_mut().ok_or("data with no file")?;
                c.hash.update(&b);
                c.got += b.len() as u64;
                if c.got > c.size {
                    return Err(format!("{}: more data than announced", c.rel));
                }
                c.file
                    .write_all(&b)
                    .await
                    .map_err(|e| format!("{}: {}", c.dest.display(), words(&e)))?;
                self.done += b.len() as u64;
                on(&Progress {
                    done_bytes: self.done,
                    total_bytes: self.total,
                    file: &c.rel.clone(),
                });
            }
            Msg::CpFileEnd { sha256 } => {
                if self.skipping {
                    self.skipping = false;
                    return Ok(false);
                }
                let c = self.cur.take().ok_or("end of a file that never started")?;
                self.finish_file(c, sha256).await?;
            }
            Msg::CpEnd => {
                if self.cur.is_some() {
                    return Err("the transfer ended in the middle of a file".into());
                }
                // folder modes last, so a read-only folder does not stop its own contents
                for (p, mode) in self.dirs.drain(..).rev() {
                    fsmode::apply_dir(&p, mode);
                }
                self.finished = true;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    fn in_skipped(&self, rel: &str) -> bool {
        self.skip_prefix
            .as_deref()
            .is_some_and(|p| rel == p || rel.starts_with(&format!("{p}/")))
    }

    async fn finish_file(&mut self, mut c: Cur, want: [u8; 32]) -> Result<(), String> {
        let name = c.rel.clone();
        let fail = |tmp: PathBuf, why: String| async move {
            let _ = tokio::fs::remove_file(&tmp).await;
            Err(why)
        };
        if c.got != c.size {
            return fail(
                c.tmp,
                format!("{name}: the file changed while it was copied"),
            )
            .await;
        }
        if c.file.flush().await.is_err() || c.file.sync_all().await.is_err() {
            return fail(c.tmp, format!("{name}: could not write it")).await;
        }
        let got: [u8; 32] = std::mem::take(&mut c.hash).finalize().into();
        if got != want {
            return fail(
                c.tmp,
                format!("{name}: checksum mismatch; the partial file was deleted"),
            )
            .await;
        }
        fsmode::apply_file_before_rename(&c.tmp, c.mode).await;
        if let Err(e) = tokio::fs::rename(&c.tmp, &c.dest).await {
            return fail(c.tmp, format!("{name}: {}", words(&e))).await;
        }
        fsmode::apply_file_after_rename(&c.dest, c.mode).await;
        self.summary.files += 1;
        self.summary.bytes += c.size;
        Ok(())
    }

    /// Remove a half-written file (after an error or a lost connection).
    async fn abandon(&mut self) {
        if let Some(c) = self.cur.take() {
            drop(c.file);
            let _ = tokio::fs::remove_file(&c.tmp).await;
        }
    }
}

/// Whether a destination the person typed on THIS computer names a folder by its last character: `/` anywhere, and `\` on Windows (where it is a separator;
/// on Unix a backslash is an ordinary letter of a name).
pub fn dest_names_a_folder(dest: &str) -> bool {
    names_a_folder(dest, cfg!(windows))
}

fn names_a_folder(dest: &str, windows: bool) -> bool {
    dest.ends_with('/') || (windows && dest.ends_with('\\'))
}

/// Where a copy lands, from the destination the person gave and the number of top-level items.
fn plan_dest(
    dest: &Path,
    dir_hint: bool,
    tops: usize,
) -> Result<(PathBuf, Option<String>), String> {
    if dest.is_dir() || dir_hint {
        if !dest.is_dir() {
            std::fs::create_dir_all(dest)
                .map_err(|e| format!("{}: {}", dest.display(), words(&e)))?;
        }
        return Ok((dest.to_path_buf(), None));
    }
    if tops != 1 {
        return Err(format!(
            "{} is not a folder; cannot copy several items to it",
            dest.display()
        ));
    }
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{}: not a usable name", dest.display()))?
        .to_string();
    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    if !parent.is_dir() {
        return Err(format!("{}: no such folder", parent.display()));
    }
    Ok((parent, Some(name)))
}

// ---------------------------------------------------------------------------------------------- machine side

#[cfg(any(unix, windows))]
pub fn serve(registry: &Registry) {
    registry.handle(CP, |stream| {
        tokio::spawn(handle(stream));
    });
}

/// A machine-side path: absolute as given, otherwise under the user's home.
#[cfg(unix)]
fn machine_path(p: &str) -> Result<PathBuf, String> {
    if p.contains('\0') {
        return Err("bad path".into());
    }
    let path = Path::new(p);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let home = std::env::var_os("HOME").ok_or("the machine has no home folder set")?;
    Ok(PathBuf::from(home).join(if p.is_empty() { "." } else { p }))
}

/// A path on a Windows far end: `C:\Users\Ann\f.txt` or `C:/Users/Ann/f.txt` as given, otherwise under the user's profile folder.
#[cfg(windows)]
fn machine_path(p: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|h| h.is_dir())
        .ok_or("this computer has no user folder set")?;
    windows_path(p, &home)
}

/// Read a path the other side typed for a Windows computer. Pure, so it is tested everywhere.
///
/// Accepted: `X:\...` or `X:/...` (a drive, then the path), and a relative path (under `home`; `..` may climb, as it may in a shell the same
/// peer was allowed to open). Refused, each with a plain reason: a share (`\\server\share`), a device path (`\\?\`, `\\.\`), a rooted path with no drive
/// (`\x`, `/x`), a drive-relative one (`C:x`, a bare `C:`), a NUL, and any part Windows would read as something else: a device name (`NUL`,
/// `COM1.txt`), a data stream (`f:s`), a trailing dot or space. The result is written with backslashes.
pub fn windows_path(p: &str, home: &Path) -> Result<PathBuf, String> {
    if p.contains('\0') {
        return Err("bad path".into());
    }
    let b = p.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    if b.len() >= 2 && sep(b[0]) && sep(b[1]) {
        return Err(format!("{p}: shares and device paths (\\\\...) are not used; give a drive path such as C:\\Users\\you\\file"));
    }
    let (mut out, rest) = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() == 2 || !sep(b[2]) {
            return Err(format!(
                "{p}: give the whole path after the drive, such as {}:\\folder",
                p.chars().next().unwrap_or('C')
            ));
        }
        (format!("{}:\\", p[..1].to_ascii_uppercase()), &p[3..])
    } else if !b.is_empty() && sep(b[0]) {
        return Err(format!("{p}: a path on this computer starts with a drive (C:\\...) or is relative to the user's folder"));
    } else {
        (String::new(), p)
    };
    let mut parts = Vec::new();
    for part in rest.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => parts.push(part),
            part => {
                if let Some(why) = link_files::ntfs::name_problem(part) {
                    return Err(format!(
                        "{p}: the name {part:?} cannot be used on Windows ({why})"
                    ));
                }
                parts.push(part);
            }
        }
    }
    if out.is_empty() {
        out = home
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        out.push('\\');
    }
    out.push_str(&parts.join("\\"));
    Ok(PathBuf::from(out))
}

#[cfg(any(unix, windows))]
async fn handle(stream: Stream) {
    let (tx, mut rx) = msg::split(stream);
    let Ok(Some(first)) = tokio::time::timeout(FIRST, rx.recv()).await else {
        return;
    };
    match Msg::decode(&first) {
        Some(Msg::CpPut { dest, tops }) => machine_receive(tx, rx, dest, tops).await,
        Some(Msg::CpGet { paths, recursive }) => machine_send(tx, paths, recursive).await,
        _ => {}
    }
}

#[cfg(any(unix, windows))]
async fn machine_receive(tx: MsgSender, mut rx: MsgReceiver, dest: String, tops: u32) {
    let fail = |t: String| async {
        let _ = send(&tx, &Msg::Failed { code: 1, text: t }).await;
    };
    let hint = names_a_folder(&dest, cfg!(windows));
    let dest_path = match machine_path(&dest) {
        Ok(p) => p,
        Err(e) => return fail(e).await,
    };
    let (base, rename) = match plan_dest(&dest_path, hint, tops as usize) {
        Ok(x) => x,
        Err(e) => return fail(e).await,
    };
    let _ = send(&tx, &Msg::Started).await;
    let mut r = Receiver::new(Place::Plain(base), rename);
    let mut quiet = |_: &Progress| {};
    loop {
        let Some(raw) = rx.recv().await else {
            r.abandon().await;
            return;
        };
        let Some(m) = Msg::decode(&raw) else {
            r.abandon().await;
            return fail("unreadable message".into()).await;
        };
        match r.feed(m, &mut quiet).await {
            Ok(false) => {}
            Ok(true) => {
                let _ = send(
                    &tx,
                    &Msg::CpOk {
                        files: r.summary.files,
                        bytes: r.summary.bytes,
                    },
                )
                .await;
                return;
            }
            Err(e) => {
                r.abandon().await;
                return fail(e).await;
            }
        }
    }
}

#[cfg(any(unix, windows))]
async fn machine_send(tx: MsgSender, paths: Vec<String>, recursive: bool) {
    let fail = |t: String| async {
        let _ = send(&tx, &Msg::Failed { code: 1, text: t }).await;
    };
    let mut tops = Vec::new();
    for p in &paths {
        let abs = match machine_path(p) {
            Ok(a) => a,
            Err(e) => return fail(e).await,
        };
        match top_name(&abs) {
            Ok(n) => tops.push((abs, n)),
            Err(e) => return fail(e).await,
        }
    }
    let mut skipped = Vec::new();
    let items =
        match tokio::task::spawn_blocking(move || walk(&tops, recursive, &mut skipped)).await {
            Ok(Ok(i)) => i,
            Ok(Err(e)) => return fail(e).await,
            Err(_) => return fail("could not read the files".into()).await,
        };
    let _ = send(&tx, &Msg::Started).await;
    let mut quiet = |_: &Progress| {};
    if let Err(CpError::Failed(t)) = send_items(&tx, &items, &mut quiet).await {
        fail(t).await;
    }
}

// ---------------------------------------------------------------------------------------------- computer side

/// Copy local `sources` to `dest` on the machine.
pub async fn upload(
    stream: Stream,
    sources: Vec<PathBuf>,
    dest: String,
    recursive: bool,
    on: &mut (dyn FnMut(&Progress) + Send),
) -> Result<Summary, CpError> {
    let mut tops = Vec::new();
    for s in &sources {
        tops.push((s.clone(), top_name(s).map_err(CpError::Failed)?));
    }
    let mut skipped = Vec::new();
    let items = {
        let tops = tops.clone();
        let (items, sk) = tokio::task::spawn_blocking(move || {
            let mut sk = Vec::new();
            let r = walk(&tops, recursive, &mut sk);
            (r, sk)
        })
        .await
        .map_err(|_| CpError::failed("could not read the files"))?;
        skipped.extend(sk);
        items.map_err(CpError::Failed)?
    };
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    send(
        &tx,
        &Msg::CpPut {
            dest,
            tops: tops.len() as u32,
        },
    )
    .await
    .map_err(|_| CpError::Closed {
        started: false,
        on_purpose: false,
    })?;
    // The machine says Started (or Failed) before it wants data; wait, so a refused destination costs nothing.
    let mut started = false;
    loop {
        match rx.recv().await.and_then(|r| Msg::decode(&r)) {
            Some(Msg::Started) => break,
            Some(Msg::Failed { text, .. }) => return Err(CpError::Failed(text)),
            Some(_) => {}
            None => {
                return Err(CpError::Closed {
                    started,
                    on_purpose: crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await,
                })
            }
        }
    }
    started = true;
    send_items(&tx, &items, on).await?;
    loop {
        match rx.recv().await.and_then(|r| Msg::decode(&r)) {
            Some(Msg::CpOk { files, bytes }) => {
                // A far end that cannot hold some names (a Windows computer) skips them and says only how many it wrote.
                let sent = items.iter().filter(|i| !i.dir).count() as u64;
                skipped.extend(fewer_than_sent(files, sent));
                return Ok(Summary {
                    files,
                    bytes,
                    skipped,
                });
            }
            Some(Msg::Failed { text, .. }) => return Err(CpError::Failed(text)),
            Some(_) => {}
            None => {
                return Err(CpError::Closed {
                    started,
                    on_purpose: crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await,
                })
            }
        }
    }
}

/// What to tell the person when the far end wrote fewer files than were sent.
fn fewer_than_sent(wrote: u64, sent: u64) -> Option<String> {
    (wrote < sent).then(|| {
        format!(
            "{} of the {sent} files (the far end wrote {wrote}; it does not take names its system cannot hold, on Windows reserved device names, ':', a trailing dot or space, and does not say which)",
            sent - wrote
        )
    })
}

/// Copy `paths` on the machine to local `dest`.
pub async fn download(
    stream: Stream,
    paths: Vec<String>,
    dest: PathBuf,
    dir_hint: bool,
    recursive: bool,
    on: &mut (dyn FnMut(&Progress) + Send),
) -> Result<Summary, CpError> {
    let (base, rename) = plan_dest(&dest, dir_hint, paths.len()).map_err(CpError::Failed)?;
    let root = Root::open(&base)
        .map_err(|e| CpError::failed(format!("{}: {}", base.display(), words(&e))))?;
    let (tx, mut rx) = msg::split(stream);
    send(&tx, &Msg::CpGet { paths, recursive })
        .await
        .map_err(|_| CpError::Closed {
            started: false,
            on_purpose: false,
        })?;
    let mut r = Receiver::new(Place::Guarded(root), rename);
    let mut started = false;
    loop {
        let Some(raw) = rx.recv().await else {
            r.abandon().await;
            return Err(CpError::Closed {
                started,
                on_purpose: crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await,
            });
        };
        match Msg::decode(&raw) {
            Some(Msg::Started) => started = true,
            Some(Msg::Failed { text, .. }) => {
                r.abandon().await;
                return Err(CpError::Failed(text));
            }
            Some(m) => match r.feed(m, on).await {
                Ok(false) => {}
                Ok(true) => return Ok(r.summary),
                Err(e) => {
                    r.abandon().await;
                    return Err(CpError::Failed(e));
                }
            },
            None => {
                r.abandon().await;
                return Err(CpError::failed("unreadable message from the machine"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guarded() -> Receiver {
        let d = std::env::temp_dir().join(format!("cp-win-names-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Receiver::new(Place::Guarded(Root::open(&d).unwrap()), None)
    }

    #[test]
    fn a_trailing_separator_names_a_folder_and_a_backslash_only_on_windows() {
        for (dest, win, unix) in [
            ("out/", true, true),
            ("C:/out/", true, true),
            ("C:\\new-folder\\", true, false),
            (".\\new-folder\\", true, false),
            ("new-folder", false, false),
            ("C:\\new-folder", false, false),
        ] {
            assert_eq!(names_a_folder(dest, true), win, "{dest} on Windows");
            assert_eq!(names_a_folder(dest, false), unix, "{dest} elsewhere");
        }
    }

    #[test]
    fn a_folder_that_does_not_exist_yet_is_made_when_the_destination_ends_in_a_separator() {
        let base = std::env::temp_dir().join(format!("cp-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let dest = base.join("new-folder");
        // with the hint: the folder is made and the file keeps its name inside it
        let (into, rename) = plan_dest(&dest, true, 1).unwrap();
        assert_eq!((into.as_path(), rename), (dest.as_path(), None));
        assert!(dest.is_dir());
        // without it, one item takes the name
        let other = base.join("renamed.txt");
        let (into, rename) = plan_dest(&other, false, 1).unwrap();
        assert_eq!(
            (into.as_path(), rename.as_deref()),
            (base.as_path(), Some("renamed.txt"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn on_windows_a_name_it_cannot_hold_is_skipped_and_reported_not_written() {
        let mut r = guarded();
        for name in ["dir/a:b", "NUL.txt", "x/y?z", "tail."] {
            assert_eq!(r.resolve_for(name, true), Ok(None), "{name}");
        }
        assert_eq!(r.summary.skipped.len(), 4);
        assert!(
            r.summary.skipped[0].contains("cannot be used on Windows"),
            "{:?}",
            r.summary.skipped
        );
        // an ordinary name is let through, and a Unix system keeps every name it always held
        assert!(r.resolve_for("dir/ok.txt", true).unwrap().is_some());
        assert!(r.resolve_for("dir/a:b", false).unwrap().is_some());
        assert!(r.resolve_for("NUL.txt", false).unwrap().is_some());
    }

    #[test]
    fn a_far_end_that_wrote_fewer_files_than_were_sent_is_reported() {
        assert_eq!(fewer_than_sent(4, 4), None);
        assert_eq!(fewer_than_sent(0, 0), None);
        let t = fewer_than_sent(2, 4).unwrap();
        assert!(t.starts_with("2 of the 4 files"), "{t}");
    }

    #[test]
    fn windows_paths_name_a_drive_or_start_from_the_user_folder_and_nothing_else() {
        let home = Path::new(r"C:\Users\Ann");
        let ok = |p: &str| windows_path(p, home).unwrap().to_string_lossy().to_string();
        assert_eq!(ok(r"C:\Users\Ann\f.txt"), r"C:\Users\Ann\f.txt");
        assert_eq!(ok("c:/Users/Ann/f.txt"), r"C:\Users\Ann\f.txt");
        assert_eq!(ok(r"D:\"), r"D:\");
        assert_eq!(ok(r"D:\a\\b\.\c"), r"D:\a\b\c");
        assert_eq!(ok("f.txt"), r"C:\Users\Ann\f.txt");
        assert_eq!(ok("sub/dir/f.txt"), r"C:\Users\Ann\sub\dir\f.txt");
        assert_eq!(ok(""), r"C:\Users\Ann\");
        assert_eq!(ok("."), r"C:\Users\Ann\");
        assert_eq!(ok(r"..\other\f.txt"), r"C:\Users\Ann\..\other\f.txt");
        assert_eq!(ok("über/ñ.txt"), r"C:\Users\Ann\über\ñ.txt");
        assert_eq!(
            ok(r"C:\Program Files\x y\f.txt"),
            r"C:\Program Files\x y\f.txt"
        );
        assert_eq!(
            windows_path("f.txt", Path::new(r"C:\Users\Ann\")).unwrap(),
            PathBuf::from(r"C:\Users\Ann\f.txt")
        );
        for bad in [
            r"\\server\share\f.txt",
            r"//server/share/f.txt",
            r"\\?\C:\f.txt",
            r"\\.\COM1",
            r"\f.txt",
            "/f.txt",
            "/etc/passwd",
            "C:",
            "C:f.txt",
            r"C:\a:stream",
            "f.txt:stream",
            "f.txt::$DATA",
            "NUL",
            r"C:\x\nul.txt",
            r"C:\x\COM1",
            "con.log",
            "trailing.",
            "trailing ",
            r"C:\x\trailing.\f",
            "a<b",
            "a?b",
            "a*b",
            "x\0y",
        ] {
            assert!(windows_path(bad, home).is_err(), "{bad:?}");
        }
        let e = windows_path(r"\\evil\share\x", home).unwrap_err();
        assert!(e.contains("not used"), "{e}");
    }
}
