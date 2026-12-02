// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The shared folder as the only world the other side can see.
//!
//! Every path the machine sends is relative, normalised and checked here. A path that is
//! absolute, climbs with `..`, holds a NUL or leaves the folder through a symlink is refused. Names
//! matched by the ignore file (and `node_modules` by default) do not exist as far as the
//! other side can tell: not listed, not readable, not writable.

use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::proto::{Code, Entry, Kind, Version};

/// Name of the ignore file inside the shared folder (gitignore syntax).
pub const IGNORE_FILE: &str = ".linkignore";
/// Prefix of temporary files the service creates; never shown.
pub const TMP_PREFIX: &str = ".link-tmp-";

pub struct Root {
    path: PathBuf,
    canon: PathBuf,
    /// The folder is on NTFS: paths are judged by `crate::ntfs` (device names, streams, aliases, reparse points, letter case).
    ntfs: bool,
    /// Extra always-hidden lines (gitignore syntax, anchored at the folder) the owner of this side adds to [`ALWAYS_HIDDEN`].
    hidden: Vec<String>,
    ignore: std::sync::RwLock<Gitignore>,
}

/// Names that hold keys, passwords, tokens or browser sessions. They are hidden at any depth and
/// whatever the letter case (macOS volumes ignore case), before the person's `.linkignore` is
/// read, so a negation there (`!.aws/`) is the only way to show one.
pub const ALWAYS_HIDDEN: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".netrc",
    ".git-credentials",
    ".password-store",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".env*",
    "**/.docker/config.json",
    "**/.config/gcloud",
    // Windows: browser profiles, saved credentials and the user's registry hive
    "**/AppData/Local/Google/Chrome*",
    "**/AppData/Local/Chromium",
    "**/AppData/Local/BraveSoftware",
    "**/AppData/Local/Microsoft/Edge*",
    "**/AppData/Local/Microsoft/Credentials",
    "**/AppData/Roaming/Mozilla",
    "**/AppData/Roaming/Opera*",
    "**/AppData/Roaming/gnupg",
    "**/AppData/Roaming/Microsoft/Credentials",
    "**/AppData/Roaming/Microsoft/Protect",
    "**/AppData/Roaming/Microsoft/Vault",
    "NTUSER.DAT*",
    // browser profiles (cookies, saved logins)
    ".mozilla",
    ".librewolf",
    "**/.config/google-chrome*",
    "**/.config/chromium",
    "**/.config/BraveSoftware",
    "**/.config/microsoft-edge*",
    "**/.config/vivaldi*",
    "**/.config/opera*",
    "**/snap/firefox",
    "**/snap/chromium",
    // macOS
    "**/Library/Keychains",
    "**/Library/Safari",
    "**/Library/Cookies",
    "**/Library/Application Support/Google/Chrome*",
    "**/Library/Application Support/Chromium",
    "**/Library/Application Support/Firefox",
    "**/Library/Application Support/BraveSoftware",
    "**/Library/Application Support/Microsoft Edge*",
];

fn build_ignore(root: &Path, extra: &[String], ntfs: bool) -> Gitignore {
    let mut b = GitignoreBuilder::new(root);
    let _ = b.case_insensitive(true);
    for p in ALWAYS_HIDDEN {
        let _ = b.add_line(None, p);
    }
    for p in extra {
        let _ = b.add_line(None, p);
    }
    // NTFS does not tell `Node_Modules` from `node_modules`: on it every line is matched without regard to case
    let _ = b.case_insensitive(ntfs);
    let _ = b.add_line(None, "node_modules/");
    let _ = b.add_line(None, IGNORE_FILE);
    let _ = b.add_line(None, &format!("{TMP_PREFIX}*"));
    b.add(root.join(IGNORE_FILE));
    b.build().unwrap_or_else(|_| Gitignore::empty())
}

impl Root {
    pub fn open(path: &Path) -> std::io::Result<Root> {
        Root::open_hiding(path, Vec::new())
    }

    /// Like [`Root::open`], with more names hidden at any time the same way [`ALWAYS_HIDDEN`] are (the machine hides
    /// its own key and device list when it serves a folder that holds them).
    pub fn open_hiding(path: &Path, hidden: Vec<String>) -> std::io::Result<Root> {
        Root::open_for(path, hidden, cfg!(windows))
    }

