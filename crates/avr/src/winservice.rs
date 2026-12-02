// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The background service on Windows: a Task Scheduler task that starts at the signed-in user's logon, runs as that user with no extra rights
//! and no stored password, and is restarted if it stops. Install, stop and state use `schtasks.exe` with fixed arguments; the task itself is
//! an XML file we write (`/XML`), so no path of ours is ever pasted into a command line the Task Scheduler reads as text, and nothing a peer
//! sends is in it.
//!
//! This file builds on every system so it is tested everywhere with a stand-in for `schtasks.exe`; only Windows runs the real one.

use std::path::{Path, PathBuf};

use crate::provider::words;
use crate::service::{label, ServiceDef, ServiceManager, State};

/// The system calls the manager makes, so a test can stand in for Windows.
pub trait TaskHost {
    /// Run `schtasks.exe` with these arguments. Returns (success, its words), bounded in time.
    fn schtasks(&self, args: &[String]) -> Result<(bool, String), String>;
    /// The SID of the signed-in user, as text.
    fn user_sid(&self) -> Result<String, String>;
}

/// The Task Scheduler as a [`ServiceManager`].
pub struct TaskScheduler<H: TaskHost> {
    host: H,
    /// Where the task's XML is kept (our own folder, under the settings).
    dir: PathBuf,
}

impl<H: TaskHost> TaskScheduler<H> {
    pub fn new(host: H, dir: PathBuf) -> TaskScheduler<H> {
        TaskScheduler { host, dir }
    }

    /// The name of this user's task. Task names are one list for the whole computer, so the user's SID is part of the name: two accounts
    /// on one computer each have their own task, and neither can install over, stop or remove the other's.
    fn task(&self, machine: Option<&str>) -> Result<String, String> {
        task_name(machine, &self.host.user_sid()?)
    }

    fn xml_path(&self, task: &str) -> PathBuf {
        self.dir.join(format!("{task}.xml"))
    }
}

/// The task's name: the service's label (`<program>.<machine id>`, or `<program>.host` for the paired computers' service), a dot, and the SID of the
/// user it is for (`link.host.S-1-5-21-...`). Only letters, digits, `.`, `-` and `_` are allowed, so the name is one plain word to the Task Scheduler.
pub fn task_name(machine: Option<&str>, sid: &str) -> Result<String, String> {
    if !link_core::acl::is_sid(sid) {
        return Err("the account's identifier is not in a form that can be used".into());
    }
    let n = label(machine);
    if n.is_empty()
        || !n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(format!(
            "{n:?} cannot be used as the name of a scheduled task"
        ));
    }
    Ok(format!("{n}.{sid}"))
}

/// The argument vectors for `schtasks.exe`, in one place so a test pins them exactly.
pub mod argv {
    pub fn end(task: &str) -> Vec<String> {
        vec!["/End".into(), "/TN".into(), task.into()]
    }
    pub fn create(task: &str, xml: &str) -> Vec<String> {
        vec![
            "/Create".into(),
            "/TN".into(),
            task.into(),
            "/XML".into(),
            xml.into(),
            "/F".into(),
        ]
    }
    pub fn run(task: &str) -> Vec<String> {
        vec!["/Run".into(), "/TN".into(), task.into()]
    }
    pub fn delete(task: &str) -> Vec<String> {
        vec!["/Delete".into(), "/TN".into(), task.into(), "/F".into()]
    }
    pub fn query(task: &str) -> Vec<String> {
        vec![
            "/Query".into(),
            "/TN".into(),
            task.into(),
            "/FO".into(),
            "CSV".into(),
            "/NH".into(),
        ]
    }
}

/// One argument as the program will read it back (`CommandLineToArgvW`'s rules): quoted when it holds a space or a quote, with backslashes before a
/// quote doubled. Control characters and `%` (which the Task Scheduler would expand as an environment variable) are refused.
pub fn quote_arg(a: &str) -> Result<String, String> {
    if a.chars().any(|c| c.is_control()) {
        return Err(format!("{a:?} has a control character in it"));
    }
    if a.contains('%') {
        return Err(format!(
            "{a} has a % in it, which the Task Scheduler would read as an environment variable; move it to a folder without one"
        ));
    }
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return Ok(a.to_string());
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in a.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    Ok(out)
}

