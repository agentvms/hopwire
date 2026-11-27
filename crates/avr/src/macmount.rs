// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The macOS tools behind `avr mount`: the system's own `mount_webdav` (opens the loopback WebDAV server of link-mount as a folder, as the
//! ordinary user, with no password), `umount` and `mount` (what is mounted). Every call is a program with its own arguments, never a shell,
//! and every wait has a deadline. The address given to `mount_webdav` holds the server's secret, so it is never printed or logged:
//! whatever a tool says is cleaned of it first.
//!
//! This file builds on every system so it is tested everywhere; only a Mac has the real tools. Debug builds (the tests) can point at
//! stand-in scripts with `AVR_MAC_TOOLS_DIR` and then behave as a Mac; release builds ignore it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long `mount_webdav` may take (it fetches the first listing from the local server).
pub const MOUNT_WAIT: Duration = Duration::from_secs(30);
/// How long `umount` may take.
pub const UMOUNT_WAIT: Duration = Duration::from_secs(30);
const LIST_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    pub mount_webdav: PathBuf,
    pub umount: PathBuf,
    pub mount: PathBuf,
}

impl Tools {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac uses the real ones
    pub fn system() -> Tools {
        Tools {
            mount_webdav: "/sbin/mount_webdav".into(),
            umount: "/sbin/umount".into(),
            mount: "/sbin/mount".into(),
        }
    }

    /// Stand-in tools in a folder (`mount_webdav`, `umount`, `mount`): how the tests play a Mac.
    #[cfg(debug_assertions)]
    pub fn from_dir(dir: &Path) -> Tools {
        Tools {
            mount_webdav: dir.join("mount_webdav"),
            umount: dir.join("umount"),
            mount: dir.join("mount"),
        }
    }

    /// The first tool that is not there, in plain words.
    pub fn missing(&self) -> Option<String> {
        [&self.mount_webdav, &self.umount, &self.mount]
            .into_iter()
            .find(|p| !p.is_file())
            .map(|p| {
                format!(
                    "opening a folder in place needs {}, which macOS provides, and it is not there",
                    p.display()
                )
            })
    }
}

/// What a tool did: whether it succeeded, and what it said (cleaned, in full: `mount`'s list is read from it).
#[derive(Debug)]
pub struct Done {
    pub ok: bool,
    pub said: String,
}

impl Done {
    /// What it said, cut short for a message to a person.
    fn short(&self) -> String {
        let end = self.said.floor_char_boundary(2000);
        self.said[..end].to_string()
    }
}

/// Run `program` with `args` and wait at most `wait` for it. Its words go to a file (`scratch`) and not a pipe: a helper the tool leaves
/// running would otherwise keep a pipe open and this would wait for it. `clean` is removed from what it said.
fn run(
    program: &Path,
    args: &[&OsStr],
    wait: Duration,
    scratch: &Path,
    clean: &[&str],
) -> Result<Done, String> {
    let sink = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(scratch)
            .map_err(|e| format!("{}: {e}", scratch.display()))?
    };
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(sink.try_clone().map_err(|e| e.to_string())?)
        .stderr(sink)
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", program.display()))?;
    let end = Instant::now() + wait;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(scratch);
                return Err(format!(
                    "{} did not finish within {} seconds",
                    program
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                    wait.as_secs()
                ));
            }
            Err(e) => return Err(format!("{}: {e}", program.display())),
        }
    };
    let mut said = std::fs::read_to_string(scratch).unwrap_or_default();
    let _ = std::fs::remove_file(scratch);
    for c in clean.iter().filter(|c| !c.is_empty()) {
        said = said.replace(c, "(local address)");
    }
    Ok(Done {
        ok: status.success(),
        said: said.trim().to_string(),
    })
}

/// The secret path of a loopback address (`http://127.0.0.1:<port>/<secret>/`), to be kept out of anything said.
fn secret_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split_once('/'))
        .map_or("", |(_, p)| p.trim_matches('/'))
}

