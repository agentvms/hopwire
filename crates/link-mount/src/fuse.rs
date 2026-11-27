// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The kernel-facing shell over [`Vfs`]: a FUSE mount (Linux). All logic lives in `vfs.rs`;
//! every operation that may wait for the computer runs as a task and replies when done, so a
//! stalled file never blocks the mount loop (the freeze of the first trials).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fuser::{
    Config, Errno, FileAttr, FileHandle, FileType, FopenFlags, Generation, INodeNo, LockOwner,
    MountOption, OpenFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow, WriteFlags,
};
use link_files::proto::Kind;

use crate::vfs::{Attr, Vfs};

const TTL: Duration = Duration::from_secs(1);

struct Inodes {
    by_ino: HashMap<u64, String>,
    by_path: HashMap<String, u64>,
    next: u64,
}

impl Inodes {
    fn ino(&mut self, path: &str) -> u64 {
        if let Some(i) = self.by_path.get(path) {
            return *i;
        }
        let i = self.next;
        self.next += 1;
        self.by_ino.insert(i, path.to_string());
        self.by_path.insert(path.to_string(), i);
        i
    }

    fn rename(&mut self, from: &str, to: &str) {
        let prefix = format!("{from}/");
        let moved: Vec<(String, u64)> = self
            .by_path
            .iter()
            .filter(|(p, _)| *p == from || p.starts_with(&prefix))
            .map(|(p, i)| (p.clone(), *i))
            .collect();
        for (p, i) in moved {
            self.by_path.remove(&p);
            let np = format!("{to}{}", &p[from.len()..]);
            self.by_ino.insert(i, np.clone());
            self.by_path.insert(np, i);
        }
    }
}

#[derive(Clone)]
pub struct Mount {
    vfs: Vfs,
    rt: tokio::runtime::Handle,
    inodes: Arc<Mutex<Inodes>>,
}

fn join(dir: &str, name: &OsStr) -> Option<String> {
    let n = name.to_str()?;
    Some(if dir.is_empty() {
        n.to_string()
    } else {
        format!("{dir}/{n}")
    })
}

fn time(ns: i64) -> SystemTime {
    if ns >= 0 {
        UNIX_EPOCH + Duration::from_nanos(ns as u64)
    } else {
        UNIX_EPOCH
    }
}

impl Mount {
    fn path(&self, ino: INodeNo) -> Option<String> {
        self.inodes.lock().unwrap().by_ino.get(&ino.0).cloned()
    }