    /// Like [`Root::open_hiding`], saying whether the folder is judged by the NTFS rules (`crate::ntfs`). `open_hiding` says yes on Windows
    /// and no elsewhere; this exists so the NTFS rules are tested everywhere.
    pub fn open_for(path: &Path, hidden: Vec<String>, ntfs: bool) -> std::io::Result<Root> {
        let canon = path.canonicalize()?;
        if !canon.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "not a folder",
            ));
        }
        Ok(Root {
            ignore: std::sync::RwLock::new(build_ignore(&canon, &hidden, ntfs)),
            ntfs,
            hidden,
            path: path.to_path_buf(),
            canon,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn canonical(&self) -> &Path {
        &self.canon
    }

    /// Re-read the ignore file (it changed).
    pub fn reload_ignore(&self) {
        *self.ignore.write().unwrap() = build_ignore(&self.canon, &self.hidden, self.ntfs);
    }

    /// Is this relative path (already validated) ignored, or inside an ignored directory?
    pub fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        let g = self.ignore.read().unwrap();
        g.matched_path_or_any_parents(Path::new(rel), is_dir)
            .is_ignore()
    }

    /// [`Root::resolve`], and on an NTFS folder the folders of the path held in place until the returned [`crate::ntfs::Pin`] is dropped
    /// (nothing is held on other folders). Keep the pin for as long as the path is used.
    pub fn resolve_pinned(
        &self,
        rel: &str,
        must_exist: bool,
    ) -> Result<(PathBuf, crate::ntfs::Pin), Code> {
        if self.ntfs {
            return crate::ntfs::resolve_pinned(self, &crate::ntfs::RealFs, rel, must_exist);
        }
        Ok((self.resolve(rel, must_exist)?, crate::ntfs::Pin::none()))
    }

    /// Open a resolved path for reading. On an NTFS folder a link is not followed and the open handle is asked whether it is one.
    pub fn open_read(&self, path: &Path) -> std::io::Result<std::fs::File> {
        if self.ntfs {
            crate::ntfs::open_read(path)
        } else {
            std::fs::File::open(path)
        }
    }

    /// What is at a resolved path (a link is refused on an NTFS folder, followed on the others, as before).
    pub fn stat(&self, path: &Path) -> std::io::Result<std::fs::Metadata> {
        if self.ntfs {
            crate::ntfs::stat(path)
        } else {
            std::fs::metadata(path)
        }
    }

    /// Validate a path from the other side and map it to a real path. `must_exist` false allows
    /// the last component to be missing (create, rename target).
    pub fn resolve(&self, rel: &str, must_exist: bool) -> Result<PathBuf, Code> {
        if self.ntfs {
            return crate::ntfs::resolve(self, &crate::ntfs::RealFs, rel, must_exist);
        }
        let rel = clean(rel)?;
        if rel.is_empty() {
            return Ok(self.canon.clone());
        }
        let full = self.canon.join(&rel);
        // The deepest existing part must resolve inside the folder (symlinks included).
        if self.is_ignored(&rel, full.is_dir()) {
            return Err(Code::Denied);
        }
        // Where the path really lands counts too: a link `keys -> .ssh` must not open what
        // `.ssh` hides.
        let landed = self.landing(&full)?;
        if !landed.is_empty() && landed != rel && self.is_ignored(&landed, full.is_dir()) {
            return Err(Code::Denied);
        }
        if must_exist && full.symlink_metadata().is_err() {
            return Err(Code::NotFound);
        }
        Ok(full)
    }

    /// Where a path really lands, relative to the folder (symlinks resolved; the last parts may be missing).
    fn landing(&self, full: &Path) -> Result<String, Code> {
        let mut probe = full.to_path_buf();
        while probe.symlink_metadata().is_err() {
            if !probe.pop() || probe == self.canon {
                break;
            }
        }
        let rest = full
            .strip_prefix(&probe)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let real = probe.canonicalize().map_err(|_| Code::NotFound)?;
        let inside = real.strip_prefix(&self.canon).map_err(|_| Code::Denied)?;
        let parts: Vec<&str> = inside
            .components()
            .chain(rest.components())
            .filter_map(|c| c.as_os_str().to_str())
            .collect();
        Ok(parts.join("/"))
    }

    /// May `from` be renamed to `to` (both already passed `resolve`)? A folder is refused when the move would
    /// show something it hides: renaming `.docker` to `x` must not turn the hidden `.docker/config.json` into
    /// an ordinary `x/config.json`. Works on where both really land, so a link to a folder counts as the folder.
    pub fn check_move(&self, from: &str, to: &str) -> Result<(), Code> {
        let old = self.landing(&self.canon.join(clean(from)?))?;
        let new = self.landing(&self.canon.join(clean(to)?))?;
        if old.is_empty() || new.is_empty() {
            return Err(Code::Denied);
        }
        let src = self.canon.join(&old);
        if !src.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        self.check_below(&src, &old, &new, 0)
    }

    fn check_below(&self, dir: &Path, old: &str, new: &str, depth: usize) -> Result<(), Code> {
        if depth > 64 {
            return Err(Code::Denied);
        }
        let rd = std::fs::read_dir(dir).map_err(|_| Code::Denied)?;
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().to_string();
            let (o, n) = (format!("{old}/{name}"), format!("{new}/{name}"));
            let md = e.path().symlink_metadata().map_err(|_| Code::Denied)?;
            let is_dir = md.is_dir();
            if self.is_ignored(&o, is_dir) && !self.is_ignored(&n, is_dir) {
                return Err(Code::Denied);
            }
            if is_dir {
                self.check_below(&e.path(), &o, &n, depth + 1)?;
            }
        }
        Ok(())
    }

    /// Entry for a relative path, or `None` when it is gone, ignored or escapes the folder.
    pub fn entry(&self, rel: &str) -> Option<Entry> {
        let full = self.resolve(rel, true).ok()?;
        let md = std::fs::metadata(&full).ok()?;
        Some(entry_from(&clean(rel).ok()?, &md))
    }

    /// Every visible entry below the root (not the root itself), directories before their contents.
    pub fn walk(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        self.walk_dir("", &mut out, 0);
        out
    }

    /// Everything below a directory (for a directory that just appeared).
    pub fn walk_below(&self, rel: &str) -> Vec<Entry> {
        let mut out = Vec::new();
        if let Ok(rel) = clean(rel) {
            self.walk_dir(&rel, &mut out, 0);
        }
        out
    }

    fn walk_dir(&self, rel: &str, out: &mut Vec<Entry>, depth: usize) {
        if depth > 64 {
            return;
        }
        let dir = if rel.is_empty() {
            self.canon.clone()
        } else {
            self.canon.join(rel)
        };
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            let child = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let Some(e) = self.entry(&child) else {
                continue;
            };
            let is_dir = e.kind == Kind::Dir;
            out.push(e);
            if is_dir {
                // a symlinked directory is listed but not walked into, so loops cannot happen
                let is_link = self
                    .canon
                    .join(&child)
                    .symlink_metadata()
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(true);
                if !is_link {
                    self.walk_dir(&child, out, depth + 1);
                }
            }
        }
    }
}

