// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The open-file limit.
//!
//! On a Mac the folder watcher (kqueue) holds one descriptor for every file and directory it follows, and a Terminal starts a
//! program with a soft limit of 256 open files (the hard limit is far higher). So sharing a folder with more than about 250
//! entries failed with "Too many open files" until the person ran `ulimit -n` by hand. Before it watches, the program asks for
//! what it needs: the soft limit goes up to the hard limit, capped at what the system will accept, and never down.

use std::io;

/// The soft and hard limits on open files, as the system reports them. A hard limit of "unlimited" is `u64::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFiles {
    pub soft: u64,
    pub hard: u64,
}

/// What the soft limit should become, or `None` when it is already enough: the hard limit capped at `cap`, and never lower than
/// the soft limit now.
pub fn target_soft(have: OpenFiles, cap: u64) -> Option<u64> {
    let t = have.hard.min(cap);
    (t > have.soft).then_some(t)
}

/// The most the system accepts as a soft limit. macOS refuses "unlimited" (and anything above `kern.maxfilesperproc`) with
/// EINVAL; `OPEN_MAX` (10240) is what it documents when the sysctl cannot be read. Elsewhere the kernel's own default ceiling.
pub fn system_cap() -> u64 {
    #[cfg(target_os = "macos")]
    {
        mac_max_files_per_proc().unwrap_or(MAC_OPEN_MAX)
    }
    #[cfg(not(target_os = "macos"))]
    {
        1 << 20
    }
}

#[cfg(target_os = "macos")]
const MAC_OPEN_MAX: u64 = 10_240;

#[cfg(target_os = "macos")]
fn mac_max_files_per_proc() -> Option<u64> {
    let mut n: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is a NUL-terminated literal; `n` and `len` are valid for the size we pass.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.maxfilesperproc".as_ptr(),
            (&mut n as *mut libc::c_int).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && n > 0).then_some(n as u64)
}

/// The open-file limits now.
#[cfg(unix)]
pub fn open_files() -> io::Result<OpenFiles> {
    let mut r = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `r` is a valid out parameter.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(OpenFiles {
        soft: r.rlim_cur,
        hard: r.rlim_max,
    })
}