    fn attr(&self, req: &Request, path: &str, a: &Attr) -> FileAttr {
        let ino = self.inodes.lock().unwrap().ino(path);
        let t = time(a.mtime_ns);
        FileAttr {
            ino: INodeNo(ino),
            size: a.size,
            blocks: a.size.div_ceil(512),
            atime: t,
            mtime: t,
            ctime: t,
            crtime: t,
            kind: if a.kind == Kind::Dir {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
            perm: (a.mode & 0o777) as u16,
            nlink: if a.kind == Kind::Dir { 2 } else { 1 },
            uid: req.uid(),
            gid: req.gid(),
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn err(e: &crate::vfs::VfsError) -> Errno {
        Errno::from_i32(e.errno())
    }
}

impl fuser::Filesystem for Mount {
    fn lookup(&self, req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let Some(path) = self.path(parent).and_then(|p| join(&p, name)) else {
            return reply.error(Errno::ENOENT);
        };
        match self.vfs.getattr(&path) {
            Some(a) => reply.entry(&TTL, &self.attr(req, &path, &a), Generation(0)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        let Some(path) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        match self.vfs.getattr(&path) {
            Some(a) => reply.attr(&TTL, &self.attr(req, &path, &a)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn setattr(
        &self,
        req: &Request,
        ino: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        _mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        let Some(path) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let (me, uid, gid) = (self.clone(), req.uid(), req.gid());
        self.rt.spawn(async move {
            if let Some(sz) = size {
                if let Err(e) = me.vfs.truncate(&path, sz).await {
                    return reply.error(Mount::err(&e));
                }
            }
            match me.vfs.getattr(&path) {
                Some(a) => {
                    let ino = me.inodes.lock().unwrap().ino(&path);
                    let t = time(a.mtime_ns);
                    reply.attr(
                        &TTL,
                        &FileAttr {
                            ino: INodeNo(ino),
                            size: a.size,
                            blocks: a.size.div_ceil(512),
                            atime: t,
                            mtime: t,
                            ctime: t,
                            crtime: t,
                            kind: if a.kind == Kind::Dir {
                                FileType::Directory
                            } else {
                                FileType::RegularFile
                            },
                            perm: (a.mode & 0o777) as u16,
                            nlink: 1,
                            uid,
                            gid,
                            rdev: 0,
                            blksize: 4096,
                            flags: 0,
                        },
                    )
                }
                None => reply.error(Errno::ENOENT),
            }
        });
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let Some(path) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let Some(list) = self.vfs.readdir(&path) else {
            return reply.error(Errno::ENOTDIR);
        };
        let mut all: Vec<(u64, FileType, String)> = vec![
            (ino.0, FileType::Directory, ".".into()),
            (1, FileType::Directory, "..".into()),
        ];
        {
            let mut inodes = self.inodes.lock().unwrap();
            for (name, a) in list {
                let child = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}/{name}")
                };
                let kind = if a.kind == Kind::Dir {
                    FileType::Directory
                } else {
                    FileType::RegularFile
                };
                all.push((inodes.ino(&child), kind, name));
            }
        }
        for (i, (n, kind, name)) in all.into_iter().enumerate().skip(offset as usize) {
            if reply.add(INodeNo(n), (i + 1) as u64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, reply: ReplyOpen) {
        let Some(path) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let me = self.clone();
        self.rt.spawn(async move {
            // the content is fetched now (and only now); failure is an error the caller sees
            let r = if flags.0 & libc::O_TRUNC != 0 {
                me.vfs.truncate(&path, 0).await
            } else {
                me.vfs.open(&path).await.map(|_| ())
            };
            match r {
                Ok(()) => reply.opened(FileHandle(0), FopenFlags::empty()),
                Err(e) => reply.error(Mount::err(&e)),
            }
        });
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let Some(path) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let vfs = self.vfs.clone();
        self.rt.spawn(async move {
            match vfs.read(&path, offset, size as usize).await {
                Ok(d) => reply.data(&d),
                Err(e) => reply.error(Mount::err(&e)),
            }
        });
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let Some(path) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let (vfs, data) = (self.vfs.clone(), data.to_vec());
        self.rt.spawn(async move {
            match vfs.write(&path, offset, &data).await {
                Ok(n) => reply.written(n as u32),
                Err(e) => reply.error(Mount::err(&e)),
            }
        });
    }

    fn create(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        let Some(path) = self.path(parent).and_then(|p| join(&p, name)) else {
            return reply.error(Errno::ENOENT);
        };
        match self.vfs.create(&path, mode) {
            Ok(()) => {
                let a = self.vfs.getattr(&path).expect("just created");
                reply.created(
                    &TTL,
                    &self.attr(req, &path, &a),
                    Generation(0),
                    FileHandle(0),
                    FopenFlags::empty(),
                );
            }
            Err(e) => reply.error(Mount::err(&e)),
        }
    }

    fn mkdir(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        let Some(path) = self.path(parent).and_then(|p| join(&p, name)) else {
            return reply.error(Errno::ENOENT);
        };
        let (me, uid, gid) = (self.clone(), req.uid(), req.gid());
        self.rt.spawn(async move {
            match me.vfs.mkdir(&path).await {
                Ok(()) => {
                    let ino = me.inodes.lock().unwrap().ino(&path);
                    let a = me.vfs.getattr(&path).unwrap_or(Attr {
                        kind: Kind::Dir,
                        size: 0,
                        mtime_ns: 0,
                        mode: 0o755,
                    });
                    let t = time(a.mtime_ns);
                    reply.entry(
                        &TTL,
                        &FileAttr {
                            ino: INodeNo(ino),
                            size: 0,
                            blocks: 0,
                            atime: t,
                            mtime: t,
                            ctime: t,
                            crtime: t,
                            kind: FileType::Directory,
                            perm: 0o755,
                            nlink: 2,
                            uid,
                            gid,
                            rdev: 0,
                            blksize: 4096,
                            flags: 0,
                        },
                        Generation(0),
                    )
                }
                Err(e) => reply.error(Mount::err(&e)),
            }
        });
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        self.remove(parent, name, reply);
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        self.remove(parent, name, reply);
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        _flags: fuser::RenameFlags,
        reply: ReplyEmpty,
    ) {
        let (Some(from), Some(to)) = (
            self.path(parent).and_then(|p| join(&p, name)),
            self.path(newparent).and_then(|p| join(&p, newname)),
        ) else {
            return reply.error(Errno::ENOENT);
        };
        let me = self.clone();
        self.rt.spawn(async move {
            match me.vfs.rename(&from, &to).await {
                Ok(()) => {
                    me.inodes.lock().unwrap().rename(&from, &to);
                    reply.ok()
                }
                Err(e) => reply.error(Mount::err(&e)),
            }
        });
    }

    fn flush(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        self.push(ino, reply);
    }

    fn fsync(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        self.push(ino, reply);
    }
}

impl Mount {
    fn remove(&self, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let Some(path) = self.path(parent).and_then(|p| join(&p, name)) else {
            return reply.error(Errno::ENOENT);
        };
        let vfs = self.vfs.clone();
        self.rt.spawn(async move {
            match vfs.remove(&path).await {
                Ok(()) => reply.ok(),
                Err(e) => reply.error(Mount::err(&e)),
            }
        });
    }

    /// On close/fsync: push what changed. When the computer is away the data stays safe in the
    /// cache and is pushed later, so closing the file does not fail.
    fn push(&self, ino: INodeNo, reply: ReplyEmpty) {
        let Some(path) = self.path(ino) else {
            return reply.ok();
        };
        let vfs = self.vfs.clone();
        self.rt.spawn(async move {
            let _ = vfs.flush(&path).await;
            reply.ok();
        });
    }
}

/// Mount the shared folder at `mountpoint`. Keep the returned session alive; dropping it unmounts.
pub fn mount(vfs: Vfs, mountpoint: &Path) -> std::io::Result<fuser::BackgroundSession> {
    mount_as(vfs, mountpoint, "link", None)
}

/// Like [`mount`], with the name the kernel lists the mount under (`fsname`, and `fuse.<subtype>` as its type), so
/// a program can find its own mounts in `/proc/self/mountinfo`.
pub fn mount_as(
    vfs: Vfs,
    mountpoint: &Path,
    fsname: &str,
    subtype: Option<&str>,
) -> std::io::Result<fuser::BackgroundSession> {
    let mut inodes = Inodes {
        by_ino: HashMap::new(),
        by_path: HashMap::new(),
        next: 2,
    };
    inodes.by_ino.insert(1, String::new());
    inodes.by_path.insert(String::new(), 1);
    let fs = Mount {
        vfs,
        rt: tokio::runtime::Handle::current(),
        inodes: Arc::new(Mutex::new(inodes)),
    };
    let mut cfg = Config::default();
    cfg.mount_options = vec![MountOption::FSName(fsname.into()), MountOption::NoSuid];
    if let Some(s) = subtype {
        cfg.mount_options.push(MountOption::Subtype(s.into()));
    }
    fuser::spawn_mount(fs, mountpoint, &cfg)
}