pub fn entry_from(rel: &str, md: &std::fs::Metadata) -> Entry {
    let mtime_ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        md.permissions().mode() & 0o7777
    };
    #[cfg(not(unix))]
    let mode = 0o644;
    Entry {
        path: rel.to_string(),
        kind: if md.is_dir() { Kind::Dir } else { Kind::File },
        version: Version {
            size: if md.is_dir() { 0 } else { md.len() },
            mtime_ns,
        },
        mode,
    }
}

/// Normalise a relative path from the other side: `a/b`, no `..`/empty parts, no NUL, no leading `/`.
pub fn clean(rel: &str) -> Result<String, Code> {
    if rel.contains('\0') || rel.contains('\\') {
        return Err(Code::Denied);
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(Code::Denied);
    }
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str().ok_or(Code::Denied)?.to_string()),
            Component::CurDir => {}
            _ => return Err(Code::Denied),
        }
    }
    Ok(parts.join("/"))
}

/// The first part of a cleaned relative path (`a/b/c`) that Windows cannot hold or reads as something else: a character it forbids (`: < > " | ? *`,
/// control characters; `:` would also name a hidden data stream of a file), a name ending in a dot or a space, or a device name
/// (`CON`, `NUL`, `COM1` ..., with or without an extension). Only Windows applies it; the answer is the same everywhere so it is tested everywhere.
pub fn windows_unsafe_component(rel: &str) -> Option<&str> {
    rel.split('/').find(|part| windows_unsafe_name(part))
}

