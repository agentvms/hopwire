// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Wire messages of the `exec`, `shell` and `cp` channels. One stream per invocation; every message is one
//! `link_core::msg` message: a tag byte, then fields (`u32`/`u16` big endian, strings and byte blobs
//! length-prefixed). Only the computer opens these streams; the machine answers.

pub const EXEC: &str = "exec";
pub const SHELL: &str = "shell";
pub const CP: &str = "cp";

/// Largest piece of output or file data in one message.
pub const PIECE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    // computer -> machine
    /// `exec`: run this program with these arguments (never through a shell).
    Run {
        argv: Vec<String>,
    },
    Stdin(Vec<u8>),
    StdinEof,
    /// `shell`: open an interactive shell on a terminal of this size. `shell` empty = the login shell.
    ShellOpen {
        shell: String,
        term: String,
        rows: u16,
        cols: u16,
    },
    Input(Vec<u8>),
    Resize {
        rows: u16,
        cols: u16,
    },
    /// `cp`: the computer sends `tops` top-level items to `dest` on the machine.
    CpPut {
        dest: String,
        tops: u32,
    },
    /// `cp`: the machine sends these paths (folders only with `recursive`).
    CpGet {
        paths: Vec<String>,
        recursive: bool,
    },
    /// `cp` (sending side, both directions): what comes next.
    CpDir {
        rel: String,
        mode: u32,
    },
    CpFile {
        rel: String,
        size: u64,
        mode: u32,
    },
    CpData(Vec<u8>),
    CpFileEnd {
        sha256: [u8; 32],
    },
    /// What the sender is about to send: file count and bytes (for progress).
    CpPlan {
        files: u64,
        bytes: u64,
    },
    /// All items sent.
    CpEnd,
    // machine -> computer
    Started,
    /// The program could not start (`code` 127 not found, 126 not allowed) or the request was refused.
    Failed {
        code: i32,
        text: String,
    },
    Out(Vec<u8>),
    ErrOut(Vec<u8>),
    Exit {
        code: i32,
    },
    /// `cp` upload finished and verified on the machine.
    CpOk {
        files: u64,
        bytes: u64,
    },
}

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
}

