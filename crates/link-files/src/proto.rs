// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! File protocol on the `fs` channel. One stream per request; messages are length-prefixed
//! (`link_core::msg`). Encoding is binary: `u8` tags, `u32`/`u64` big endian, strings as `u16` length + utf-8.

use std::fmt;

pub const CHANNEL: &str = "fs";
/// The channel the machine serves its own folder on, to a signed-in computer (the computer opens it; same messages as `fs`).
pub const MACHINE_CHANNEL: &str = "mfs";
/// Data is moved in pieces of this size.
pub const PIECE: usize = 256 * 1024;
/// Entries per Tree batch.
pub const BATCH: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

/// What a file looked like when seen. Used to notice that both sides changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Version {
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub kind: Kind,
    pub version: Version,
    pub mode: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    NotFound = 1,
    Exists = 2,
    /// Outside the shared folder, ignored, or otherwise off limits.
    Denied = 3,
    NotEmpty = 4,
    IsDir = 5,
    NotDir = 6,
    Io = 7,
    BadRequest = 8,
}

impl Code {
    fn from_u8(b: u8) -> Code {
        match b {
            1 => Code::NotFound,
            2 => Code::Exists,
            3 => Code::Denied,
            4 => Code::NotEmpty,
            5 => Code::IsDir,
            6 => Code::NotDir,
            8 => Code::BadRequest,
            _ => Code::Io,
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Code::NotFound => "not found",
            Code::Exists => "already exists",
            Code::Denied => "not allowed",
            Code::NotEmpty => "directory not empty",
            Code::IsDir => "is a directory",
            Code::NotDir => "not a directory",
            Code::Io => "i/o error on the computer",
            Code::BadRequest => "bad request",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Reply: `Batch`* then `End`.
    Tree,
    /// Reply: `Data`* then `End` (or `Err`). `len` of `u64::MAX` means to the end.
    Read {
        path: String,
        offset: u64,
        len: u64,
    },
    /// Followed by `Data`* and `End` from the sender. Reply: `Put` (or `Err`).
    Put {
        path: String,
        /// What the machine last knew; `None` = it believes the file does not exist.
        base: Option<Version>,
        mode: u32,
    },
    Mkdir {
        path: String,
    },
    /// A file or an empty directory.
    Remove {
        path: String,
    },
    Rename {
        from: String,
        to: String,
    },
    /// Long-lived: reply is a stream of `Changed` / `Gone`.
    Subscribe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Batch(Vec<Entry>),
    Data(Vec<u8>),
    End,
    /// Put result: where it landed. `conflict` is set when both sides had changed the file and
    /// the machine's copy was kept under another name (the computer's version stays in place).
    Put {
        entry: Entry,
        conflict: Option<String>,
    },
    Ok,
    Err(Code),
    Changed(Entry),
    Gone(String),
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn str(&mut self, s: &str) {
        self.0.extend_from_slice(&(s.len() as u16).to_be_bytes());
        self.0.extend_from_slice(s.as_bytes());
    }
    fn version(&mut self, v: &Version) {
        self.u64(v.size);
        self.u64(v.mtime_ns as u64);
    }
    fn entry(&mut self, e: &Entry) {
        self.str(&e.path);
        self.u8(u8::from(e.kind == Kind::Dir));
        self.version(&e.version);
        self.u32(e.mode);
    }
}

struct R<'a>(&'a [u8]);

impl R<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
    }
    fn str(&mut self) -> Option<String> {
        let n = self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))? as usize;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn version(&mut self) -> Option<Version> {
        Some(Version {
            size: self.u64()?,
            mtime_ns: self.u64()? as i64,
        })
    }
    fn entry(&mut self) -> Option<Entry> {
        Some(Entry {
            path: self.str()?,
            kind: if self.u8()? == 1 {
                Kind::Dir
            } else {
                Kind::File
            },
            version: self.version()?,
            mode: self.u32()?,
        })
    }
    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Request::Tree => w.u8(1),
            Request::Read { path, offset, len } => {
                w.u8(2);
                w.str(path);
                w.u64(*offset);
                w.u64(*len);
            }
            Request::Put { path, base, mode } => {
                w.u8(3);
                w.str(path);
                match base {
                    Some(v) => {
                        w.u8(1);
                        w.version(v);
                    }
                    None => w.u8(0),
                }
                w.u32(*mode);
            }
            Request::Mkdir { path } => {
                w.u8(4);
                w.str(path);
            }
            Request::Remove { path } => {
                w.u8(5);
                w.str(path);
            }
            Request::Rename { from, to } => {
                w.u8(6);
                w.str(from);
                w.str(to);
            }
            Request::Subscribe => w.u8(7),
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Option<Request> {
        let mut r = R(b);
        Some(match r.u8()? {
            1 => Request::Tree,
            2 => Request::Read {
                path: r.str()?,
                offset: r.u64()?,
                len: r.u64()?,
            },
            3 => Request::Put {
                path: r.str()?,
                base: if r.u8()? == 1 {
                    Some(r.version()?)
                } else {
                    None
                },
                mode: r.u32()?,
            },
            4 => Request::Mkdir { path: r.str()? },
            5 => Request::Remove { path: r.str()? },
            6 => Request::Rename {
                from: r.str()?,
                to: r.str()?,
            },
            7 => Request::Subscribe,
            _ => return None,
        })
    }
}

