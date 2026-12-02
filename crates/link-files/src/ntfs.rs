// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The shared folder on NTFS: what `Root::resolve` does differently when the folder lives on a Windows volume.
//!
//! Windows reads a path as more than the names in it. A name can be a device (`NUL`, `COM1.txt`), a hidden data stream
//! (`file:stream`, `file::$DATA`), another spelling of a name that ends in dots or spaces (`.ssh.` is `.ssh`), an 8.3 alias
//! (`PROGRA~1` is `Program Files`), a different letter case, or a different letter that the volume's case table treats
//! as the same (`ſ` for `s`). A folder can also be a junction, a symbolic link or another reparse point, which leads
//! anywhere. So the other side's path is split here on `/` only, every part is looked at on its own, and the folder is
//! walked from its root one part at a time, refusing the first part that is a reparse point of any kind.
//!
//! This is logic over a small file-system trait (`Fs`), so the same code runs everywhere and is tested with a stand-in; only
//! Windows uses `RealFs` for a share. What is refused (every one answers `Denied`, whether or not it exists):
//!
//! * a part that is `..`, or holds a backslash or a NUL, or a path that starts with `/`; with them go `\\?\\`, `\\.\\`, `\\server\\share`
//!   and `C:\\` (a backslash or a colon is in each) and `//server/share` (a rooted path);
//! * a part with `< > : " | ? *` or a control character (`:` is a data stream; `::$DATA` and `name:stream` both hold one);
//! * a part that ends in a dot or a space;
//! * a device name, any letter case, with or without an extension or trailing spaces: `CON PRN AUX NUL CONIN$ CONOUT$`,
//!   `COM0..COM9`, `LPT0..LPT9` and the superscript digits `COM¹ COM² COM³` (the part before the first dot decides, so
//!   `con.txt.bak` is refused too: Windows opens the console for it);
//! * an NTFS system file name (`$MFT`, `$Extend`, `$Recycle.Bin`, `System Volume Information`);
//! * a part that has the shape of an 8.3 alias (`NAME~1`, `PROGRA~1.TXT`) unless the folder it is in lists exactly that
//!   name as a real one (an alias is never listed; a name made up in the same shape is refused rather than guessed at);
//! * any part that exists as a reparse point (junction, symbolic link, mount point, cloud placeholder, ...), on the way or at the end.
//!
//! Letter case: the ignore list is matched without regard to case (`.SSH`, `Node_Modules`, `.LinkIgnore`), and after the
//! letters that NTFS upper-cases to a plain ASCII letter are folded (`ſ`, `ı`), so a hidden name has no other spelling.
//!
//! Last check: the deepest part that exists must really land inside the folder (`Fs::real`, a canonical path), so a link that
//! the attributes did not show is still refused.
//!
//! Between the check and the use: `resolve_pinned` holds the share's root and every existing folder above the last part open (on Windows
//! without `FILE_SHARE_DELETE`, so no one can rename, replace or delete them) until its `Pin` is dropped, judging each again through the
//! open handle; the last part is opened by `open_read` without following a link and the open handle is asked whether it is a reparse point.
//! Checked here with a stand-in that models the sharing rules and, for the last part, a real symbolic link; the real Windows behaviour is
//! checked on a Windows computer. The Unix check has no such holding (it is unchanged).

use std::io;
use std::path::{Path, PathBuf};

use crate::proto::Code;
use crate::root::Root;

/// What a path is, as far as the check cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub dir: bool,
    /// A junction, symbolic link, mount point or any other reparse point (never followed).
    pub reparse: bool,
}