/// Text for an XML element: the five characters that mean something are written as names.
fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The arguments the task starts the program with: `--service` (leave the console window it was given), then what the other services run.
fn task_arguments(d: &ServiceDef) -> Result<String, String> {
    let mut all = d.args();
    all.remove(0); // the program itself is the command
    all.insert(0, "--service".into());
    Ok(all
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Result<Vec<_>, _>>()?
        .join(" "))
}

/// The task definition: starts at `sid`'s logon, runs only while that user is signed in (no password stored), with the rights of an ordinary
/// program, never two at once, started again a minute after it stops.
pub fn task_xml(d: &ServiceDef, sid: &str) -> Result<String, String> {
    if !link_core::acl::is_sid(sid) {
        return Err("the account's identifier is not in a form that can be used".into());
    }
    let exe = d.exe.display().to_string();
    if exe.chars().any(|c| c.is_control() || c == '"' || c == '%') {
        return Err(format!(
            "{exe} cannot be started by the Task Scheduler (a quote, % or control character in its path)"
        ));
    }
    let args = task_arguments(d)?;
    let what = if d.machine.as_deref() == Some(crate::service::HOST_ID) {
        "let paired computers reach this one"
    } else {
        words().unit_description
    };
    let description = format!("{}: {}", words().product, what);
    Ok(format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n",
            "  <RegistrationInfo>\n    <Description>{description}</Description>\n  </RegistrationInfo>\n",
            "  <Triggers>\n    <LogonTrigger>\n      <Enabled>true</Enabled>\n      <UserId>{sid}</UserId>\n    </LogonTrigger>\n  </Triggers>\n",
            "  <Principals>\n    <Principal id=\"Author\">\n      <UserId>{sid}</UserId>\n      <LogonType>InteractiveToken</LogonType>\n      <RunLevel>LeastPrivilege</RunLevel>\n    </Principal>\n  </Principals>\n",
            "  <Settings>\n    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n    <AllowHardTerminate>true</AllowHardTerminate>\n    <StartWhenAvailable>true</StartWhenAvailable>\n    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\n    <AllowStartOnDemand>true</AllowStartOnDemand>\n    <Enabled>true</Enabled>\n    <Hidden>false</Hidden>\n    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n    <RestartOnFailure>\n      <Interval>PT1M</Interval>\n      <Count>999</Count>\n    </RestartOnFailure>\n  </Settings>\n",
            "  <Actions Context=\"Author\">\n    <Exec>\n      <Command>{command}</Command>\n      <Arguments>{arguments}</Arguments>\n    </Exec>\n  </Actions>\n",
            "</Task>\n"
        ),
        description = xml(&description),
        sid = sid,
        command = xml(&exe),
        arguments = xml(&args),
    ))
}

/// The file `schtasks /XML` reads: UTF-16, little-endian, with a byte order mark (the form the tool always accepts).
pub fn utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xff, 0xfe];
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