#[cfg(unix)]
fn set_soft(soft: u64, hard: u64) -> io::Result<()> {
    let r = libc::rlimit {
        rlim_cur: soft,
        rlim_max: hard,
    };
    // SAFETY: `r` is a valid in parameter.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &r) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Raise the soft open-file limit towards `cap` (never past the hard limit, never down). Returns the limits in effect after.
/// If the system refuses the target, a smaller step (a macOS `OPEN_MAX`) is tried before giving up; the limits in effect
/// are returned either way, so the caller can say what it has.
#[cfg(unix)]
pub fn raise_to(cap: u64) -> io::Result<OpenFiles> {
    let have = open_files()?;
    let Some(want) = target_soft(have, cap) else {
        return Ok(have);
    };
    if let Err(e) = set_soft(want, have.hard) {
        let step = 10_240.min(want);
        if step <= have.soft || set_soft(step, have.hard).is_err() {
            tracing::debug!("cannot raise the open-file limit to {want}: {e}");
        }
    }
    open_files()
}

/// [`raise_to`] the system's cap. Called before a watcher starts; harmless to call again.
#[cfg(unix)]
pub fn raise_open_files() -> io::Result<OpenFiles> {
    raise_to(system_cap())
}

/// Not unix: no such limit to read or raise.
#[cfg(not(unix))]
pub fn open_files() -> io::Result<OpenFiles> {
    Err(io::Error::other("no open-file limit here"))
}

/// Not unix: nothing to raise.
#[cfg(not(unix))]
pub fn raise_open_files() -> io::Result<OpenFiles> {
    Ok(OpenFiles {
        soft: u64::MAX,
        hard: u64::MAX,
    })
}

/// The words for a failed watch. A descriptor ran out (EMFILE: this program's limit, ENFILE: the whole system's) says what
/// to do, instead of the system's bare "Too many open files". Anything else keeps the system's own text. `bin` is the program's
/// name as a person types it.
pub fn watch_error_text(e: &notify::Error, bin: &str) -> String {
    // The Mac backend runs the watch on its own thread and hands the failure back as text (`Error::generic(&e.to_string())`),
    // so the code survives only as "(os error 24)" in the message; the Linux and direct shapes carry it as a raw error.
    let out_of_descriptors = match &e.kind {
        notify::ErrorKind::Io(io) => {
            matches!(io.raw_os_error(), Some(c) if c == EMFILE || c == ENFILE)
        }
        notify::ErrorKind::Generic(text) => {
            text.contains(&format!("(os error {EMFILE})"))
                || text.contains(&format!("(os error {ENFILE})"))
        }
        _ => false,
    };
    if !out_of_descriptors {
        return format!("cannot watch the folder: {e}");
    }
    let now = open_files().map(|l| l.soft).ok();
    let limit = now.map_or_else(String::new, |n| {
        format!(" (this program may keep {n} files open)")
    });
    format!(
        "this folder has more files and folders than the open-file limit allows{limit}, so it cannot be watched. Raise the limit \
         for this run with \"ulimit -n 10240\" in the terminal before starting {bin} share, or share a smaller folder"
    )
}

#[cfg(unix)]
const EMFILE: i32 = libc::EMFILE;
#[cfg(unix)]
const ENFILE: i32 = libc::ENFILE;
#[cfg(not(unix))]
const EMFILE: i32 = 24;
#[cfg(not(unix))]
const ENFILE: i32 = 23;

#[cfg(test)]
mod tests {
    use super::*;

    fn have(soft: u64, hard: u64) -> OpenFiles {
        OpenFiles { soft, hard }
    }

    #[test]
    fn raises_to_the_hard_limit_when_the_cap_allows() {
        assert_eq!(target_soft(have(256, 4096), 10_240), Some(4096));
        assert_eq!(target_soft(have(256, u64::MAX), 10_240), Some(10_240));
    }

    #[test]
    fn never_asks_for_more_than_the_cap_or_the_hard_limit() {
        assert_eq!(target_soft(have(256, u64::MAX), 24_576), Some(24_576));
        assert_eq!(target_soft(have(256, 1000), 24_576), Some(1000));
    }

    #[test]
    fn never_lowers_a_soft_limit_that_is_already_higher() {
        assert_eq!(target_soft(have(50_000, u64::MAX), 10_240), None);
        assert_eq!(target_soft(have(10_240, u64::MAX), 10_240), None);
        assert_eq!(target_soft(have(256, 256), 10_240), None);
    }

    #[cfg(unix)]
    fn io_error(code: i32) -> notify::Error {
        notify::Error::io(io::Error::from_raw_os_error(code))
    }

    #[cfg(unix)]
    #[test]
    fn running_out_of_descriptors_gets_a_plain_message() {
        for code in [libc::EMFILE, libc::ENFILE] {
            let text = watch_error_text(&io_error(code), "tool");
            assert!(text.contains("ulimit -n"), "{text}");
            assert!(text.contains("smaller folder"), "{text}");
            assert!(
                !text.to_lowercase().contains("too many open files"),
                "{text}"
            );
        }
    }

    /// The shape the kqueue backend returns from `watch()`: the I/O error turned into text (notify 8.2.2 kqueue.rs watch_inner).
    #[cfg(unix)]
    #[test]
    fn the_mac_backends_text_wrapped_error_gets_the_plain_message_too() {
        for code in [libc::EMFILE, libc::ENFILE] {
            let wrapped = notify::Error::generic(
                &notify::Error::io(io::Error::from_raw_os_error(code)).to_string(),
            );
            assert!(matches!(wrapped.kind, notify::ErrorKind::Generic(_)));
            let text = watch_error_text(&wrapped, "tool");
            assert!(text.contains("ulimit -n"), "{text}");
            assert!(
                !text.to_lowercase().contains("too many open files"),
                "{text}"
            );
        }
        let other = notify::Error::generic("something else broke");
        assert!(watch_error_text(&other, "tool").starts_with("cannot watch the folder: "));
    }

    #[cfg(unix)]
    #[test]
    fn other_watch_errors_keep_their_text() {
        let text = watch_error_text(&io_error(libc::ENOENT), "tool");
        assert!(text.starts_with("cannot watch the folder: "), "{text}");
        assert!(!text.contains("ulimit"), "{text}");
    }
}