fn windows_unsafe_name(name: &str) -> bool {
    if name.is_empty()
        || name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\'))
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return true;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let up = stem.to_uppercase();
    if matches!(
        up.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = up.chars();
    let (a, b, c, d) = (chars.next(), chars.next(), chars.next(), chars.next());
    chars.next().is_none()
        && matches!(
            (a, b, c),
            (Some('C'), Some('O'), Some('M')) | (Some('L'), Some('P'), Some('T'))
        )
        && matches!(d, Some('1'..='9' | '¹' | '²' | '³'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_refuses_what_it_cannot_hold_and_only_that() {
        for bad in [
            "a:b",
            "a:stream",
            "C:",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\\b",
            "x\u{1}y",
            "trailing.",
            "trailing ",
            "CON",
            "con",
            "NUL.txt",
            "Aux.tar.gz",
            "COM1",
            "lpt9.txt",
            "COM¹",
            "CONIN$",
            "con .txt",
        ] {
            assert_eq!(windows_unsafe_component(bad), Some(bad), "{bad:?}");
        }
        assert_eq!(windows_unsafe_component("ok/dir/a:b/c"), Some("a:b"));
        assert_eq!(windows_unsafe_component("ok/NUL/c"), Some("NUL"));
        for good in [
            "notes.txt",
            "dir/sub/file.rs",
            ".gitignore",
            "a b",
            "COM10",
            "COM0",
            "CONSOLE",
            "LPT",
            "CON-1",
            "console.log",
            "über/ñ.txt",
            "a.b.c",
            "x..y",
        ] {
            assert_eq!(windows_unsafe_component(good), None, "{good:?}");
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("link-root-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn escapes_are_refused() {
        let outer = tmp("escape");
        let share = outer.join("share");
        std::fs::create_dir_all(&share).unwrap();
        std::fs::write(outer.join("secret.txt"), "s").unwrap();
        std::fs::write(share.join("ok.txt"), "o").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outer.join("secret.txt"), share.join("link-out")).unwrap();
            std::os::unix::fs::symlink(&outer, share.join("dir-out")).unwrap();
            std::os::unix::fs::symlink("ok.txt", share.join("link-in")).unwrap();
        }
        let r = Root::open(&share).unwrap();
        for bad in [
            "../secret.txt",
            "a/../../secret.txt",
            "/etc/passwd",
            "..",
            "a\0b",
            "a\\b",
        ] {
            assert_eq!(r.resolve(bad, false), Err(Code::Denied), "{bad}");
        }
        #[cfg(unix)]
        {
            assert_eq!(r.resolve("link-out", true), Err(Code::Denied));
            assert_eq!(r.resolve("dir-out/secret.txt", true), Err(Code::Denied));
            assert_eq!(r.resolve("dir-out/new.txt", false), Err(Code::Denied));
            assert!(r.resolve("link-in", true).is_ok());
            let names: Vec<String> = r.walk().into_iter().map(|e| e.path).collect();
            assert!(!names.contains(&"link-out".to_string()), "{names:?}");
            assert!(!names.contains(&"dir-out".to_string()), "{names:?}");
            assert!(names.contains(&"ok.txt".to_string()));
        }
        assert!(r.resolve("ok.txt", true).is_ok());
        assert!(r.resolve("./ok.txt", true).is_ok());
    }

    #[test]
    fn ignored_paths_do_not_exist() {
        let d = tmp("ignore");
        std::fs::create_dir_all(d.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::write(d.join("src/a.rs"), "x").unwrap();
        std::fs::write(d.join("secret.env"), "x").unwrap();
        std::fs::write(d.join("keep.txt"), "x").unwrap();
        std::fs::write(d.join(IGNORE_FILE), "*.env\n").unwrap();
        let r = Root::open(&d).unwrap();
        let names: Vec<String> = r.walk().into_iter().map(|e| e.path).collect();
        assert_eq!(names, vec!["keep.txt", "src", "src/a.rs"]);
        for p in [
            "node_modules",
            "node_modules/pkg/index.js",
            "secret.env",
            IGNORE_FILE,
        ] {
            assert_eq!(r.resolve(p, true), Err(Code::Denied), "{p}");
            assert_eq!(r.resolve(p, false), Err(Code::Denied), "{p}");
        }
        assert!(r.entry("secret.env").is_none());
    }

    fn fake_home(name: &str) -> PathBuf {
        let d = tmp(name);
        std::fs::create_dir_all(d.join(".ssh")).unwrap();
        std::fs::create_dir_all(d.join(".aws")).unwrap();
        std::fs::create_dir_all(d.join("proj/.docker")).unwrap();
        std::fs::write(d.join(".ssh/id_ed25519"), "k").unwrap();
        std::fs::write(d.join(".aws/credentials"), "c").unwrap();
        std::fs::write(d.join("proj/.env"), "t").unwrap();
        std::fs::write(d.join("proj/.docker/config.json"), "t").unwrap();
        std::fs::write(d.join("notes.txt"), "n").unwrap();
        d
    }

    #[test]
    fn home_secrets_hidden() {
        let d = fake_home("home");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(".ssh", d.join("keys")).unwrap();
            std::os::unix::fs::symlink(".aws/credentials", d.join("k")).unwrap();
        }
        let r = Root::open(&d).unwrap();
        let names: Vec<String> = r.walk().into_iter().map(|e| e.path).collect();
        assert_eq!(
            names,
            vec!["notes.txt", "proj", "proj/.docker"],
            "{names:?}"
        );
        let mut bad = vec![
            ".ssh",
            ".ssh/id_ed25519",
            ".ssh/authorized_keys",
            ".aws",
            ".aws/credentials",
            "proj/.env",
            "proj/.docker/config.json",
            ".SSH/id_ed25519",
            ".Aws/credentials",
            "PROJ/.ENV",
        ];
        #[cfg(unix)]
        bad.extend(["keys", "keys/id_ed25519", "keys/new", "k"]);
        for p in bad {
            for must_exist in [true, false] {
                assert!(r.resolve(p, must_exist).is_err(), "{p} {must_exist}");
            }
            assert!(r.entry(p).is_none(), "{p}");
        }
        assert!(r.resolve("notes.txt", true).is_ok());
        assert!(r.resolve("proj/.docker", true).is_ok());
    }

    #[test]
    fn a_negation_shows_one_and_only_that_one() {
        let d = fake_home("negate");
        std::fs::write(d.join(IGNORE_FILE), "!.aws/\n").unwrap();
        let r = Root::open(&d).unwrap();
        assert!(r.resolve(".aws/credentials", true).is_ok());
        assert!(r.entry(".aws").is_some());
        assert!(r.resolve(".ssh/id_ed25519", true).is_err());
        assert!(r.resolve(".AWS/credentials", true).is_err());
    }

    #[test]
    fn a_folder_that_holds_a_hidden_path_cannot_be_moved_to_show_it() {
        let d = tmp("move");
        // one parent per multi-segment pattern
        for p in [
            ".docker/config.json",
            ".config/gcloud/creds.db",
            ".config/google-chrome/Default/Cookies",
            ".config/BraveSoftware/x",
            "snap/firefox/common/x",
            "Library/Keychains/login.keychain-db",
            "Library/Application Support/Firefox/Profiles/x",
            "Library/Safari/x",
        ] {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "secret").unwrap();
        }
        std::fs::create_dir_all(d.join("proj")).unwrap();
        std::fs::write(d.join("proj/.env"), "t").unwrap();
        std::fs::write(d.join("proj/a.txt"), "a").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(".", d.join("alias")).unwrap();
        let r = Root::open(&d).unwrap();
        for (from, to) in [
            (".docker", "d2"),
            (".config", "c2"),
            ("snap", "s2"),
            ("Library", "l2"),
            ("Library/Application Support", "as2"),
            (".docker", "proj/d2"),
            (".config/google-chrome", "chrome"),
        ] {
            assert_eq!(r.check_move(from, to), Err(Code::Denied), "{from} -> {to}");
        }
        #[cfg(unix)]
        assert_eq!(r.check_move("alias/.docker", "d3"), Err(Code::Denied));
        // moves that keep what is hidden hidden are fine, and so are plain ones
        assert_eq!(r.check_move("proj", "proj2"), Ok(()));
        assert_eq!(r.check_move("proj/a.txt", "b.txt"), Ok(()));
        assert_eq!(r.check_move("Library", "Library"), Ok(()));
    }
}
