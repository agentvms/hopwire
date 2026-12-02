// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Where this computer keeps things, asked of a [`Platform`] so the answers are tested for Windows and Unix on any system.
//!
//! Unix keeps the settings in `<home>/<config dir>` (`~/.config/<name>`), as ever. Windows keeps them in `%APPDATA%\<name>` (the roaming
//! application-data folder of the signed-in user, which only that user, SYSTEM and administrators can open), never under `.config`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::provider::Words;

/// The kind of system the program runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Unix,
    Windows,
}

/// What the program asks its system: which kind it is, and the environment.
pub trait Platform {
    fn os(&self) -> Os;
    fn var(&self, key: &str) -> Option<OsString>;
}

/// The system this program runs on.
pub struct System;

impl Platform for System {
    fn os(&self) -> Os {
        if cfg!(windows) {
            Os::Windows
        } else {
            Os::Unix
        }
    }

    fn var(&self, key: &str) -> Option<OsString> {
        std::env::var_os(key)
    }
}

fn set(p: &dyn Platform, key: &str) -> Option<OsString> {
    p.var(key).filter(|v| !v.is_empty())
}

/// The person's home folder: `HOME` on Unix; on Windows `USERPROFILE`, else `HOMEDRIVE` + `HOMEPATH`.
pub fn home_dir(p: &dyn Platform) -> Option<PathBuf> {
    match p.os() {
        Os::Unix => set(p, "HOME").map(PathBuf::from),
        Os::Windows => set(p, "USERPROFILE").map(PathBuf::from).or_else(|| {
            let (d, h) = (set(p, "HOMEDRIVE")?, set(p, "HOMEPATH")?);
            let mut s = d;
            s.push(h);
            Some(PathBuf::from(s))
        }),
    }
}

/// The folder of this program's settings. `words.config_dir` is the Unix place relative to home (`.config/<name>`); Windows uses
/// `%APPDATA%\<words.cache_dir>`, an error when `APPDATA` is not set or not an absolute path (nothing is guessed: keys live there).
pub fn config_dir(p: &dyn Platform, words: &Words) -> Result<PathBuf, String> {
    match p.os() {
        Os::Unix => {
            // as it always was: a missing HOME means the current folder, and `run` refuses that where it matters
            let home = home_dir(p).unwrap_or_else(|| PathBuf::from("."));
            Ok(home.join(words.config_dir))
        }
        Os::Windows => {
            let appdata = set(p, "APPDATA")
                .map(PathBuf::from)
                .ok_or("APPDATA is not set, so there is nowhere to keep the settings")?;
            if !is_absolute_windows(&appdata) {
                return Err(format!(
                    "APPDATA is not a full path ({}), so there is nowhere safe to keep the settings",
                    appdata.display()
                ));
            }
            Ok(appdata.join(words.cache_dir))
        }
    }
}

/// A path as the person and the Task Scheduler know it: Windows hands back `\\?\C:\x` from `canonicalize`, and that form is made plain
/// again (`C:\x`). A network path (`\\?\UNC\server\share`) and anything else is left as it is.
pub fn plain_windows_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if is_windows_drive_path(rest) && rest.as_bytes().get(2).is_some() => {
            PathBuf::from(rest)
        }
        _ => p.to_path_buf(),
    }
}

/// A drive-letter path (`C:\Users\Ann`) or a UNC path (`\\server\share`), whatever system this is compiled for.
pub fn is_absolute_windows(p: &Path) -> bool {
    let s = p.to_string_lossy();
    // a bare `C:` is a drive-letter *argument* for `cp` (is_windows_drive_path), but as a place it means "the current folder on C": not a full path
    (is_windows_drive_path(&s) && s.len() > 2) || is_unc(&s)
}

/// `\\server\share` (and anything below it): both the server and the share are named. `\\`, `\\server` and `\\server\` are not places.
fn is_unc(s: &str) -> bool {
    let Some(rest) = s.strip_prefix(r"\\") else {
        return false;
    };
    let mut parts = rest.split('\\');
    matches!((parts.next(), parts.next()), (Some(server), Some(share)) if !server.is_empty() && !share.is_empty())
}

