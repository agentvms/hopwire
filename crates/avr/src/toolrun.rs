// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Running one of the system's own tools (`mount_webdav`, `umount`, `net` ...) for `mount`: a program with its own arguments, never a shell,
//! with a deadline on the wait, and what it says cleaned of the server's secret. Shared by the Mac (`macmount.rs`) and Windows
//! (`winmount.rs`) tools; builds on every system so both are tested everywhere.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a tool did: whether it succeeded, and what it said (cleaned, in full: a list is read from it).
#[derive(Debug, Clone)]
pub struct Done {
    pub ok: bool,
    /// The exit status, when the system gives one.
    pub code: Option<i32>,
    pub said: String,
}

impl Done {
    /// What it said, cut short for a message to a person.
    pub fn short(&self) -> String {
        let end = self.said.floor_char_boundary(2000);
        self.said[..end].to_string()
    }
}

/// Run `program` with `args` and wait at most `wait` for it. Its words go to a file (`scratch`) and not a pipe: a helper the tool leaves
/// running would otherwise keep a pipe open and this would wait for it. `clean` is removed from what it said.
pub fn run(
    program: &Path,
    args: &[&OsStr],
    wait: Duration,
    scratch: &Path,
    clean: &[&str],
) -> Result<Done, String> {
    let sink = {
        let mut o = std::fs::OpenOptions::new();
        o.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(scratch)
            .map_err(|e| format!("{}: {e}", scratch.display()))?
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(sink.try_clone().map_err(|e| e.to_string())?)
        .stderr(sink);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes up when the caller has none
    }
    let mut child = cmd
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
    // Bytes, not text: a console tool speaks the computer's OEM code page, and one accented byte in a heading must not erase the rows around it.
    // What cannot be read at all is an error, never an empty answer (an empty list would read as "nothing is open").
    let bytes = std::fs::read(scratch).map_err(|e| {
        let _ = std::fs::remove_file(scratch);
        format!(
            "cannot read what {} said: {e}",
            program
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        )
    })?;
    let _ = std::fs::remove_file(scratch);
    let mut said = String::from_utf8_lossy(&bytes).into_owned();
    for c in clean.iter().filter(|c| !c.is_empty()) {
        said = said.replace(c, "(local address)");
    }
    Ok(Done {
        ok: status.success(),
        code: status.code(),
        said: said.trim().to_string(),
    })
}

/// The secret path of a loopback address (`http://127.0.0.1:<port>/<secret>/`), to be kept out of anything said.
pub fn secret_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split_once('/'))
        .map_or("", |(_, p)| p.trim_matches('/'))
}

/// A file for what one tool says, private to this call.
pub fn scratch(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "avr-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}