/// The file system questions the check asks.
pub trait Fs {
    /// What is at `path`, looking at the entry itself and never following a link; `None` when there is nothing.
    fn lookup(&self, path: &Path) -> io::Result<Option<Found>>;
    /// Does the folder's listing hold exactly this name, ignoring letter case? (A listing gives long names, never 8.3 aliases.)
    fn lists(&self, dir: &Path, name: &str) -> bool;
    /// Where the path really lands once every link is followed (the last check, for a link the attributes did not show).
    fn real(&self, path: &Path) -> io::Result<PathBuf>;
    /// Hold a folder in place: open it without following a link, refuse it when it is a reparse point or not a folder, and keep it
    /// open (on Windows without `FILE_SHARE_DELETE`, so no one can rename, replace or delete it, or what is above it, while it is held).
    fn pin(&self, dir: &Path) -> io::Result<Pinned>;
}

/// What holds a folder in place; dropping it lets go.
pub type Pinned = Box<dyn Send>;

/// The folders of a validated path held in place until it is dropped. Keep it for as long as the path is used.
#[derive(Default)]
pub struct Pin(Vec<Pinned>);

impl Pin {
    /// Nothing held (a folder that is not judged by the NTFS rules).
    pub fn none() -> Pin {
        Pin(Vec::new())
    }

    /// How many folders are held.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The real file system.
pub struct RealFs;

impl Fs for RealFs {
    fn lookup(&self, path: &Path) -> io::Result<Option<Found>> {
        match std::fs::symlink_metadata(path) {
            Ok(md) => Ok(Some(Found {
                dir: md.is_dir(),
                reparse: is_reparse(&md),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn real(&self, path: &Path) -> io::Result<PathBuf> {
        path.canonicalize()
    }

    fn pin(&self, dir: &Path) -> io::Result<Pinned> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            const FILE_SHARE_WRITE: u32 = 2;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // no FILE_SHARE_DELETE: while this handle is open the folder cannot be renamed, replaced or deleted
            o.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
            o.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
        }
        let f = o.open(dir)?;
        let md = f.metadata()?;
        if is_reparse(&md) || !md.is_dir() {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        Ok(Box::new(f))
    }

    fn lists(&self, dir: &Path, name: &str) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return false;
        };
        rd.filter_map(Result::ok).any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
    }
}

/// Open a file of the folder for reading, bound to what is opened: a link is not followed (`FILE_FLAG_OPEN_REPARSE_POINT`; `O_NOFOLLOW`
/// elsewhere) and the open handle is asked whether it is one, so a file swapped for a link after the check is refused.
pub fn open_read(path: &Path) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        o.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    let f = o.open(path)?;
    if is_reparse(&f.metadata()?) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(f)
}

/// What is at `path`, never following a link; a link or other reparse point is refused.
pub fn stat(path: &Path) -> io::Result<std::fs::Metadata> {
    let md = std::fs::symlink_metadata(path)?;
    if is_reparse(&md) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(md)
}

/// Is this entry a reparse point? On Windows the attribute says so; elsewhere a symbolic link is the same thing.
fn is_reparse(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// Names NTFS keeps for itself.
const SYSTEM_NAMES: &[&str] = &[
    "$mft",
    "$mftmirr",
    "$logfile",
    "$volume",
    "$attrdef",
    "$bitmap",
    "$boot",
    "$badclus",
    "$secure",
    "$upcase",
    "$extend",
    "$quota",
    "$objid",
    "$reparse",
    "$txfs",
    "$recycle.bin",
    "system volume information",
];

/// Why a single part of a path is refused for reasons that need no look at the disk, or `None`.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Some("not a name");
    }
    if name.chars().any(|c| c < ' ') {
        return Some("a control character");
    }
    if name.contains(':') {
        return Some("a colon (a drive or a data stream)");
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*' | '\\' | '/'))
    {
        return Some("a character Windows does not allow in a name");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("a trailing dot or space");
    }
    if is_device(name) {
        return Some("a device name");
    }
    if SYSTEM_NAMES.contains(&name.to_lowercase().as_str()) {
        return Some("a Windows system name");
    }
    None
}

/// `CON`, `com1.txt`, `NUL .x`: the part before the first dot, without trailing spaces, names a device.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let up = stem.to_uppercase();
    if matches!(
        up.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    let mut chars = up.chars();
    let (a, b, c, d, rest) = (
        chars.next(),
        chars.next(),
        chars.next(),
        chars.next(),
        chars.next(),
    );
    rest.is_none()
        && matches!(
            (a, b, c),
            (Some('C'), Some('O'), Some('M')) | (Some('L'), Some('P'), Some('T'))
        )
        && matches!(d, Some('0'..='9' | '¹' | '²' | '³'))
}

/// Does the name have the shape of an 8.3 alias: one to six characters, `~`, digits, and an optional extension of up to three?
pub fn looks_like_short_name(name: &str) -> bool {
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) => (b, Some(e)),
        None => (name, None),
    };
    if ext.is_some_and(|e| e.chars().count() > 3 || e.contains('.')) {
        return false;
    }
    let Some((head, digits)) = base.rsplit_once('~') else {
        return false;
    };
    let n = head.chars().count();
    (1..=6).contains(&n)
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && !head.contains('.')
}

