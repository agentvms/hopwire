// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The settings file `avr` keeps (0600, `<config dir>/config`): `key=value` lines.
//! The first three lines are what `connect` and `pair` have always written; `folder`, `fingerprint`
//! and the machine's versions are added by `setup`. Old files read as they are.

use std::path::{Path, PathBuf};

#[derive(Default, Clone, PartialEq)]
pub struct Config {
    /// The short name this computer calls the machine by (`avr <name>`); set by `avr setup`, editable with `avr rename`.
    pub name: Option<String>,
    pub machine: Option<String>,
    pub machine_key: Option<String>,
    pub credential: Option<String>,
    /// The folder shared with the machine. The machine mounts one folder per computer, so there is one.
    pub folder: Option<PathBuf>,
    pub fingerprint: Option<String>,
    pub machine_version: Option<String>,
    pub machine_protocol: Option<u32>,
    /// Where the folder shows up on the machine, as the platform said at setup.
    pub machine_folder: Option<String>,
    /// SHA-256 of the setup code that made this sign-in, so the same command run again is not redeemed twice.
    pub code_hash: Option<String>,
    /// `host:port` of a STUN server for the direct route. None: the platform's own server at the default platform, else host addresses only (`off`: host addresses only).
    pub stun: Option<String>,
    /// `off` turns the direct route off; anything else (or nothing) leaves it on.
    pub direct: Option<String>,
    /// The platform's own id for this machine, as the platform sent it at setup: what the platform's list is matched by.
    pub platform_id: Option<String>,
    /// The platform's address this computer signed in at (when it is not the default).
    pub platform: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("name", &self.name)
            .field("machine", &self.machine)
            .field("machine_key", &self.machine_key)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .field("folder", &self.folder)
            .finish()
    }
}