impl<H: TaskHost> ServiceManager for TaskScheduler<H> {
    fn install(&self, def: &ServiceDef) -> Result<(), String> {
        let machine = def.machine.as_deref();
        let sid = self.host.user_sid()?;
        let task = task_name(machine, &sid)?;
        let bytes = utf16le_with_bom(&task_xml(def, &sid)?);
        let path = self.xml_path(&task);
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        if std::fs::read(&path).ok().as_deref() != Some(bytes.as_slice()) {
            std::fs::write(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let _ = self.host.schtasks(&argv::end(&task)); // not running is fine
        let xml_file = path.display().to_string();
        let (ok, out) = self.host.schtasks(&argv::create(&task, &xml_file))?;
        if !ok {
            return Err(format!("schtasks could not create the task ({out})"));
        }
        let (ok, out) = self.host.schtasks(&argv::run(&task))?;
        if !ok {
            return Err(format!("schtasks could not start the task ({out})"));
        }
        Ok(())
    }

    fn stop(&self, machine: Option<&str>) -> Result<(), String> {
        let task = self.task(machine)?;
        if matches!(self.state(machine), State::NotInstalled) {
            return Ok(());
        }
        let _ = self.host.schtasks(&argv::end(&task));
        let (ok, out) = self.host.schtasks(&argv::delete(&task))?;
        if !ok {
            return Err(format!("schtasks could not remove the task ({out})"));
        }
        let _ = std::fs::remove_file(self.xml_path(&task));
        Ok(())
    }

    fn state(&self, machine: Option<&str>) -> State {
        let task = match self.task(machine) {
            Ok(t) => t,
            Err(e) => return State::Unknown(e),
        };
        match self.host.schtasks(&argv::query(&task)) {
            // not found: the tool exits non-zero
            Ok((false, _)) => State::NotInstalled,
            Ok((true, out)) => state_of(&out),
            Err(e) => State::Unknown(e),
        }
    }

    fn remove_legacy(&self) -> Result<Option<String>, String> {
        Ok(None) // the program never ran as anything else on Windows
    }

    fn advice(&self) -> Option<String> {
        None
    }
}

/// The state from the one CSV line `schtasks /Query /FO CSV /NH` prints: `"\task","next run","Status"`. The word is the system's language, so
/// only the English ones are understood; any other is reported as it is.
fn state_of(out: &str) -> State {
    let line = out
        .lines()
        .find(|l| l.trim_start().starts_with('"'))
        .unwrap_or("");
    let status = line
        .trim()
        .trim_matches('"')
        .rsplit("\",\"")
        .next()
        .unwrap_or("")
        .trim();
    match status {
        "Running" => State::Running,
        "Ready" | "Disabled" | "Queued" => State::Stopped,
        "" => State::Unknown("no status".into()),
        other => State::Unknown(other.to_string()),
    }
}

/// `schtasks.exe` from the system folder, never found by searching the path or the current folder.
#[cfg(windows)]
pub fn schtasks_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("schtasks.exe")
}

/// The real Task Scheduler of this computer.
#[cfg(windows)]
pub struct RealHost;

#[cfg(windows)]
impl TaskHost for RealHost {
    fn schtasks(&self, args: &[String]) -> Result<(bool, String), String> {
        crate::service::run_program(&schtasks_path(), args)
    }

    fn user_sid(&self) -> Result<String, String> {
        link_core::current_user_sid().map_err(|e| format!("cannot tell which user this is: {e}"))
    }
}

/// Where the task files are kept: under the settings.
pub fn dir_under(config: &Path) -> PathBuf {
    config.join("service")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const SID: &str = "S-1-5-21-111-222-333-1001";
    const TASK: &str = "link.host.S-1-5-21-111-222-333-1001";

    /// A Task Scheduler made up for a test: records every call and answers from a list.
    struct Fake {
        calls: Mutex<Vec<Vec<String>>>,
        /// What the query says, if the task exists (`None`: not found).
        task: Mutex<Option<String>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                calls: Mutex::new(Vec::new()),
                task: Mutex::new(None),
            }
        }
        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl TaskHost for &Fake {
        fn schtasks(&self, args: &[String]) -> Result<(bool, String), String> {
            self.calls.lock().unwrap().push(args.to_vec());
            match args[0].as_str() {
                "/Create" => {
                    *self.task.lock().unwrap() = Some("Ready".into());
                    Ok((true, "SUCCESS".into()))
                }
                "/Delete" => {
                    *self.task.lock().unwrap() = None;
                    Ok((true, "SUCCESS".into()))
                }
                "/Query" => match &*self.task.lock().unwrap() {
                    Some(s) => Ok((true, format!("\"\\link.host\",\"N/A\",\"{s}\""))),
                    None => Ok((
                        false,
                        "ERROR: The system cannot find the file specified.".into(),
                    )),
                },
                _ => Ok((true, String::new())),
            }
        }
        fn user_sid(&self) -> Result<String, String> {
            Ok(SID.into())
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-win-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn def(exe: &str, config: Option<&str>, machine: Option<&str>) -> ServiceDef {
        ServiceDef {
            exe: PathBuf::from(exe),
            config_dir: config.map(PathBuf::from),
            machine: machine.map(str::to_string),
            log: PathBuf::from("unused"),
        }
    }

    /// The reference reader: how a program splits its command line (the rules of `CommandLineToArgvW` for everything after the program name).
    fn split(line: &str) -> Vec<String> {
        let chars: Vec<char> = line.chars().collect();
        let (mut out, mut cur, mut have, mut quoted, mut i) =
            (Vec::new(), String::new(), false, false, 0);
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' {
                let mut n = 0;
                while i < chars.len() && chars[i] == '\\' {
                    n += 1;
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    cur.push_str(&"\\".repeat(n / 2));
                    if n % 2 == 1 {
                        cur.push('"');
                        i += 1;
                    }
                } else {
                    cur.push_str(&"\\".repeat(n));
                }
                have = true;
                continue;
            }
            if c == '"' {
                quoted = !quoted;
                have = true;
            } else if (c == ' ' || c == '\t') && !quoted {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            } else {
                cur.push(c);
                have = true;
            }
            i += 1;
        }
        if have {
            out.push(cur);
        }
        out
    }