/// Open `url` at `point` with `mount_webdav`, as this user, with no dialogs (`-S`). The folder is shown as `name` in Finder. A
/// `mount_webdav` that does not know an option is tried again with fewer.
pub fn mount_webdav(
    t: &Tools,
    url: &str,
    point: &Path,
    name: &str,
    scratch: &Path,
) -> Result<(), String> {
    let name: &OsStr = OsStr::new(name);
    let tries: [Vec<&OsStr>; 3] = [
        vec![OsStr::new("-S"), OsStr::new("-v"), name],
        vec![OsStr::new("-S")],
        vec![],
    ];
    let mut last = String::new();
    for opts in tries {
        let mut args = opts;
        args.push(OsStr::new(url));
        args.push(point.as_os_str());
        let d = run(
            &t.mount_webdav,
            &args,
            MOUNT_WAIT,
            scratch,
            &[url, secret_of(url)],
        )?;
        if d.ok {
            return Ok(());
        }
        let unknown_option =
            d.said.contains("illegal option") || d.said.to_lowercase().starts_with("usage");
        last = d.short();
        if !unknown_option {
            break;
        }
    }
    Err(if last.is_empty() {
        "macOS could not open the folder (mount_webdav failed)".to_string()
    } else {
        format!(
            "macOS could not open the folder: {}",
            last.lines().next().unwrap_or("")
        )
    })
}

/// Close the folder at `point` (`force`: even when the server behind it is gone).
pub fn umount(t: &Tools, point: &Path, force: bool, scratch: &Path) -> Result<(), String> {
    let mut args: Vec<&OsStr> = Vec::new();
    if force {
        args.push(OsStr::new("-f"));
    }
    args.push(point.as_os_str());
    let d = run(&t.umount, &args, UMOUNT_WAIT, scratch, &[])?;
    if d.ok {
        Ok(())
    } else {
        Err(d.short())
    }
}

/// What `mount` lists now, whole; `None` when it could not be asked (which is not an empty list).
pub fn list(t: &Tools, scratch: &Path) -> Option<String> {
    run(&t.mount, &[], LIST_WAIT, scratch, &[])
        .ok()
        .filter(|d| d.ok)
        .map(|d| d.said)
}

/// Is the folder of the server on `port` open at `point` now? `None` when the system's list could not be had.
pub fn open_now(t: &Tools, scratch: &Path, port: u16, point: &Path) -> Option<bool> {
    list(t, scratch).map(|text| is_open(&text, port, point))
}

/// The WebDAV mounts in the text of `mount`: the address each was made from and the folder it is at. A line looks like
/// `http://127.0.0.1:50123/<secret>/ on /Users/me/cloud-bear (webdav, nodev, nosuid, mounted by me)`.
pub fn parse_mounts(text: &str) -> Vec<(String, PathBuf)> {
    text.lines()
        .filter_map(|l| {
            let (left, options) = l.rsplit_once(" (")?;
            let fstype = options.split([',', ')']).next()?.trim();
            let (source, point) = left.split_once(" on ")?;
            (fstype == "webdav").then(|| (source.to_string(), PathBuf::from(point)))
        })
        .collect()
}