struct R<'a>(&'a [u8]);
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        Some(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Msg::Run { argv } => {
                w.u8(1);
                w.u32(argv.len() as u32);
                for a in argv {
                    w.str(a);
                }
            }
            Msg::Stdin(b) => {
                w.u8(2);
                w.bytes(b);
            }
            Msg::StdinEof => w.u8(3),
            Msg::ShellOpen {
                shell,
                term,
                rows,
                cols,
            } => {
                w.u8(10);
                w.str(shell);
                w.str(term);
                w.u16(*rows);
                w.u16(*cols);
            }
            Msg::Input(b) => {
                w.u8(11);
                w.bytes(b);
            }
            Msg::Resize { rows, cols } => {
                w.u8(12);
                w.u16(*rows);
                w.u16(*cols);
            }
            Msg::CpPut { dest, tops } => {
                w.u8(20);
                w.str(dest);
                w.u32(*tops);
            }
            Msg::CpGet { paths, recursive } => {
                w.u8(21);
                w.u8(*recursive as u8);
                w.u32(paths.len() as u32);
                for p in paths {
                    w.str(p);
                }
            }
            Msg::CpDir { rel, mode } => {
                w.u8(22);
                w.str(rel);
                w.u32(*mode);
            }
            Msg::CpFile { rel, size, mode } => {
                w.u8(23);
                w.str(rel);
                w.u64(*size);
                w.u32(*mode);
            }
            Msg::CpData(b) => {
                w.u8(24);
                w.bytes(b);
            }
            Msg::CpFileEnd { sha256 } => {
                w.u8(25);
                w.0.extend_from_slice(sha256);
            }
            Msg::CpEnd => w.u8(26),
            Msg::CpPlan { files, bytes } => {
                w.u8(27);
                w.u64(*files);
                w.u64(*bytes);
            }
            Msg::Started => w.u8(101),
            Msg::Failed { code, text } => {
                w.u8(102);
                w.u32(*code as u32);
                w.str(text);
            }
            Msg::Out(b) => {
                w.u8(103);
                w.bytes(b);
            }
            Msg::ErrOut(b) => {
                w.u8(104);
                w.bytes(b);
            }
            Msg::Exit { code } => {
                w.u8(105);
                w.u32(*code as u32);
            }
            Msg::CpOk { files, bytes } => {
                w.u8(106);
                w.u64(*files);
                w.u64(*bytes);
            }
        }
        w.0
    }

    /// `None` for anything malformed or unknown: the caller ends the stream.
    pub fn decode(b: &[u8]) -> Option<Msg> {
        let mut r = R(b);
        let m = match r.u8()? {
            1 => {
                let n = r.u32()? as usize;
                if n > 65_536 {
                    return None;
                }
                let mut argv = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    argv.push(r.str()?);
                }
                Msg::Run { argv }
            }
            2 => Msg::Stdin(r.bytes()?),
            3 => Msg::StdinEof,
            10 => Msg::ShellOpen {
                shell: r.str()?,
                term: r.str()?,
                rows: r.u16()?,
                cols: r.u16()?,
            },
            11 => Msg::Input(r.bytes()?),
            12 => Msg::Resize {
                rows: r.u16()?,
                cols: r.u16()?,
            },
            20 => Msg::CpPut {
                dest: r.str()?,
                tops: r.u32()?,
            },
            21 => {
                let recursive = r.u8()? != 0;
                let n = r.u32()? as usize;
                if n > 65_536 {
                    return None;
                }
                let mut paths = Vec::new();
                for _ in 0..n {
                    paths.push(r.str()?);
                }
                Msg::CpGet { paths, recursive }
            }
            22 => Msg::CpDir {
                rel: r.str()?,
                mode: r.u32()?,
            },
            23 => Msg::CpFile {
                rel: r.str()?,
                size: r.u64()?,
                mode: r.u32()?,
            },
            24 => Msg::CpData(r.bytes()?),
            25 => Msg::CpFileEnd {
                sha256: r.take(32)?.try_into().ok()?,
            },
            26 => Msg::CpEnd,
            27 => Msg::CpPlan {
                files: r.u64()?,
                bytes: r.u64()?,
            },
            101 => Msg::Started,
            102 => Msg::Failed {
                code: r.u32()? as i32,
                text: r.str()?,
            },
            103 => Msg::Out(r.bytes()?),
            104 => Msg::ErrOut(r.bytes()?),
            105 => Msg::Exit {
                code: r.u32()? as i32,
            },
            106 => Msg::CpOk {
                files: r.u64()?,
                bytes: r.u64()?,
            },
            _ => return None,
        };
        Some(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_round_trips_and_garbage_is_refused() {
        let all = vec![
            Msg::Run {
                argv: vec!["a b".into(), "$(x);".into()],
            },
            Msg::Stdin(vec![1, 2, 3]),
            Msg::StdinEof,
            Msg::ShellOpen {
                shell: "/bin/sh".into(),
                term: "xterm".into(),
                rows: 24,
                cols: 80,
            },
            Msg::Input(b"ls\r".to_vec()),
            Msg::Resize { rows: 1, cols: 2 },
            Msg::CpPut {
                dest: "d".into(),
                tops: 2,
            },
            Msg::CpGet {
                paths: vec!["x".into()],
                recursive: true,
            },
            Msg::CpDir {
                rel: "a".into(),
                mode: 0o755,
            },
            Msg::CpFile {
                rel: "a/b".into(),
                size: 9,
                mode: 0o644,
            },
            Msg::CpData(vec![0; 10]),
            Msg::CpFileEnd { sha256: [7; 32] },
            Msg::CpEnd,
            Msg::CpPlan { files: 3, bytes: 4 },
            Msg::Started,
            Msg::Failed {
                code: 127,
                text: "nope".into(),
            },
            Msg::Out(vec![9]),
            Msg::ErrOut(vec![8]),
            Msg::Exit { code: -1 },
            Msg::CpOk { files: 1, bytes: 2 },
        ];
        for m in all {
            assert_eq!(Msg::decode(&m.encode()), Some(m.clone()), "{m:?}");
            let e = m.encode();
            if e.len() > 1 {
                assert_eq!(Msg::decode(&e[..e.len() - 1]), None, "short {m:?}");
            }
        }
        assert_eq!(Msg::decode(&[]), None);
        assert_eq!(Msg::decode(&[250]), None);
    }
}
