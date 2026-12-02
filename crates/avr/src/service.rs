// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The per-user background service that runs `avr run`: a launchd LaunchAgent on a Mac, a
//! `systemd --user` unit on Linux. No sudo, nothing in the files but paths (the service reads the 0600 config).
//! Calls to the service manager use fixed arguments built from our own paths, never from the peer's text,
//! and go through `ServiceManager` so tests never touch the real `launchctl` / `systemctl`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::provider::words;

/// The launchd label of the one-machine service, and the systemd unit of it.
pub fn label_base() -> &'static str {
    words().label
}
pub fn unit() -> &'static str {
    words().unit
}
/// The names the program had before it was called what it is called now (0.1.3 and earlier). Only the migration reads them.
pub fn legacy_label() -> &'static str {
    words().legacy_label
}
pub fn legacy_unit() -> &'static str {
    words().legacy_unit
}

/// The unit name for a machine (`<program>-<id>.service`), or the one-machine name older versions used (`<program>.service`).
pub fn unit_name(machine: Option<&str>) -> String {
    match machine {
        Some(m) => format!("{}{m}.service", words().unit_prefix),
        None => unit().to_string(),
    }
}

/// The launchd label for a machine, or the one-machine label older versions used.
pub fn label(machine: Option<&str>) -> String {
    match machine {
        Some(m) => format!("{}.{m}", label_base()),
        None => label_base().to_string(),
    }
}

/// The id the service for paired computers goes by (`<exe> host`, `docs/anyend.md`). A machine's id is hex digits, so no machine has it.
pub const HOST_ID: &str = "host";

/// What the service runs: `<exe> [--config-dir <dir>] run [<machine id>]`, or `<exe> [--config-dir <dir>] host` for the paired computers' service.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceDef {
    pub exe: PathBuf,
    /// Only when the config is not in the default place.
    pub config_dir: Option<PathBuf>,
    /// The machine this service shares with (its id); `None` is the one-machine service older versions installed.
    pub machine: Option<String>,
    /// Where launchd writes the program's messages (the Mac has no journal).
    pub log: PathBuf,
}

impl ServiceDef {
    pub(crate) fn args(&self) -> Vec<String> {
        let mut a = vec![self.exe.display().to_string()];
        if let Some(d) = &self.config_dir {
            a.push("--config-dir".into());
            a.push(d.display().to_string());
        }
        if self.machine.as_deref() == Some(HOST_ID) {
            a.push("host".into());
            return a;
        }
        a.push("run".into());
        if let Some(m) = &self.machine {
            a.push(m.clone());
        }
        a
    }
}