    #[test]
    fn the_task_is_named_like_the_other_services_and_is_one_plain_word() {
        assert_eq!(task_name(Some("host"), SID).unwrap(), TASK);
        assert_eq!(
            task_name(Some("ab12"), SID).unwrap(),
            "link.ab12.S-1-5-21-111-222-333-1001"
        );
        assert_eq!(
            task_name(None, SID).unwrap(),
            "link.S-1-5-21-111-222-333-1001"
        );
        assert!(task_name(Some("a b"), SID).is_err());
        assert!(task_name(Some("x\\y"), SID).is_err());
        assert!(task_name(Some("x&y"), SID).is_err());
        for bad in ["", "alice", "S-1-5-21\\x", "S-1-5-21 x", "S-1-5-21-1&calc"] {
            assert!(task_name(Some("host"), bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_exact_commands_for_install_stop_and_state_are_fixed() {
        let d = tmp("argv");
        let fake = Fake::new();
        let m = TaskScheduler::new(&fake, d.clone());
        m.install(&def(r"C:\Tools\hopwire.exe", None, Some("host")))
            .unwrap();
        let xml = d.join(format!("{TASK}.xml")).display().to_string();
        assert_eq!(
            fake.calls(),
            vec![
                vec!["/End", "/TN", TASK],
                vec!["/Create", "/TN", TASK, "/XML", xml.as_str(), "/F"],
                vec!["/Run", "/TN", TASK],
            ]
        );
        assert_eq!(m.state(Some("host")), State::Stopped); // "Ready": installed, not running now
        *fake.task.lock().unwrap() = Some("Running".into());
        assert_eq!(m.state(Some("host")), State::Running);
        fake.calls.lock().unwrap().clear();
        m.stop(Some("host")).unwrap();
        assert_eq!(
            fake.calls(),
            vec![
                vec!["/Query", "/TN", TASK, "/FO", "CSV", "/NH"],
                vec!["/End", "/TN", TASK],
                vec!["/Delete", "/TN", TASK, "/F"],
            ]
        );
        assert!(
            !d.join(format!("{TASK}.xml")).exists(),
            "the file goes with the task"
        );
        assert_eq!(m.state(Some("host")), State::NotInstalled);
        // stopping what is not there runs nothing but the question
        fake.calls.lock().unwrap().clear();
        m.stop(Some("host")).unwrap();
        assert_eq!(fake.calls().len(), 1);
        let _ = std::fs::remove_dir_all(d);
    }

    /// One computer's Task Scheduler, shared by two accounts: tasks by name, the calls each account made, and who is asking.
    struct Shared {
        tasks: Mutex<std::collections::HashMap<String, String>>,
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    struct Account<'a> {
        sid: &'a str,
        shared: &'a Shared,
    }

    impl TaskHost for Account<'_> {
        fn schtasks(&self, args: &[String]) -> Result<(bool, String), String> {
            self.shared
                .calls
                .lock()
                .unwrap()
                .push((self.sid.to_string(), args.to_vec()));
            let mut tasks = self.shared.tasks.lock().unwrap();
            let name = args.get(2).cloned().unwrap_or_default();
            match args[0].as_str() {
                // the real tool: the name is one list for the whole computer, and one account cannot replace another's task
                "/Create" if tasks.contains_key(&name) && !name.contains(self.sid) => {
                    Ok((false, "ERROR: Access is denied.".into()))
                }
                "/Create" => {
                    tasks.insert(name, "Ready".into());
                    Ok((true, "SUCCESS".into()))
                }
                "/Delete" => Ok((tasks.remove(&name).is_some(), String::new())),
                "/Query" => match tasks.get(&name) {
                    Some(s) => Ok((true, format!("\"\\{name}\",\"N/A\",\"{s}\""))),
                    None => Ok((false, "ERROR: not found".into())),
                },
                _ => Ok((true, String::new())),
            }
        }
        fn user_sid(&self) -> Result<String, String> {
            Ok(self.sid.into())
        }
    }

    #[test]
    fn two_accounts_on_one_computer_have_tasks_of_their_own() {
        const ANN: &str = "S-1-5-21-111-222-333-1001";
        const BOB: &str = "S-1-5-21-111-222-333-1002";
        let shared = Shared {
            tasks: Mutex::new(Default::default()),
            calls: Mutex::new(Vec::new()),
        };
        let (da, db) = (tmp("ann"), tmp("bob"));
        let ann = TaskScheduler::new(
            Account {
                sid: ANN,
                shared: &shared,
            },
            da.clone(),
        );
        let bob = TaskScheduler::new(
            Account {
                sid: BOB,
                shared: &shared,
            },
            db.clone(),
        );
        let d = def(r"C:\Tools\hopwire.exe", None, Some("host"));
        ann.install(&d).unwrap();
        bob.install(&d).unwrap(); // not "access denied": a different name
        assert_eq!(shared.tasks.lock().unwrap().len(), 2);
        // every call an account made names a task with its own SID, and only that
        for (who, args) in shared.calls.lock().unwrap().iter() {
            assert!(args[2].ends_with(who.as_str()), "{who} touched {}", args[2]);
        }
        // one account removing its task leaves the other's alone
        bob.stop(Some("host")).unwrap();
        assert_eq!(ann.state(Some("host")), State::Stopped);
        assert_eq!(bob.state(Some("host")), State::NotInstalled);
        assert!(da.join(format!("link.host.{ANN}.xml")).exists());
        assert!(!db.join(format!("link.host.{BOB}.xml")).exists());
        ann.stop(Some("host")).unwrap();
        assert!(shared.tasks.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(da);
        let _ = std::fs::remove_dir_all(db);
    }

    #[test]
    fn the_task_starts_at_this_users_logon_with_no_password_and_no_extra_rights() {
        let x = task_xml(&def(r"C:\Tools\hopwire.exe", None, Some("host")), SID).unwrap();
        assert!(
            x.contains(&format!(
                "<LogonTrigger>\n      <Enabled>true</Enabled>\n      <UserId>{SID}</UserId>"
            )),
            "{x}"
        );
        assert!(x.contains("<LogonType>InteractiveToken</LogonType>"), "{x}");
        assert!(x.contains("<RunLevel>LeastPrivilege</RunLevel>"), "{x}");
        assert!(x.contains("<RestartOnFailure>"), "{x}");
        assert!(
            x.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"),
            "{x}"
        );
        assert!(
            x.contains("<Command>C:\\Tools\\hopwire.exe</Command>"),
            "{x}"
        );
        assert!(x.contains("<Arguments>--service host</Arguments>"), "{x}");
        for never in ["<Password>", "S4U", "HighestAvailable", "<GroupId>"] {
            assert!(!x.contains(never), "{never} in {x}");
        }
        // the machine's own service and a settings folder somewhere else
        let x = task_xml(
            &def(r"C:\Tools\hopwire.exe", Some(r"D:\cfg"), Some("ab12")),
            SID,
        )
        .unwrap();
        assert!(
            x.contains("<Arguments>--service --config-dir D:\\cfg run ab12</Arguments>"),
            "{x}"
        );
    }

    #[test]
    fn a_path_with_spaces_quotes_or_markup_cannot_change_the_command() {
        for cfg in [
            r"C:\Users\Ann Lee\AppData\Roaming\link",
            r"D:\a & b\<x>\link",
            r#"C:\odd "name"\link"#,
            r"C:\ends\with\backslash\",
            r"C:\ends with space\and\backslash\",
            r"\\server\share\my cfg",
            "C:\\Users\\Åse\\link",
        ] {
            let d = def(
                r"C:\Program Files\Hop & Wire\hopwire.exe",
                Some(cfg),
                Some("ab12"),
            );
            let x = task_xml(&d, SID).unwrap();
            // the XML is well formed: the only markup is ours
            assert!(
                x.contains("<Command>C:\\Program Files\\Hop &amp; Wire\\hopwire.exe</Command>"),
                "{x}"
            );
            let args = x
                .split("<Arguments>")
                .nth(1)
                .and_then(|r| r.split("</Arguments>").next())
                .unwrap()
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&");
            assert_eq!(
                split(&args),
                vec!["--service", "--config-dir", cfg, "run", "ab12"],
                "{cfg}"
            );
            assert!(
                !x.replace("&amp;", "")
                    .replace("&lt;", "")
                    .replace("&gt;", "")
                    .replace("&quot;", "")
                    .replace("&apos;", "")
                    .contains(" & "),
                "{x}"
            );
        }
    }

    #[test]
    fn arguments_that_cannot_be_passed_safely_are_refused() {
        for bad_cfg in ["C:\\a\nb", "C:\\100%\\x", "C:\\a\u{0}b"] {
            let e = task_xml(&def(r"C:\hopwire.exe", Some(bad_cfg), None), SID).unwrap_err();
            assert!(!e.is_empty());
        }
        for bad_exe in [
            r#"C:\a"b\hopwire.exe"#,
            "C:\\100%\\hopwire.exe",
            "C:\\a\nb.exe",
        ] {
            assert!(
                task_xml(&def(bad_exe, None, None), SID).is_err(),
                "{bad_exe:?}"
            );
        }
        assert!(task_xml(&def(r"C:\h.exe", None, None), "S-1-5-21-1)(A;;FA;;;WD").is_err());
    }

    #[test]
    fn quoting_round_trips_the_awkward_cases() {
        for a in [
            "plain",
            "with space",
            "",
            r"back\slash",
            r"ends\",
            r"ends with space\",
            r#"quote"inside"#,
            r#"\"already"#,
            r#"a\\"b"#,
            "ünï cödé",
            "a&b<c>d",
        ] {
            let q = quote_arg(a).unwrap();
            assert_eq!(split(&q), vec![a.to_string()], "{a:?} -> {q}");
        }
        assert!(quote_arg("50%").is_err());
        assert!(quote_arg("a\r\nb").is_err());
        assert!(quote_arg("tab\there").is_err());
    }

    #[test]
    fn the_file_for_schtasks_is_utf16_with_a_byte_order_mark() {
        let b = utf16le_with_bom("<a>é</a>");
        assert_eq!(&b[..2], &[0xff, 0xfe]);
        assert_eq!(&b[2..6], &[b'<', 0, b'a', 0]);
        assert_eq!(b.len(), 2 + 2 * "<a>é</a>".chars().count());
    }

    #[test]
    fn installing_twice_with_the_same_definition_rewrites_nothing_and_a_refusal_is_an_error() {
        let d = tmp("twice");
        let fake = Fake::new();
        let m = TaskScheduler::new(&fake, d.clone());
        let def = def(r"C:\Tools\hopwire.exe", None, Some("host"));
        m.install(&def).unwrap();
        let written = std::fs::metadata(d.join(format!("{TASK}.xml")))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        m.install(&def).unwrap();
        assert_eq!(
            std::fs::metadata(d.join(format!("{TASK}.xml")))
                .unwrap()
                .modified()
                .unwrap(),
            written
        );
        // the tool refusing to create the task
        struct Refusing;
        impl TaskHost for Refusing {
            fn schtasks(&self, a: &[String]) -> Result<(bool, String), String> {
                Ok((a[0] != "/Create", "ERROR: Access is denied.".into()))
            }
            fn user_sid(&self) -> Result<String, String> {
                Ok(SID.into())
            }
        }
        let e = TaskScheduler::new(Refusing, d.clone())
            .install(&def)
            .unwrap_err();
        assert!(
            e.contains("could not create the task") && e.contains("Access is denied"),
            "{e}"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn what_the_query_says_is_read_with_the_languages_it_can_and_reported_otherwise() {
        assert_eq!(
            state_of("\"\\link.host\",\"N/A\",\"Running\""),
            State::Running
        );
        assert_eq!(
            state_of("\"\\link.host\",\"N/A\",\"Disabled\""),
            State::Stopped
        );
        assert_eq!(
            state_of("\"\\link.host\",\"N/A\",\"Kjører\""),
            State::Unknown("Kjører".into())
        );
        assert!(matches!(state_of(""), State::Unknown(_)));
    }
}