/// Is the folder of the server on `port` open at `point`?
pub fn is_open(text: &str, port: u16, point: &Path) -> bool {
    let from = format!("http://127.0.0.1:{port}/");
    parse_mounts(text)
        .iter()
        .any(|(src, at)| src.starts_with(&from) && at == point)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
devfs on /dev (devfs, local, nobrowse)\n\
http://127.0.0.1:50123/0123456789abcdef0123456789abcdef/ on /Users/me/cloud-bear (webdav, nodev, nosuid, mounted by me)\n\
http://127.0.0.1:50999/ffffffffffffffffffffffffffffffff/ on /Users/me/My Files (cloud) (webdav, nodev, nosuid, mounted by me)\n\
//me@nas/share on /Volumes/share (smbfs, nodev, nosuid, mounted by me)\n\
https://dav.example.com/x/ on /Volumes/other (webdav, nodev)\n";

    #[test]
    fn mount_lists_only_webdav_and_keeps_spaces_and_brackets_in_the_place() {
        let m = parse_mounts(LIST);
        assert_eq!(m.len(), 3);
        assert_eq!(m[1].1, PathBuf::from("/Users/me/My Files (cloud)"));
        assert!(m.iter().all(|(_, p)| !p.starts_with("/Volumes/share")));
    }

    #[test]
    fn a_folder_far_down_a_long_list_is_still_found() {
        let pad: String = (0..80)
            .map(|i| format!("/dev/disk4s{i} on /Volumes/padding-{i} (apfs, local)\n"))
            .collect();
        assert!(pad.len() > 2000);
        let text = format!("{pad}{LIST}");
        assert!(is_open(&text, 50123, Path::new("/Users/me/cloud-bear")));
    }

    #[test]
    fn a_folder_is_open_only_for_our_port_and_place() {
        assert!(is_open(LIST, 50123, Path::new("/Users/me/cloud-bear")));
        assert!(is_open(
            LIST,
            50999,
            Path::new("/Users/me/My Files (cloud)")
        ));
        assert!(
            !is_open(LIST, 50123, Path::new("/Users/me/other")),
            "another place"
        );
        assert!(
            !is_open(LIST, 50124, Path::new("/Users/me/cloud-bear")),
            "another port"
        );
        assert!(
            !is_open(LIST, 443, Path::new("/Volumes/other")),
            "a WebDAV share that is not ours"
        );
        assert!(!is_open("", 50123, Path::new("/Users/me/cloud-bear")));
    }

    #[test]
    fn the_secret_is_found_in_the_address() {
        assert_eq!(secret_of("http://127.0.0.1:5/abc/"), "abc");
        assert_eq!(secret_of("nonsense"), "");
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-mac-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The tool is given the address and the place as two separate arguments (one each, whatever is in them), and what it says back never carries the secret.
    #[test]
    fn mount_webdav_gets_plain_arguments_and_its_words_are_cleaned_of_the_secret() {
        let d = tmp("args");
        let log = d.join("argv");
        let t = Tools {
            mount_webdav: script(
                &d,
                "mount_webdav",
                &format!("for a in \"$@\"; do printf '%s\\n' \"$a\" >> {}; done; echo \"failed: $2 $3 $4 secret path\" >&2; exit 1", log.display()),
            ),
            umount: d.join("umount"),
            mount: d.join("mount"),
        };
        let url = "http://127.0.0.1:4242/0123456789abcdef0123456789abcdef/";
        let point = d.join("a place; touch pwned $(id)");
        let e = mount_webdav(&t, url, &point, "My Box", &d.join("scratch")).unwrap_err();
        assert!(!e.contains("0123456789abcdef"), "{e}");
        assert!(
            e.starts_with("macOS could not open the folder: failed:"),
            "{e}"
        );
        let got = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = got.lines().collect();
        assert_eq!(
            lines,
            ["-S", "-v", "My Box", url, &point.display().to_string()],
            "{got}"
        );
        assert!(!d.join("pwned").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_mount_webdav_that_does_not_know_an_option_is_tried_with_fewer() {
        let d = tmp("retry");
        let log = d.join("argv");
        let t = Tools {
            mount_webdav: script(
                &d,
                "mount_webdav",
                &format!("echo \"$*\" >> {}; case \"$*\" in *-v*) echo 'mount_webdav: illegal option -- v' >&2; exit 64;; esac; exit 0", log.display()),
            ),
            umount: d.join("umount"),
            mount: d.join("mount"),
        };
        mount_webdav(
            &t,
            "http://127.0.0.1:1/s/",
            &d.join("m"),
            "x",
            &d.join("scratch"),
        )
        .unwrap();
        let n = std::fs::read_to_string(&log).unwrap().lines().count();
        assert_eq!(n, 2, "first with -v, then without");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_tool_that_never_finishes_is_stopped_and_said_so() {
        let d = tmp("slow");
        let sleep = script(&d, "slow", "sleep 30");
        let t = Instant::now();
        let e = run(
            &sleep,
            &[],
            Duration::from_millis(300),
            &d.join("scratch"),
            &[],
        )
        .unwrap_err();
        assert!(e.contains("did not finish within"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn umount_names_the_place_and_force_only_when_asked() {
        let d = tmp("umount");
        let log = d.join("argv");
        let t = Tools {
            mount_webdav: d.join("x"),
            umount: script(&d, "umount", &format!("echo \"$*\" >> {}", log.display())),
            mount: d.join("mount"),
        };
        umount(&t, Path::new("/m/a b"), false, &d.join("s")).unwrap();
        umount(&t, Path::new("/m/a b"), true, &d.join("s")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "/m/a b\n-f /m/a b\n"
        );
        let _ = std::fs::remove_dir_all(d);
    }
}