impl Config {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("config")
    }

    /// The settings of the paired computers: `<config dir>/peer-config`, the same `key=value` lines (only `stun` and `direct` mean anything
    /// there). Not `config`: that one is the old single-machine file, and every command moves it into the machines folder.
    pub fn peers_path(dir: &Path) -> PathBuf {
        dir.join("peer-config")
    }

    /// What `peers_path` holds (nothing is the defaults).
    pub fn load_peers(dir: &Path) -> Config {
        Self::load_file(&Self::peers_path(dir))
    }

    pub fn load(dir: &Path) -> Config {
        Self::load_file(&Self::path(dir))
    }

    fn load_file(file: &Path) -> Config {
        let mut c = Config::default();
        let text = std::fs::read_to_string(file).unwrap_or_default();
        for l in text.lines() {
            let Some((k, v)) = l.split_once('=') else {
                continue;
            };
            let v = v.to_string();
            match k {
                "name" => c.name = Some(v),
                "machine" => c.machine = Some(v),
                "machine_key" => c.machine_key = Some(v),
                "credential" => c.credential = Some(v),
                "folder" => c.folder = Some(PathBuf::from(v)),
                "fingerprint" => c.fingerprint = Some(v),
                "machine_version" => c.machine_version = Some(v),
                "machine_protocol" => c.machine_protocol = v.parse().ok(),
                "machine_folder" => c.machine_folder = Some(v),
                "code_hash" => c.code_hash = Some(v),
                "stun" => c.stun = Some(v),
                "direct" => c.direct = Some(v),
                "platform_id" => c.platform_id = Some(v),
                "platform" => c.platform = Some(v),
                _ => {}
            }
        }
        c
    }

    /// Is there a saved sign-in (the three settings `share` needs)?
    pub fn is_signed_in(&self) -> bool {
        self.machine.is_some() && self.machine_key.is_some() && self.credential.is_some()
    }

    /// The file's text. A value with a line break would add or replace settings when read back, so it is refused.
    pub fn render(&self) -> Result<String, String> {
        let mut s = String::new();
        let mut line = |k: &str, v: Option<String>| -> Result<(), String> {
            if let Some(v) = v {
                if v.contains(['\r', '\n']) {
                    return Err(format!(
                        "the setting {k} holds a line break; refusing to save"
                    ));
                }
                s.push_str(&format!("{k}={v}\n"));
            }
            Ok(())
        };
        line("name", self.name.clone())?;
        line("machine", self.machine.clone())?;
        line("machine_key", self.machine_key.clone())?;
        line("credential", self.credential.clone())?;
        line(
            "folder",
            self.folder.as_ref().map(|p| p.display().to_string()),
        )?;
        line("fingerprint", self.fingerprint.clone())?;
        line("machine_version", self.machine_version.clone())?;
        line(
            "machine_protocol",
            self.machine_protocol.map(|p| p.to_string()),
        )?;
        line("machine_folder", self.machine_folder.clone())?;
        line("code_hash", self.code_hash.clone())?;
        line("stun", self.stun.clone())?;
        line("direct", self.direct.clone())?;
        line("platform_id", self.platform_id.clone())?;
        line("platform", self.platform.clone())?;
        Ok(s)
    }

    /// Replace the file (0600) in one step: write a sibling, then rename over the old one, so a failed
    /// write leaves the saved sign-in as it was.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let text = self.render()?;
        let path = Self::path(dir);
        let tmp = dir.join(format!("config.new.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let done = link_core::keys::write_private(&tmp, text.as_bytes(), true)
            .and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = done {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_of_paired_computers_are_their_own_file_and_never_the_machine_config() {
        let d = tempdir("peers");
        assert_eq!(Config::load_peers(&d), Config::default());
        std::fs::write(
            Config::peers_path(&d),
            "stun=203.0.113.9:3478\ndirect=off\nnonsense\n",
        )
        .unwrap();
        let p = Config::load_peers(&d);
        assert_eq!(p.stun.as_deref(), Some("203.0.113.9:3478"));
        assert_eq!(p.direct.as_deref(), Some("off"));
        // the old single-machine file is another thing: reading one never reads the other
        assert_eq!(Config::load(&d), Config::default());
        std::fs::write(Config::path(&d), "stun=198.51.100.1:1\n").unwrap();
        assert_eq!(
            Config::load_peers(&d).stun.as_deref(),
            Some("203.0.113.9:3478")
        );
    }

    #[test]
    fn old_three_line_file_reads_and_writes_back_unchanged() {
        let old = "machine=wss://m\nmachine_key=ab\ncredential=c\n";
        let d = tempdir("old");
        std::fs::write(Config::path(&d), old).unwrap();
        let c = Config::load(&d);
        assert!(c.is_signed_in() && c.folder.is_none());
        assert_eq!(c.render().unwrap(), old);
    }

    #[test]
    fn round_trip_and_debug_hides_the_credential() {
        let c = Config {
            name: Some("bear".into()),
            machine: Some("wss://m".into()),
            machine_key: Some("ab".into()),
            credential: Some("topsecret".into()),
            folder: Some(PathBuf::from("/a b/c")),
            fingerprint: Some("AB CD".into()),
            machine_version: Some("0.2.0".into()),
            machine_protocol: Some(1),
            machine_folder: Some("~/shared".into()),
            code_hash: Some("ff".into()),
            stun: Some("stun.example:3478".into()),
            direct: Some("off".into()),
            platform_id: Some("env-1".into()),
            platform: Some("https://p.example".into()),
        };
        let d = tempdir("rt");
        c.save(&d).unwrap();
        assert_eq!(Config::load(&d), c);
        assert!(!format!("{c:?}").contains("topsecret"));
    }

    #[test]
    fn line_breaks_are_refused_and_the_old_file_stays() {
        let d = tempdir("nl");
        let good = Config {
            machine: Some("wss://m".into()),
            machine_key: Some("ab".into()),
            credential: Some("c".into()),
            ..Config::default()
        };
        good.save(&d).unwrap();
        let before = std::fs::read(Config::path(&d)).unwrap();
        for bad in ["shown\nmachine_key=other", "a\n\nb", "a\rb", "a\r\nb"] {
            let mut c = good.clone();
            c.fingerprint = Some(bad.into());
            assert!(c.save(&d).is_err(), "{bad:?}");
        }
        assert_eq!(std::fs::read(Config::path(&d)).unwrap(), before);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn failed_replacement_keeps_old_bytes_and_success_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempdir("rep");
        let mut c = Config {
            machine: Some("wss://m".into()),
            machine_key: Some("ab".into()),
            credential: Some("c".into()),
            ..Config::default()
        };
        c.save(&d).unwrap();
        let before = std::fs::read(Config::path(&d)).unwrap();
        // a directory squatting on the temporary name makes the replacement fail after the old file is intact
        let tmp = d.join(format!("config.new.{}", std::process::id()));
        std::fs::create_dir(&tmp).unwrap();
        c.folder = Some(PathBuf::from("/x"));
        assert!(c.save(&d).is_err());
        assert_eq!(std::fs::read(Config::path(&d)).unwrap(), before);
        std::fs::remove_dir(&tmp).unwrap();
        c.save(&d).unwrap();
        assert_eq!(Config::load(&d), c);
        let mode = std::fs::metadata(Config::path(&d))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!tmp.exists());
    }

    fn tempdir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-cfg-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}