/// systemd splits ExecStart on spaces; inside double quotes `\`, `"`, `%` and `$` need escaping.
fn systemd_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '%' => o.push_str("%%"),
            '$' => o.push_str("$$"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn systemd_unit(d: &ServiceDef) -> String {
    let exec = d
        .args()
        .iter()
        .map(|a| systemd_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    let what = if d.machine.as_deref() == Some(HOST_ID) {
        "let paired computers reach this one"
    } else {
        words().unit_description
    };
    format!(
        "[Unit]\nDescription={}: {}\nAfter=network-online.target\n\n[Service]\nExecStart={exec}\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
        words().product,
        what
    )
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn launchd_plist(d: &ServiceDef) -> String {
    let args: String = d
        .args()
        .iter()
        .map(|a| format!("    <string>{}</string>\n", xml(a)))
        .collect();
    let log = xml(&d.log.display().to_string());
    let label = xml(&label(d.machine.as_deref()));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{label}</string>\n  <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <true/>\n  <key>StandardOutPath</key>\n  <string>{log}</string>\n  <key>StandardErrorPath</key>\n  <string>{log}</string>\n</dict>\n</plist>\n"
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Running,
    Stopped,
    NotInstalled,
    Unknown(String),
}

impl State {
    pub fn words(&self) -> String {
        match self {
            State::Running => "running in the background".into(),
            State::Stopped => "installed but not running".into(),
            State::NotInstalled => "not installed".into(),
            State::Unknown(w) => format!("unknown ({w})"),
        }
    }
}

pub trait ServiceManager {
    /// Write the service file (only if it differs), then enable it and (re)start it.
    fn install(&self, def: &ServiceDef) -> Result<(), String>;
    /// Stop it and keep it from starting again. Not an error when it is not installed.
    fn stop(&self, machine: Option<&str>) -> Result<(), String>;
    fn state(&self, machine: Option<&str>) -> State;
    /// Stop and remove the background service the program had under its old name (avlink), if one is there.
    /// Not an error when there is none. Says what it did, for the person.
    fn remove_legacy(&self) -> Result<Option<String>, String>;
    /// Plain-words advice after `install`, e.g. about starting at boot. `None` when there is none.
    fn advice(&self) -> Option<String>;
}

/// For `--no-service` and for computers with no service manager: nothing is installed.
pub struct NoService;

impl ServiceManager for NoService {
    fn install(&self, _: &ServiceDef) -> Result<(), String> {
        Ok(())
    }
    fn stop(&self, _: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn state(&self, _: Option<&str>) -> State {
        State::NotInstalled
    }
    fn remove_legacy(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn advice(&self) -> Option<String> {
        None
    }
}

/// Run a program with fixed arguments, bounded in time. Returns (success, combined output).
fn run_cmd(prog: &str, args: &[&str]) -> Result<(bool, String), String> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {prog}: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(st) => {
                let o = child.wait_with_output().map_err(|e| e.to_string())?;
                let mut text = String::from_utf8_lossy(&o.stdout).to_string();
                text.push_str(&String::from_utf8_lossy(&o.stderr));
                return Ok((st.success(), text.trim().to_string()));
            }
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{prog} did not answer in time"));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Like `run_cmd` for a program given as a path (Windows: the one in the system folder).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn run_program(prog: &Path, args: &[String]) -> Result<(bool, String), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cmd(&prog.display().to_string(), &args)
}

fn write_if_changed(path: &Path, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(text) {
        return Ok(());
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

pub struct Systemd {
    units: PathBuf,
    legacy_unit: PathBuf,
    /// `systemctl`; tests point it at a recorder.
    ctl_prog: String,
}

impl Systemd {
    pub fn new(home: &Path) -> Systemd {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Systemd::at(&base, "systemctl")
    }
    fn at(base: &Path, ctl_prog: &str) -> Systemd {
        Systemd {
            units: base.join("systemd/user"),
            legacy_unit: base.join("systemd/user").join(legacy_unit()),
            ctl_prog: ctl_prog.to_string(),
        }
    }
    fn unit(&self, machine: Option<&str>) -> PathBuf {
        self.units.join(unit_name(machine))
    }
    fn ctl(&self, args: &[&str]) -> Result<(bool, String), String> {
        let mut a = vec!["--user"];
        a.extend_from_slice(args);
        run_cmd(&self.ctl_prog, &a)
    }
}

impl ServiceManager for Systemd {
    fn install(&self, def: &ServiceDef) -> Result<(), String> {
        let unit = unit_name(def.machine.as_deref());
        write_if_changed(&self.unit(def.machine.as_deref()), &systemd_unit(def))?;
        let (ok, out) = self.ctl(&["daemon-reload"])?;
        if !ok {
            return Err(format!("systemctl --user is not available here ({out})"));
        }
        for args in [["enable", unit.as_str()], ["restart", unit.as_str()]] {
            let (ok, out) = self.ctl(&args)?;
            if !ok {
                return Err(format!("systemctl --user {} failed ({out})", args[0]));
            }
        }
        Ok(())
    }
    fn stop(&self, machine: Option<&str>) -> Result<(), String> {
        if !self.unit(machine).exists() {
            return Ok(());
        }
        let (ok, out) = self.ctl(&["disable", "--now", &unit_name(machine)])?;
        if !ok {
            return Err(format!("systemctl --user disable failed ({out})"));
        }
        if machine.is_none() {
            // the one-machine unit of older versions: gone for good, so the move to per-machine units is done once
            std::fs::remove_file(self.unit(None))
                .map_err(|e| format!("{}: {e}", self.unit(None).display()))?;
            let _ = self.ctl(&["daemon-reload"]);
        }
        Ok(())
    }
    fn state(&self, machine: Option<&str>) -> State {
        if !self.unit(machine).exists() {
            return State::NotInstalled;
        }
        match self.ctl(&["is-active", &unit_name(machine)]) {
            Ok((true, _)) => State::Running,
            Ok((false, out)) if out == "inactive" || out == "failed" => State::Stopped,
            Ok((false, out)) => State::Unknown(out),
            Err(e) => State::Unknown(e),
        }
    }
    fn remove_legacy(&self) -> Result<Option<String>, String> {
        if !self.legacy_unit.exists() {
            return Ok(None);
        }
        // Stop it first so two copies never share at once. If it cannot be stopped, keep its unit so the
        // person (and a re-run) still sees it, and fail: the old process may still be sharing.
        let (ok, out) = self.ctl(&["disable", "--now", legacy_unit()])?;
        if !ok {
            return Err(format!(
                "systemctl --user could not stop {} ({out})",
                legacy_unit()
            ));
        }
        std::fs::remove_file(&self.legacy_unit)
            .map_err(|e| format!("{}: {e}", self.legacy_unit.display()))?;
        let _ = self.ctl(&["daemon-reload"]);
        Ok(Some(format!(
            "Removed the old background service ({}).",
            legacy_unit()
        )))
    }
    fn advice(&self) -> Option<String> {
        let (ok, out) = run_cmd("loginctl", &["show-user", &whoami(), "-p", "Linger"]).ok()?;
        (ok && out.trim() == "Linger=no").then(|| {
            "To keep sharing after a reboot without logging in first, run this once: loginctl enable-linger".into()
        })
    }
}

fn whoami() -> String {
    std::env::var("USER").unwrap_or_default()
}

pub struct Launchd {
    agents: PathBuf,
    legacy_plist: PathBuf,
    /// `launchctl`; tests point it at a recorder.
    ctl_prog: String,
}

impl Launchd {
    pub fn new(home: &Path) -> Launchd {
        Launchd::at(home, "launchctl")
    }
    fn at(home: &Path, ctl_prog: &str) -> Launchd {
        let agents = home.join("Library/LaunchAgents");
        Launchd {
            agents: agents.clone(),
            legacy_plist: agents.join(format!("{}.plist", legacy_label())),
            ctl_prog: ctl_prog.to_string(),
        }
    }
    fn plist(&self, machine: Option<&str>) -> PathBuf {
        self.agents.join(format!("{}.plist", label(machine)))
    }
    fn domain() -> Result<String, String> {
        let (ok, uid) = run_cmd("id", &["-u"])?;
        if ok && uid.chars().all(|c| c.is_ascii_digit()) && !uid.is_empty() {
            Ok(format!("gui/{uid}"))
        } else {
            Err("cannot tell which user this is".into())
        }
    }
}

impl ServiceManager for Launchd {
    fn install(&self, def: &ServiceDef) -> Result<(), String> {
        let plist_path = self.plist(def.machine.as_deref());
        write_if_changed(&plist_path, &launchd_plist(def))?;
        let domain = Self::domain()?;
        let target = format!("{domain}/{}", label(def.machine.as_deref()));
        let _ = run_cmd(&self.ctl_prog, &["bootout", &target]); // not loaded yet is fine
        let plist = plist_path.display().to_string();
        let (ok, out) = run_cmd(&self.ctl_prog, &["bootstrap", &domain, &plist])?;
        if ok {
            Ok(())
        } else {
            Err(format!("launchctl bootstrap failed ({out})"))
        }
    }
    fn stop(&self, machine: Option<&str>) -> Result<(), String> {
        let plist = self.plist(machine);
        if !plist.exists() {
            return Ok(());
        }
        let target = format!("{}/{}", Self::domain()?, label(machine));
        let _ = run_cmd(&self.ctl_prog, &["bootout", &target]);
        // Remove the file too, so it does not start at the next login.
        std::fs::remove_file(&plist).map_err(|e| format!("{}: {e}", plist.display()))
    }
    fn state(&self, machine: Option<&str>) -> State {
        if !self.plist(machine).exists() {
            return State::NotInstalled;
        }
        let Ok(domain) = Self::domain() else {
            return State::Unknown("no user id".into());
        };
        match run_cmd(
            &self.ctl_prog,
            &["print", &format!("{domain}/{}", label(machine))],
        ) {
            Ok((true, _)) => State::Running,
            Ok((false, _)) => State::Stopped,
            Err(e) => State::Unknown(e),
        }
    }
    fn remove_legacy(&self) -> Result<Option<String>, String> {
        if !self.legacy_plist.exists() {
            return Ok(None);
        }
        let target = format!("{}/{}", Self::domain()?, legacy_label());
        let (ok, out) = run_cmd(&self.ctl_prog, &["bootout", &target])?;
        // A service that is not loaded (rebooted, never started) is already stopped.
        let not_loaded = ["No such process", "Could not find service", "not found"]
            .iter()
            .any(|w| out.contains(w));
        if !ok && !not_loaded {
            return Err(format!(
                "launchctl could not stop {} ({out})",
                legacy_label()
            ));
        }
        std::fs::remove_file(&self.legacy_plist)
            .map_err(|e| format!("{}: {e}", self.legacy_plist.display()))?;
        Ok(Some(format!(
            "Removed the old background service ({}).",
            legacy_label()
        )))
    }
    fn advice(&self) -> Option<String> {
        None
    }
}

/// The manager for this computer's operating system.
pub fn native(home: &Path) -> Box<dyn ServiceManager> {
    #[cfg(windows)]
    {
        let config = crate::platform::config_dir(&crate::platform::System, words())
            .unwrap_or_else(|_| home.join("AppData").join("Roaming").join(words().cache_dir));
        Box::new(crate::winservice::TaskScheduler::new(
            crate::winservice::RealHost,
            crate::winservice::dir_under(&config),
        ))
    }
    #[cfg(not(windows))]
    {
        if std::env::consts::OS == "macos" {
            Box::new(Launchd::new(home))
        } else {
            Box::new(Systemd::new(home))
        }
    }
}

/// How to stop, in plain words, for the OS this runs on.
pub fn how_to_stop() -> String {
    format!("{bin} stop", bin = crate::provider::bin())
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// Records what it is asked; keeps no real service.
    #[derive(Default)]
    pub struct Fake {
        pub calls: Mutex<Vec<String>>,
        /// The installed services, by machine id (`None`: the one-machine service of older versions).
        pub installed: Mutex<std::collections::BTreeMap<Option<String>, ServiceDef>>,
        pub fail_install: bool,
        /// Pretend an old avlink service is there.
        pub has_legacy: bool,
        /// The old service cannot be stopped.
        pub legacy_stuck: bool,
    }

    impl ServiceManager for Fake {
        fn install(&self, def: &ServiceDef) -> Result<(), String> {
            self.calls.lock().unwrap().push("install".into());
            if self.fail_install {
                return Err("systemctl --user is not available here (test)".into());
            }
            self.installed
                .lock()
                .unwrap()
                .insert(def.machine.clone(), def.clone());
            Ok(())
        }
        fn stop(&self, machine: Option<&str>) -> Result<(), String> {
            self.calls.lock().unwrap().push("stop".into());
            self.installed
                .lock()
                .unwrap()
                .remove(&machine.map(str::to_string));
            Ok(())
        }
        fn state(&self, machine: Option<&str>) -> State {
            if self
                .installed
                .lock()
                .unwrap()
                .contains_key(&machine.map(str::to_string))
            {
                State::Running
            } else {
                State::NotInstalled
            }
        }
        fn remove_legacy(&self) -> Result<Option<String>, String> {
            self.calls.lock().unwrap().push("remove_legacy".into());
            if self.legacy_stuck {
                return Err("could not stop avlink.service (test)".into());
            }
            Ok(self
                .has_legacy
                .then(|| "Removed the old background service (fake).".to_string()))
        }
        fn advice(&self) -> Option<String> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in service manager program that records its arguments, so no test reaches the real one.
    /// Writes an executable fake program and returns only once it can be run.
    ///
    /// Another test thread that forks while our write fd is open holds that fd until its own
    /// exec, so running the script right away can fail with ETXTBSY ("Text file busy"). The
    /// script exits at once when `AVR_FAKE_PROBE` is set, so we probe until the kernel lets it
    /// run, with a deadline.
    fn fake_program(path: &Path, body: &str) {
        std::fs::write(
            path,
            format!("#!/bin/sh\n[ -n \"$AVR_FAKE_PROBE\" ] && exit 0\n{body}"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match std::process::Command::new(path)
                .env("AVR_FAKE_PROBE", "1")
                .status()
            {
                Ok(_) => return,
                Err(e) if e.raw_os_error() == Some(26) && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => panic!("cannot run fake program {}: {e}", path.display()),
            }
        }
    }

    fn recorder(dir: &Path) -> (String, PathBuf) {
        let log = dir.join("calls.log");
        let prog = dir.join("fake-ctl");
        fake_program(&prog, &format!("echo \"$@\" >> '{}'\n", log.display()));
        (prog.display().to_string(), log)
    }

    /// Like `recorder`, but the program says it failed.
    fn failing(dir: &Path, say: &str) -> String {
        let prog = dir.join("failing-ctl");
        fake_program(&prog, &format!("echo '{say}'\nexit 1\n"));
        prog.display().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn an_old_service_that_cannot_be_stopped_is_an_error_and_stays_in_place() {
        let d = tmpdir("legacy-stuck");
        let unit_dir = d.join("cfg/systemd/user");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::write(unit_dir.join(legacy_unit()), "[Service]\n").unwrap();
        let m = Systemd::at(&d.join("cfg"), &failing(&d, "Failed to stop"));
        let e = m.remove_legacy().unwrap_err();
        assert!(
            e.contains(&format!("could not stop {}", legacy_unit())),
            "{e}"
        );
        assert!(
            unit_dir.join(legacy_unit()).exists(),
            "kept, so it is not forgotten"
        );
        // no service manager at all is also an error, not a silent success
        let m = Systemd::at(&d.join("cfg"), "/no/such/systemctl");
        assert!(m.remove_legacy().is_err());
        assert!(unit_dir.join(legacy_unit()).exists());

        let agents = d.join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        let plist = agents.join(format!("{}.plist", legacy_label()));
        std::fs::write(&plist, "x").unwrap();
        let m = Launchd::at(&d, &failing(&d, "Boot-out failed: 5: Input/output error"));
        assert!(m.remove_legacy().is_err());
        assert!(plist.exists());
        // not loaded is fine: already stopped
        let m = Launchd::at(&d, &failing(&d, "Boot-out failed: 3: No such process"));
        assert!(m.remove_legacy().unwrap().is_some());
        assert!(!plist.exists());
    }

    #[cfg(unix)]
    #[test]
    fn stopping_the_one_machine_service_removes_its_unit_so_the_move_happens_once() {
        let d = tmpdir("bare-unit");
        let (prog, _log) = recorder(&d);
        let m = Systemd::at(&d.join("cfg"), &prog);
        let unit_dir = d.join("cfg/systemd/user");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::write(unit_dir.join(unit_name(None)), "[Service]\n").unwrap();
        assert_ne!(m.state(None), State::NotInstalled);
        m.stop(None).unwrap();
        assert_eq!(
            m.state(None),
            State::NotInstalled,
            "a second setup sees nothing to move"
        );
        // a machine's own unit stays, so `avr status` can say it is stopped
        std::fs::write(unit_dir.join(unit_name(Some("ab12"))), "[Service]\n").unwrap();
        m.stop(Some("ab12")).unwrap();
        assert!(unit_dir.join(unit_name(Some("ab12"))).exists());
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-svc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    #[test]
    fn the_old_systemd_service_is_stopped_and_removed_and_a_computer_without_one_is_left_alone() {
        let d = tmpdir("legacy-systemd");
        let (prog, log) = recorder(&d);
        let m = Systemd::at(&d.join("cfg"), &prog);
        assert_eq!(m.remove_legacy(), Ok(None));
        assert!(!log.exists(), "nothing to remove, nothing run");
        let unit_dir = d.join("cfg/systemd/user");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::write(unit_dir.join(legacy_unit()), "[Service]\n").unwrap();
        std::fs::write(unit_dir.join(unit()), "[Service]\n").unwrap();
        let said = m.remove_legacy().unwrap().unwrap();
        assert!(said.contains(legacy_unit()), "{said}");
        assert!(!unit_dir.join(legacy_unit()).exists());
        assert!(
            unit_dir.join(unit()).exists(),
            "the new unit is not touched"
        );
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains(&format!("--user disable --now {}", legacy_unit())),
            "{calls}"
        );
        assert_eq!(m.remove_legacy(), Ok(None), "second time: nothing left");
    }

    #[cfg(unix)]
    #[test]
    fn the_old_launchd_service_is_booted_out_and_removed() {
        let d = tmpdir("legacy-launchd");
        let (prog, log) = recorder(&d);
        let m = Launchd::at(&d, &prog);
        assert_eq!(m.remove_legacy(), Ok(None));
        let agents = d.join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        let plist = format!("{}.plist", legacy_label());
        std::fs::write(agents.join(&plist), "x").unwrap();
        let said = m.remove_legacy().unwrap().unwrap();
        assert!(said.contains(legacy_label()), "{said}");
        assert!(!agents.join(&plist).exists());
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("bootout gui/"));
    }

    fn def() -> ServiceDef {
        ServiceDef {
            exe: PathBuf::from("/Users/Ann Lee/.local/bin/avr"),
            config_dir: Some(PathBuf::from("/Users/Ann Lee/cfg & \"x\"")),
            machine: None,
            log: PathBuf::from("/Users/Ann Lee/Library/Logs/avr.log"),
        }
    }

    #[test]
    fn systemd_unit_is_golden_with_spaces_and_quotes() {
        let want = format!("[Unit]\nDescription={}: {}\nAfter=network-online.target\n\n[Service]\nExecStart=\"/Users/Ann Lee/.local/bin/avr\" \"--config-dir\" \"/Users/Ann Lee/cfg & \\\"x\\\"\" \"run\"\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n", words().product, words().unit_description);
        assert_eq!(systemd_unit(&def()), want);
    }

    #[test]
    fn systemd_escapes_percent_and_dollar() {
        assert_eq!(systemd_quote("/a%b$c"), "\"/a%%b$$c\"");
    }

    #[test]
    fn launchd_plist_is_golden_with_spaces_and_xml_escapes() {
        let want = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/Ann Lee/.local/bin/avr</string>
    <string>--config-dir</string>
    <string>/Users/Ann Lee/cfg &amp; "x"</string>
    <string>run</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>/Users/Ann Lee/Library/Logs/avr.log</string>
  <key>StandardErrorPath</key>
  <string>/Users/Ann Lee/Library/Logs/avr.log</string>
</dict>
</plist>
"#,
            label_base()
        );
        assert_eq!(launchd_plist(&def()), want);
    }

    #[test]
    fn no_config_dir_means_no_flag() {
        let mut d = def();
        d.config_dir = None;
        assert_eq!(d.args(), vec!["/Users/Ann Lee/.local/bin/avr", "run"]);
    }

    #[test]
    fn service_files_hold_no_secret_fields() {
        for t in [systemd_unit(&def()), launchd_plist(&def())] {
            assert!(!t.to_lowercase().contains("credential"));
        }
    }

    #[test]
    fn a_machines_service_has_its_own_name_and_runs_avr_run_with_its_id() {
        let mut d = def();
        d.machine = Some("abcdef012345".into());
        assert_eq!(
            d.args(),
            vec![
                "/Users/Ann Lee/.local/bin/avr",
                "--config-dir",
                "/Users/Ann Lee/cfg & \"x\"",
                "run",
                "abcdef012345"
            ]
        );
        assert_eq!(
            unit_name(Some("abcdef012345")),
            format!("{}abcdef012345.service", words().unit_prefix)
        );
        assert_eq!(
            unit_name(None),
            unit(),
            "the one-machine service of older versions"
        );
        let l = format!("{}.abcdef012345", label_base());
        assert_eq!(label(Some("abcdef012345")), l);
        assert!(launchd_plist(&d).contains(&format!("<string>{l}</string>")));
        assert!(systemd_unit(&d).contains("\"run\" \"abcdef012345\""));
    }
}