impl Reply {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Reply::Batch(es) => {
                w.u8(1);
                w.u32(es.len() as u32);
                for e in es {
                    w.entry(e);
                }
            }
            Reply::Data(d) => {
                w.u8(2);
                w.0.extend_from_slice(d);
            }
            Reply::End => w.u8(3),
            Reply::Put { entry, conflict } => {
                w.u8(4);
                w.entry(entry);
                match conflict {
                    Some(c) => {
                        w.u8(1);
                        w.str(c);
                    }
                    None => w.u8(0),
                }
            }
            Reply::Ok => w.u8(5),
            Reply::Err(c) => {
                w.u8(6);
                w.u8(*c as u8);
            }
            Reply::Changed(e) => {
                w.u8(7);
                w.entry(e);
            }
            Reply::Gone(p) => {
                w.u8(8);
                w.str(p);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Option<Reply> {
        let mut r = R(b);
        Some(match r.u8()? {
            1 => {
                let n = r.u32()?;
                let mut es = Vec::with_capacity(n.min(BATCH as u32) as usize);
                for _ in 0..n {
                    es.push(r.entry()?);
                }
                Reply::Batch(es)
            }
            2 => Reply::Data(r.rest()),
            3 => Reply::End,
            4 => Reply::Put {
                entry: r.entry()?,
                conflict: if r.u8()? == 1 { Some(r.str()?) } else { None },
            },
            5 => Reply::Ok,
            6 => Reply::Err(Code::from_u8(r.u8()?)),
            7 => Reply::Changed(r.entry()?),
            8 => Reply::Gone(r.str()?),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(p: &str) -> Entry {
        Entry {
            path: p.into(),
            kind: Kind::File,
            version: Version {
                size: 5,
                mtime_ns: -3,
            },
            mode: 0o644,
        }
    }

    #[test]
    fn requests_round_trip() {
        for r in [
            Request::Tree,
            Request::Read {
                path: "a/b".into(),
                offset: 9,
                len: u64::MAX,
            },
            Request::Put {
                path: "x".into(),
                base: Some(Version {
                    size: 1,
                    mtime_ns: 2,
                }),
                mode: 0o600,
            },
            Request::Put {
                path: "x".into(),
                base: None,
                mode: 0o600,
            },
            Request::Mkdir { path: "d".into() },
            Request::Remove { path: "d".into() },
            Request::Rename {
                from: "a".into(),
                to: "b".into(),
            },
            Request::Subscribe,
        ] {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
    }

    #[test]
    fn replies_round_trip() {
        for r in [
            Reply::Batch(vec![e("a"), e("b/c")]),
            Reply::Data(vec![1, 2, 3]),
            Reply::End,
            Reply::Put {
                entry: e("p"),
                conflict: Some("p (conflict)".into()),
            },
            Reply::Ok,
            Reply::Err(Code::Denied),
            Reply::Changed(e("z")),
            Reply::Gone("q".into()),
        ] {
            assert_eq!(Reply::decode(&r.encode()), Some(r));
        }
    }

    #[test]
    fn junk_does_not_decode() {
        assert_eq!(Request::decode(&[]), None);
        assert_eq!(Request::decode(&[2, 0, 5, b'a']), None);
        assert_eq!(Reply::decode(&[99]), None);
    }
}