/// `C:\x`, `c:/x` or `C:` (a letter, a colon, and a slash or the end): a path on a drive, not `name:path` of a machine.
pub fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A system made up for a test.
    struct Fake {
        os: Os,
        env: HashMap<&'static str, OsString>,
    }

    impl Fake {
        fn windows(env: &[(&'static str, &str)]) -> Fake {
            Fake {
                os: Os::Windows,
                env: env.iter().map(|(k, v)| (*k, OsString::from(v))).collect(),
            }
        }
        fn unix(env: &[(&'static str, &str)]) -> Fake {
            Fake {
                os: Os::Unix,
                ..Fake::windows(env)
            }
        }
    }

    impl Platform for Fake {
        fn os(&self) -> Os {
            self.os
        }
        fn var(&self, key: &str) -> Option<OsString> {
            self.env.get(key).cloned()
        }
    }

    fn words() -> Words {
        Words::PLAIN
    }

    #[test]
    fn unix_settings_stay_where_they_always_were() {
        let p = Fake::unix(&[("HOME", "/home/ann"), ("APPDATA", "/ignored")]);
        assert_eq!(
            config_dir(&p, &words()).unwrap(),
            PathBuf::from("/home/ann/.config/link")
        );
        assert_eq!(home_dir(&p), Some(PathBuf::from("/home/ann")));
        // no HOME: the current folder, as before
        assert_eq!(
            config_dir(&Fake::unix(&[]), &words()).unwrap(),
            PathBuf::from("./.config/link")
        );
    }

    #[test]
    fn windows_settings_live_under_appdata_by_the_programs_name() {
        let p = Fake::windows(&[("APPDATA", r"C:\Users\Ann\AppData\Roaming")]);
        assert_eq!(
            config_dir(&p, &words()).unwrap(),
            PathBuf::from(r"C:\Users\Ann\AppData\Roaming").join("link")
        );
        let c = config_dir(&p, &words())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!c.contains(".config"), "{c}");
    }

    #[test]
    fn appdata_with_spaces_and_non_ascii_letters_is_kept_as_it_is() {
        let p = Fake::windows(&[("APPDATA", r"D:\Brukere\Åse Lund\AppData\Roaming")]);
        assert_eq!(
            config_dir(&p, &words()).unwrap(),
            PathBuf::from(r"D:\Brukere\Åse Lund\AppData\Roaming").join("link")
        );
    }

    #[test]
    fn windows_without_a_usable_appdata_says_so_and_guesses_nothing() {
        for env in [
            vec![],
            vec![("APPDATA", "")],
            vec![("APPDATA", "Roaming")],
            vec![("APPDATA", r"\Users\Ann")],
            vec![("APPDATA", "C:")],
            vec![("APPDATA", "c:")],
            vec![("APPDATA", r"\\")],
            vec![("APPDATA", r"\\server")],
            vec![("APPDATA", r"\\server\")],
            vec![("APPDATA", r"\\\share")],
            vec![("HOME", "/home/ann"), ("USERPROFILE", r"C:\Users\Ann")],
        ] {
            let e = config_dir(&Fake::windows(&env), &words()).unwrap_err();
            assert!(e.contains("APPDATA"), "{e}");
        }
    }

    #[test]
    fn windows_home_is_the_user_profile_or_drive_and_path() {
        let p = Fake::windows(&[("USERPROFILE", r"C:\Users\Ann")]);
        assert_eq!(home_dir(&p), Some(PathBuf::from(r"C:\Users\Ann")));
        let p = Fake::windows(&[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\Ann")]);
        assert_eq!(home_dir(&p), Some(PathBuf::from(r"C:\Users\Ann")));
        assert_eq!(home_dir(&Fake::windows(&[("HOME", "/home/ann")])), None);
    }

    #[test]
    fn the_verbatim_form_windows_gives_back_is_made_plain() {
        for (from, to) in [
            (r"\\?\C:\Users\Ann\hopwire.exe", r"C:\Users\Ann\hopwire.exe"),
            (r"\\?\D:\a b\x.exe", r"D:\a b\x.exe"),
            (r"C:\already\plain.exe", r"C:\already\plain.exe"),
            (r"\\?\UNC\server\share\x.exe", r"\\?\UNC\server\share\x.exe"),
            (r"\\?\C:", r"\\?\C:"),
            ("/usr/bin/hopwire", "/usr/bin/hopwire"),
        ] {
            assert_eq!(
                plain_windows_path(Path::new(from)),
                PathBuf::from(to),
                "{from}"
            );
        }
    }

    #[test]
    fn drive_letters_and_unc_paths_are_told_from_a_machine_and_a_path() {
        for yes in [r"C:\Users\Ann", "c:/work/x", "C:", r"Z:\"] {
            assert!(is_windows_drive_path(yes), "{yes}");
        }
        for no in [
            "bear:work/",
            "C:work",
            ":notes.txt",
            "notes.txt",
            r"CD:\x",
            "",
        ] {
            assert!(!is_windows_drive_path(no), "{no}");
        }
        assert!(is_absolute_windows(Path::new(r"\\server\share\x")));
        assert!(is_absolute_windows(Path::new(r"\\server\share")));
        assert!(!is_absolute_windows(Path::new(r"\\server\")));
        assert!(!is_absolute_windows(Path::new(r"\\server")));
        assert!(is_absolute_windows(Path::new(r"C:\x")));
        assert!(is_absolute_windows(Path::new(r"C:\")));
        assert!(is_absolute_windows(Path::new("C:/")));
        assert!(!is_absolute_windows(Path::new("C:")));
        assert!(
            is_windows_drive_path("C:"),
            "cp still reads a bare C: as a drive"
        );
        assert!(!is_absolute_windows(Path::new(r"\x")));
        assert!(!is_absolute_windows(Path::new(r"x\y")));
    }
}