/// The text the ignore list is matched against: letters the volume treats as an ASCII letter in a different shape become that letter.
pub fn fold(rel: &str) -> String {
    rel.chars()
        .map(|c| {
            if c.is_ascii() {
                c
            } else {
                let mut up = c.to_uppercase();
                match (up.next(), up.next()) {
                    (Some(u), None) if u.is_ascii() => u,
                    _ => c,
                }
            }
        })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Split the other side's path on `/`. `Err` for anything that is not a plain relative path.
pub fn parts(rel: &str) -> Result<Vec<&str>, Code> {
    if rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(Code::Denied);
    }
    let mut out = Vec::new();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => return Err(Code::Denied),
            p => out.push(p),
        }
    }
    Ok(out)
}

/// Does the deepest existing part of `path` really land inside the folder? Compared by parts, without regard to letter case.
fn landed_inside(root: &Root, fs: &dyn Fs, path: &Path) -> bool {
    let mut probe = path.to_path_buf();
    while probe != root.canonical() {
        match fs.lookup(&probe) {
            Ok(Some(_)) => break,
            Ok(None) => {
                if !probe.pop() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    let Ok(real) = fs.real(&probe) else {
        return false;
    };
    let base: Vec<String> = root
        .canonical()
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let got: Vec<String> = real
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    got.len() >= base.len() && got[..base.len()] == base[..]
}

/// The NTFS `Root::resolve`: validate `rel`, walk it from the folder's root, and return the path (the same as the Unix one returns).
pub fn resolve(root: &Root, fs: &dyn Fs, rel: &str, must_exist: bool) -> Result<PathBuf, Code> {
    resolve_pinned(root, fs, rel, must_exist).map(|(p, _)| p)
}

/// [`resolve`], and the folders on the way (the folder's root and every existing folder above the last part) held in place in the returned
/// [`Pin`]: each is looked at, then opened without following a link and judged again through the open handle, and stays open. Keep the
/// `Pin` for as long as the path is used; until then no one can swap a folder of the path for a link to somewhere else.
pub fn resolve_pinned(
    root: &Root,
    fs: &dyn Fs,
    rel: &str,
    must_exist: bool,
) -> Result<(PathBuf, Pin), Code> {
    let parts = parts(rel)?;
    if parts.is_empty() {
        return Ok((root.canonical().to_path_buf(), Pin::none()));
    }
    let mut pin = Pin::none();
    pin.0
        .push(fs.pin(root.canonical()).map_err(|_| Code::Denied)?);
    // every part is judged first, so what is refused is refused whether or not the folder has it
    for p in &parts {
        if name_problem(p).is_some() {
            return Err(Code::Denied);
        }
    }
    let mut cur = root.canonical().to_path_buf();
    let mut exists = true;
    let mut is_dir = true;
    // a folder on the way that is not there: nothing could hold it, so no path is handed out for it (see below)
    let mut missing_on_the_way = false;
    for (i, name) in parts.iter().enumerate() {
        if looks_like_short_name(name) && !(exists && fs.lists(&cur, name)) {
            return Err(Code::Denied);
        }
        cur.push(name);
        if !exists {
            if i + 1 < parts.len() {
                missing_on_the_way = true;
            }
            continue;
        }
        match fs.lookup(&cur).map_err(|_| Code::Denied)? {
            Some(f) => {
                if f.reparse {
                    return Err(Code::Denied);
                }
                is_dir = f.dir;
                if i + 1 < parts.len() {
                    if !f.dir {
                        return Err(Code::NotDir);
                    }
                    pin.0.push(fs.pin(&cur).map_err(|_| Code::Denied)?);
                }
            }
            None => {
                exists = false;
                is_dir = false;
                if i + 1 < parts.len() {
                    missing_on_the_way = true;
                }
            }
        }
    }
    // Belt and braces: whatever the attributes said, the deepest part that exists must really land inside the folder
    // (a link the attribute check did not show, on a file system that reports links in its own way).
    if !landed_inside(root, fs, &cur) {
        return Err(Code::Denied);
    }
    let rel_clean = fold(&parts.join("/"));
    if root.is_ignored(&rel_clean, is_dir) {
        return Err(Code::Denied);
    }
    if must_exist && !exists {
        return Err(Code::NotFound);
    }
    // A folder on the way that is missing cannot be held, so a link made at that name before the caller uses the path would be
    // followed out of the share. No operation here creates a folder on the way (mkdir and put need the parent to be there), so the
    // answer is the one they would give anyway: not found.
    if missing_on_the_way {
        return Err(Code::NotFound);
    }
    Ok((cur, pin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A folder tree that is not on disk: path (in lower case, as NTFS compares) -> what it is.
    #[derive(Default)]
    struct Fake {
        m: HashMap<String, Found>,
        /// The folders held open right now (what a Windows handle without delete sharing does).
        pins: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        root: String,
    }

    /// A held folder; dropping it lets go.
    struct Held(std::sync::Arc<std::sync::Mutex<Vec<String>>>, String);

    impl Drop for Held {
        fn drop(&mut self) {
            let mut v = self.0.lock().unwrap();
            if let Some(i) = v.iter().position(|k| *k == self.1) {
                v.remove(i);
            }
        }
    }

    fn key(p: &Path) -> String {
        p.to_string_lossy().to_lowercase()
    }

    impl Fake {
        fn add(&mut self, root: &Root, rel: &str, dir: bool, reparse: bool) {
            let mut p = root.canonical().to_path_buf();
            for part in rel.split('/') {
                p.push(part);
            }
            self.m.insert(key(&p), Found { dir, reparse });
        }

        /// Rename or replace a folder, as a process on the same computer would: Windows refuses it while the folder, or anything inside it,
        /// is held open without delete sharing.
        fn swap(&self, root: &Root, rel: &str) -> Result<(), ()> {
            let mut p = root.canonical().to_path_buf();
            for part in rel.split('/') {
                p.push(part);
            }
            let k = key(&p);
            let held = self.pins.lock().unwrap().iter().any(|h| {
                *h == k || h.starts_with(&format!("{k}/")) || h.starts_with(&format!("{k}\\"))
            });
            if held {
                Err(())
            } else {
                Ok(())
            }
        }
    }

    impl Fs for Fake {
        fn lookup(&self, path: &Path) -> io::Result<Option<Found>> {
            Ok(self.m.get(&key(path)).copied())
        }
        fn lists(&self, dir: &Path, name: &str) -> bool {
            self.m.contains_key(&key(&dir.join(name)))
        }
        fn pin(&self, dir: &Path) -> io::Result<Pinned> {
            // what a swap between the look and the open does: the folder turns into a link
            let ok =
                key(dir) == self.root || self.m.get(&key(dir)).is_some_and(|f| f.dir && !f.reparse);
            if !ok {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            self.pins.lock().unwrap().push(key(dir));
            Ok(Box::new(Held(self.pins.clone(), key(dir))))
        }
        fn real(&self, path: &Path) -> io::Result<PathBuf> {
            // an entry the test says "lands outside" (see `hidden_link`) is mapped away from the folder
            if key(path).contains("hidden_link") {
                return Ok(PathBuf::from("/elsewhere"));
            }
            Ok(path.to_path_buf())
        }
    }

    fn root(name: &str) -> Root {
        let d = std::env::temp_dir().join(format!("link-ntfs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Root::open_for(&d, Vec::new(), true).unwrap()
    }

    fn world(r: &Root) -> Fake {
        let mut f = Fake {
            root: key(r.canonical()),
            ..Fake::default()
        };
        f.add(r, "docs", true, false);
        f.add(r, "docs/a.txt", false, false);
        f.add(r, "notes.txt", false, false);
        f.add(r, "Program Files", true, false);
        f.add(r, "junction", true, true);
        f.add(r, "junction/inside.txt", false, false);
        f.add(r, "symlink.txt", false, true);
        f.add(r, "über", true, false);
        f.add(r, "a.b.c", false, false);
        f.add(r, "x..y", false, false);
        f.add(r, "console.log", false, false);
        f.add(r, "COM10", false, false);
        f.add(r, "node_modules", true, false);
        f.add(r, ".ssh", true, false);
        f.add(r, "REAL~1", false, false); // a real long name that happens to have the shape
        f
    }

    fn is(r: &Root, f: &Fake, rel: &str, must_exist: bool) -> Result<PathBuf, Code> {
        resolve(r, f, rel, must_exist)
    }

    #[test]
    fn plain_names_resolve_whatever_their_case() {
        let r = root("plain");
        let f = world(&r);
        for ok in [
            "notes.txt",
            "NOTES.TXT",
            "docs/a.txt",
            "Docs/A.TXT",
            "./docs/./a.txt",
            "über",
            "über/new.txt",
            "a.b.c",
            "x..y",
            "console.log",
            "COM10",
            "CONSOLE",
            "LPT",
            "docs//a.txt",
            "Program Files",
            "REAL~1",
            "real~1",
        ] {
            assert!(is(&r, &f, ok, false).is_ok(), "{ok}");
        }
        assert_eq!(is(&r, &f, "", true).unwrap(), r.canonical());
        assert_eq!(
            is(&r, &f, "docs/a.txt", true).unwrap(),
            r.canonical().join("docs").join("a.txt")
        );
        assert_eq!(is(&r, &f, "docs/missing.txt", true), Err(Code::NotFound));
        assert!(is(&r, &f, "docs/missing.txt", false).is_ok());
        assert_eq!(is(&r, &f, "notes.txt/inside", false), Err(Code::NotDir));
    }

    #[test]
    fn a_path_that_is_not_a_plain_relative_one_is_refused() {
        let r = root("paths");
        let f = world(&r);
        for bad in [
            "..",
            "../x",
            "docs/../../x",
            "a/..",
            "/etc",
            "/notes.txt",
            "//server/share/x",
            "\\notes.txt",
            "docs\\a.txt",
            "\\\\?\\C:\\x",
            "\\\\.\\PhysicalDrive0",
            "\\\\server\\share\\x",
            "C:\\Windows",
            "C:/Windows",
            "C:",
            "c:x",
            "a\0b",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
            assert_eq!(is(&r, &f, bad, true), Err(Code::Denied), "{bad:?}");
        }
    }

    #[test]
    fn device_names_are_refused_in_every_spelling() {
        let r = root("devices");
        let f = world(&r);
        for bad in [
            "CON",
            "con",
            "Con",
            "PRN",
            "AUX",
            "NUL",
            "nul",
            "CONIN$",
            "conout$",
            "COM0",
            "COM1",
            "com9",
            "LPT0",
            "LPT1",
            "lpt9",
            "COM¹",
            "COM²",
            "LPT³",
            "NUL.txt",
            "con.txt.bak",
            "Aux.tar.gz",
            "COM1.x",
            "nul .txt",
            "CON  ",
            "docs/NUL",
            "docs/com3.log",
            "CLOCK$",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
            assert_eq!(is(&r, &f, bad, true), Err(Code::Denied), "{bad:?}");
        }
    }

    #[test]
    fn data_streams_and_forbidden_characters_are_refused() {
        let r = root("streams");
        let f = world(&r);
        for bad in [
            "notes.txt:stream",
            "notes.txt::$DATA",
            "notes.txt:stream:$DATA",
            "docs::$INDEX_ALLOCATION",
            "docs:$I30:$INDEX_ALLOCATION",
            ":x",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "x\u{1}y",
            "x\ty",
            "x\ny",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
        }
    }

    #[test]
    fn trailing_dots_and_spaces_are_refused() {
        let r = root("trailing");
        let f = world(&r);
        for bad in [
            "notes.txt.",
            "notes.txt ",
            "notes.txt. .",
            "docs.",
            "docs /a.txt".trim_end_matches("/a.txt"),
            ".ssh.",
            ".ssh ",
            ".ssh. ",
            "docs/a.txt.",
            "...",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
        }
        assert!(is(&r, &f, "x..y", false).is_ok());
    }

    #[test]
    fn short_names_are_refused_unless_they_are_the_real_name() {
        let r = root("short");
        let f = world(&r);
        for bad in [
            "PROGRA~1",
            "progra~1",
            "PROGRA~1/x.dll",
            "docs/PROGRA~2",
            "DOCUME~1",
            "NOTES~1.TXT",
            "A~1",
            "ABCDEF~12",
            "ABCDEF~1.TX",
            "REAL~2",
            "docs/REAL~1",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
            assert_eq!(is(&r, &f, bad, true), Err(Code::Denied), "{bad:?}");
        }
        for not_short in [
            "ABCDEFG~1",
            "a~b",
            "~1",
            "a~1.long",
            "x~1.a.b",
            "tilde~",
            "a b~1x",
        ] {
            assert!(!looks_like_short_name(not_short), "{not_short}");
        }
        for short in [
            "PROGRA~1",
            "A~1",
            "ABCDEF~99",
            "NOTES~1.TXT",
            "X~1.A",
            "é~1",
        ] {
            assert!(looks_like_short_name(short), "{short}");
        }
        // the same shape that the folder really lists is a real name
        assert!(is(&r, &f, "REAL~1", true).is_ok());
    }

    #[test]
    fn a_link_the_attributes_did_not_show_is_refused_by_where_it_lands() {
        let r = root("landing");
        let mut f = world(&r);
        f.add(&r, "hidden_link", true, false);
        f.add(&r, "hidden_link/x.txt", false, false);
        for bad in ["hidden_link", "hidden_link/x.txt", "hidden_link/new.txt"] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
        }
        assert!(is(&r, &f, "docs/a.txt", true).is_ok());
    }

    #[test]
    fn the_folders_of_a_path_stay_held_so_a_swap_cannot_happen_between_the_check_and_the_use() {
        let r = root("pin");
        let f = world(&r);
        let (p, pin) = resolve_pinned(&r, &f, "docs/a.txt", true).unwrap();
        assert!(p.ends_with("a.txt"));
        // the root and "docs" are held, the file is not (it is opened without following a link, see `open_read`)
        assert_eq!(pin.len(), 2);
        // a process on the same computer cannot rename or replace the folder (or the root) while the path is in use
        assert_eq!(f.swap(&r, "docs"), Err(()));
        assert_eq!(f.swap(&r, "docs/a.txt"), Ok(()));
        // a path in a folder that is not held is open to a swap, and the pin guards exactly the path that was resolved
        assert_eq!(f.swap(&r, "über"), Ok(()));
        drop(pin);
        assert_eq!(f.swap(&r, "docs"), Ok(()));
        // a folder that is not what the walk saw when it is opened (swapped for a link in between) is refused
        let mut g = world(&r);
        g.add(&r, "swapped", true, true);
        g.add(&r, "swapped/x.txt", false, false);
        assert_eq!(
            resolve_pinned(&r, &g, "swapped/x.txt", true).map(|_| ()),
            Err(Code::Denied)
        );
        // a path of the top folder holds nothing but needs nothing
        let (_, none) = resolve_pinned(&r, &f, "", false).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn a_missing_folder_on_the_way_is_not_handed_out_because_it_cannot_be_held() {
        let r = root("missing-mid");
        let f = world(&r);
        // "docs/new" is not there: a link made at that name between the check and the create would send the write out of the share
        for p in ["docs/new/x.txt", "docs/new/deeper/x.txt", "nothing/x.txt"] {
            assert_eq!(
                resolve_pinned(&r, &f, p, false).map(|_| ()),
                Err(Code::NotFound),
                "{p:?}"
            );
        }
        // a missing last part under a held folder is still fine: its parent is held
        let (p, pin) = resolve_pinned(&r, &f, "docs/new.txt", false).unwrap();
        assert!(p.ends_with("new.txt"));
        assert_eq!(pin.len(), 2);
        // what is refused stays refused first, whether or not the folder has it
        assert_eq!(
            resolve_pinned(&r, &f, "docs/con/x.txt", false).map(|_| ()),
            Err(Code::Denied)
        );
    }

    #[test]
    fn a_link_made_at_a_missing_folder_after_the_check_is_never_followed() {
        let d = std::env::temp_dir().join(format!("link-ntfs-mid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let outside =
            std::env::temp_dir().join(format!("link-ntfs-mid-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        let r = Root::open_for(&d, Vec::new(), true).unwrap();
        // before the link exists the answer is already "not found", so there is no path to use afterwards
        assert_eq!(
            r.resolve_pinned("sub/gap/file", false).map(|_| ()),
            Err(Code::NotFound)
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, d.join("sub/gap")).unwrap();
            assert!(r.resolve_pinned("sub/gap/file", false).is_err());
        }
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_file_swapped_for_a_link_after_the_check_is_not_opened() {
        let d = std::env::temp_dir().join(format!("link-ntfs-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let outside =
            std::env::temp_dir().join(format!("link-ntfs-outside-{}", std::process::id()));
        std::fs::write(&outside, "outside").unwrap();
        std::fs::write(d.join("sub/file"), "inside").unwrap();
        let r = Root::open_for(&d, Vec::new(), true).unwrap();
        let (p, _pin) = r.resolve_pinned("sub/file", true).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut r.open_read(&p).unwrap(), &mut text).unwrap();
        assert_eq!(text, "inside");
        #[cfg(unix)]
        {
            // between the check and the open the file becomes a link to something outside
            std::fs::remove_file(&p).unwrap();
            std::os::unix::fs::symlink(&outside, &p).unwrap();
            assert!(r.open_read(&p).is_err());
            assert!(r.stat(&p).is_err());
            assert!(r.resolve_pinned("sub/file", true).is_err());
        }
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&outside);
    }

    #[test]
    fn reparse_points_are_refused_on_the_way_and_at_the_end() {
        let r = root("reparse");
        let f = world(&r);
        for bad in [
            "junction",
            "junction/inside.txt",
            "junction/new.txt",
            "junction/deeper/new.txt",
            "symlink.txt",
            "Junction",
            "JUNCTION/inside.txt",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
        }
        assert_eq!(is(&r, &f, "symlink.txt", true), Err(Code::Denied));
    }

    #[test]
    fn ntfs_system_names_are_refused() {
        let r = root("system");
        let f = world(&r);
        for bad in [
            "$MFT",
            "$mft",
            "$Extend",
            "$Extend/$RmMetadata",
            "$Recycle.Bin",
            "System Volume Information",
            "docs/$LogFile",
            "$BOOT",
        ] {
            assert_eq!(is(&r, &f, bad, false), Err(Code::Denied), "{bad:?}");
        }
        assert!(is(&r, &f, "$notes", false).is_ok());
    }

    #[test]
    fn the_ignore_list_has_no_other_spelling() {
        let r = root("ignore");
        let f = world(&r);
        for hidden in [
            "node_modules",
            "Node_Modules",
            "NODE_MODULES/pkg/index.js",
            ".ssh",
            ".SSH/id_ed25519",
            ".Ssh",
            ".ſsh/id_ed25519", // long s: NTFS upper-cases it to S
            ".ssh/ĸ",          // anything below a hidden folder
            ".linkignore",
            ".LinkIgnore",
            ".LINK-TMP-1",
            "dir/.link-tmp-x",
            ".gıt-credentıals", // dotless i upper-cases to I
            ".ENV",
            "proj/.Env.local",
        ] {
            assert_eq!(is(&r, &f, hidden, false), Err(Code::Denied), "{hidden:?}");
        }
        assert!(is(&r, &f, "env.txt", false).is_ok());
        assert!(is(&r, &f, "sshd", false).is_ok());
    }

    #[test]
    fn windows_secrets_are_hidden_like_the_unix_ones() {
        let r = root("secrets");
        let mut f = world(&r);
        f.add(&r, "AppData", true, false);
        f.add(&r, "AppData/Roaming", true, false);
        f.add(&r, "AppData/Roaming/Code", true, false);
        for hidden in [
            "AppData/Local/Google/Chrome/User Data/Default/Login Data",
            "appdata/local/google/chrome beta/x",
            "AppData/Local/Microsoft/Edge/User Data/Default/Cookies",
            "AppData/Roaming/Mozilla/Firefox/Profiles/x/logins.json",
            "AppData/Roaming/Microsoft/Credentials/x",
            "AppData/Roaming/Microsoft/Protect/x",
            "AppData/Roaming/gnupg/private-keys-v1.d/x",
            "NTUSER.DAT",
            "ntuser.dat.LOG1",
            "Users/Ann/AppData/Roaming/Mozilla",
        ] {
            assert_eq!(is(&r, &f, hidden, false), Err(Code::Denied), "{hidden:?}");
        }
        assert!(is(&r, &f, "AppData/Roaming/Code/settings.json", false).is_ok());
    }

    #[test]
    fn fold_only_changes_what_ntfs_treats_as_an_ascii_letter() {
        assert_eq!(fold("ABC/Dé"), "abc/dé");
        assert_eq!(fold("ſ"), "s");
        assert_eq!(fold("ı"), "i");
        assert_eq!(fold("İ"), "İ");
        assert_eq!(fold("日本"), "日本");
    }

    #[test]
    fn a_stalled_listing_or_a_lookup_error_is_a_refusal_not_a_pass() {
        struct Broken;
        impl Fs for Broken {
            fn lookup(&self, _: &Path) -> io::Result<Option<Found>> {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }
            fn lists(&self, _: &Path, _: &str) -> bool {
                false
            }
            fn real(&self, p: &Path) -> io::Result<PathBuf> {
                Ok(p.to_path_buf())
            }
            fn pin(&self, _: &Path) -> io::Result<Pinned> {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }
        }
        let r = root("broken");
        assert_eq!(resolve(&r, &Broken, "a.txt", false), Err(Code::Denied));
    }

    /// The same walk on a real disk: a symbolic link (a reparse point on Windows) is refused, a plain file is not.
    #[test]
    fn the_real_file_system_agrees() {
        let d = std::env::temp_dir().join(format!("link-ntfs-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/f.txt"), "x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.join("sub"), d.join("link")).unwrap();
        }
        let r = Root::open_for(&d, Vec::new(), true).unwrap();
        assert!(r.resolve("sub/f.txt", true).is_ok());
        assert!(r.resolve("sub/F.TXT", false).is_ok());
        assert_eq!(r.resolve("sub/NUL", false), Err(Code::Denied));
        #[cfg(unix)]
        {
            assert_eq!(r.resolve("link", true), Err(Code::Denied));
            assert_eq!(r.resolve("link/f.txt", true), Err(Code::Denied));
            assert_eq!(r.resolve("link/new.txt", false), Err(Code::Denied));
        }
    }
}
