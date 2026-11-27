// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What each paired computer may do here: the file `<config dir>/grants` (`docs/anyend.md`).
//!
//! One line per peer key, `<hex key> <flags> [<folder path>]`; flags are `-` or a comma list of `shell`, `ports`, `folder-rw`,
//! `folder-ro`. A peer with no line, or with a line that grants nothing, may do nothing. The path is the rest of the line.
//! This module only reads and writes the file (0600, beside then rename); whoever changes it holds the lock that keeps two writers apart.

use std::path::{Path, PathBuf};

use link_core::PublicKey;

/// The file's name in the config directory.
pub const FILE: &str = "grants";

/// A folder shared with one peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub read_only: bool,
}

/// Everything one peer may do. The default is nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    pub folder: Option<Folder>,
    /// `shell`, `run` and `cp` into this computer.
    pub shell: bool,
    pub ports: bool,
}

impl Grant {
    pub fn is_none(&self) -> bool {
        self.folder.is_none() && !self.shell && !self.ports
    }

    /// For `status`: "nothing", or "folder <path> (read-write), shell, ports".
    pub fn describe(&self) -> String {
        let mut v = Vec::new();
        if let Some(f) = &self.folder {
            v.push(format!(
                "folder {} ({})",
                f.path.display(),
                if f.read_only {
                    "read-only"
                } else {
                    "read-write"
                }
            ));
        }
        if self.shell {
            v.push("shell, run and copy".to_string());
        }
        if self.ports {
            v.push("ports".to_string());
        }
        if v.is_empty() {
            "nothing".to_string()
        } else {
            v.join(", ")
        }
    }

    fn line(&self, key: &PublicKey) -> String {
        let mut flags = Vec::new();
        if let Some(f) = &self.folder {
            flags.push(if f.read_only {
                "folder-ro"
            } else {
                "folder-rw"
            });
        }
        if self.shell {
            flags.push("shell");
        }
        if self.ports {
            flags.push("ports");
        }
        let flags = if flags.is_empty() {
            "-".to_string()
        } else {
            flags.join(",")
        };
        match &self.folder {
            Some(f) => format!("{key} {flags} {}\n", f.path.display()),
            None => format!("{key} {flags}\n"),
        }
    }

    fn parse(flags: &str, path: Option<&str>) -> Grant {
        let mut g = Grant::default();
        for f in flags.split(',') {
            match f {
                "shell" => g.shell = true,
                "ports" => g.ports = true,
                "folder-rw" | "folder-ro" => {
                    if let Some(p) = path.filter(|p| !p.is_empty()) {
                        g.folder = Some(Folder {
                            path: PathBuf::from(p),
                            read_only: f == "folder-ro",
                        });
                    }
                }
                _ => {} // unknown or "-": nothing (a newer file read by an older program grants less, never more)
            }
        }
        g
    }
}

/// Every line, in the file's order. A line that does not parse is skipped (it grants nothing).
pub fn read(path: &Path) -> Vec<(PublicKey, Grant)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, rest) = l.split_once(' ')?;
            let key = PublicKey::from_hex(k)?;
            let (flags, p) = match rest.split_once(' ') {
                Some((f, p)) => (f, Some(p)),
                None => (rest, None),
            };
            Some((key, Grant::parse(flags.trim(), p)))
        })
        .collect()
}

/// What `key` may do according to the file alone (the caller also asks whether it is still paired).
pub fn get(path: &Path, key: &PublicKey) -> Grant {
    read(path)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, g)| g)
        .unwrap_or_default()
}

/// Write the file: a line for each key that may do something. Beside, then renamed: a reader never sees half a file.
pub fn write(path: &Path, list: &[(PublicKey, Grant)]) -> std::io::Result<()> {
    let text: String = list
        .iter()
        .filter(|(_, g)| !g.is_none())
        .map(|(k, g)| g.line(k))
        .collect();
    let tmp = path.with_extension("new");
    link_core::keys::write_private(&tmp, text.as_bytes(), false)?;
    std::fs::rename(tmp, path)
}

/// Change what `key` may do: `f` gets the current grant. The caller holds the lock.
pub fn update(path: &Path, key: &PublicKey, f: impl FnOnce(&mut Grant)) -> std::io::Result<Grant> {
    let mut list = read(path);
    let at = match list.iter().position(|(k, _)| k == key) {
        Some(i) => i,
        None => {
            list.push((*key, Grant::default()));
            list.len() - 1
        }
    };
    f(&mut list[at].1);
    let now = list[at].1.clone();
    write(path, &list)?;
    Ok(now)
}

/// Drop a peer's line (it was unpaired). Nothing is written when there is none.
pub fn remove(path: &Path, key: &PublicKey) -> std::io::Result<()> {
    let list = read(path);
    if !list.iter().any(|(k, _)| k == key) {
        return Ok(());
    }
    let rest: Vec<_> = list.into_iter().filter(|(k, _)| k != key).collect();
    write(path, &rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One folder per test: tests run side by side, so none may share or remove another's.
    fn dir(test: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("link-grants-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn nothing_is_the_default_and_a_line_round_trips_with_spaces_in_the_path() {
        let d = dir("round-trip");
        let f = d.join(FILE);
        let (a, b) = (PublicKey([1; 32]), PublicKey([2; 32]));
        assert!(get(&f, &a).is_none(), "no file: nothing");
        update(&f, &a, |g| {
            g.folder = Some(Folder {
                path: "/home/me/my docs".into(),
                read_only: true,
            });
            g.shell = true;
        })
        .unwrap();
        update(&f, &b, |g| g.ports = true).unwrap();
        let got = get(&f, &a);
        assert_eq!(
            got.folder.as_ref().unwrap().path,
            PathBuf::from("/home/me/my docs")
        );
        assert!(got.folder.unwrap().read_only && got.shell && !got.ports);
        assert!(get(&f, &b).ports && get(&f, &b).folder.is_none());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // a grant taken back to nothing leaves no line
        update(&f, &b, |g| g.ports = false).unwrap();
        assert_eq!(read(&f).len(), 1);
        remove(&f, &a).unwrap();
        assert!(read(&f).is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn what_cannot_be_read_grants_nothing() {
        let d = dir("unreadable");
        let f = d.join(FILE);
        let k = PublicKey([3; 32]);
        std::fs::write(&f, format!("{k} folder-rw\n{k} future-flag\nnot a line\n")).unwrap();
        // a folder flag without its path, an unknown flag and a junk line: none grants anything
        assert!(read(&f).iter().all(|(_, g)| g.is_none()));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn status_words_say_what_is_on() {
        assert_eq!(Grant::default().describe(), "nothing");
        let g = Grant {
            folder: Some(Folder {
                path: "/x".into(),
                read_only: false,
            }),
            shell: true,
            ports: true,
        };
        assert_eq!(
            g.describe(),
            "folder /x (read-write), shell, run and copy, ports"
        );
    }
}
