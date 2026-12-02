// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `shell`: an interactive shell on a pty. Machine side (`serve`) and computer side (`run`).
//!
//! The shell is the login shell of the machine's user, or one the computer names with `--shell`, accepted only when
//! `/etc/shells` lists it. It starts as `Command::new(path)` with no arguments: nothing from the computer is
//! ever parsed by a shell. Output is the raw pty stream; keys go in raw.

#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::process::Stdio;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use link_core::msg::{self, MsgReceiver, MsgSender};
#[cfg(unix)]
use link_core::Registry;
use link_core::Stream;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::exec::Ended;
use crate::proto::Msg;
#[cfg(unix)]
use crate::proto::{PIECE, SHELL};
#[cfg(unix)]
use crate::pty::{self, Master};

#[cfg(unix)]
const FIRST: Duration = Duration::from_secs(10);
/// After the shell ends, how long to wait for its last output (a background job can keep the pty open).
#[cfg(unix)]
const DRAIN: Duration = Duration::from_secs(1);

#[cfg(unix)]
pub fn serve(registry: &Registry) {
    registry.handle(SHELL, |stream| {
        tokio::spawn(handle(stream));
    });
}

/// On Windows the shell runs on a pseudo console (`conpty`): PowerShell, `cmd`, or the full path of a program.
#[cfg(windows)]
pub fn serve(registry: &link_core::Registry) {
    crate::conpty::serve(registry);
}

/// The shells `/etc/shells` lists (comments and blanks skipped). Without the file only `/bin/sh`.
#[cfg(unix)]
fn listed_shells() -> Vec<String> {
    match std::fs::read_to_string("/etc/shells") {
        Ok(t) => t
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect(),
        Err(_) => vec!["/bin/sh".to_string()],
    }
}

/// The user's login shell when it is a listed one, else `/bin/sh`.
#[cfg(unix)]
fn default_shell(listed: &[String]) -> String {
    let from_env = std::env::var("SHELL").ok();
    let from_passwd = login_shell_from_passwd();
    [from_env, from_passwd]
        .into_iter()
        .flatten()
        .find(|s| listed.contains(s))
        .unwrap_or_else(|| "/bin/sh".to_string())
}

#[cfg(unix)]
fn login_shell_from_passwd() -> Option<String> {
    // SAFETY: getpwuid returns a pointer into static storage, read at once and copied.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr((*pw).pw_shell)
            .to_str()
            .ok()
            .map(str::to_string)
    }
}

/// Decide which shell to start, or say why not. Pure, so it is tested without a pty.
#[cfg(unix)]
pub fn choose_shell(asked: &str, listed: &[String]) -> Result<String, String> {
    if asked.is_empty() {
        return Ok(default_shell(listed));
    }
    if listed.iter().any(|s| s == asked) {
        Ok(asked.to_string())
    } else {
        Err(format!(
            "{asked} is not a shell this machine lists in /etc/shells; nothing was started"
        ))
    }
}

#[cfg(unix)]
fn clean_term(t: &str) -> String {
    let ok = !t.is_empty()
        && t.len() <= 64
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'));
    if ok {
        t.to_string()
    } else {
        "xterm".to_string()
    }
}

async fn send(tx: &MsgSender, m: &Msg) -> link_core::Result<()> {
    tx.send(&m.encode()).await
}

#[cfg(unix)]
async fn handle(stream: Stream) {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let Ok(Some(first)) = tokio::time::timeout(FIRST, rx.recv()).await else {
        return;
    };
    let Some(Msg::ShellOpen {
        shell,
        term,
        rows,
        cols,
    }) = Msg::decode(&first)
    else {
        return;
    };
    let fail = |code: i32, text: String| {
        let tx = tx.clone();
        async move {
            let _ = send(&tx, &Msg::Failed { code, text }).await;
        }
    };
    let path = match choose_shell(&shell, &listed_shells()) {
        Ok(p) => p,
        Err(e) => return fail(126, e).await,
    };
    let (rows, cols) = (rows.clamp(1, 1000), cols.clamp(1, 1000));
    let pty = match pty::open(rows, cols) {
        Ok(p) => p,
        Err(e) => return fail(126, format!("cannot open a terminal: {e}")).await,
    };
    let dup = |fd: &OwnedFd| fd.try_clone();
    let (Ok(i), Ok(o), Ok(e)) = (dup(&pty.slave), dup(&pty.slave), dup(&pty.slave)) else {
        return fail(126, "cannot open a terminal".into()).await;
    };
    let name = std::path::Path::new(&path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh")
        .to_string();
    let mut cmd = tokio::process::Command::new(&path);
    cmd.arg0(format!("-{name}")) // a login shell
        .env("TERM", clean_term(&term))
        .stdin(Stdio::from(i))
        .stdout(Stdio::from(o))
        .stderr(Stdio::from(e))
        .kill_on_drop(true);
    if let Some(home) = std::env::var_os("HOME") {
        if std::path::Path::new(&home).is_dir() {
            cmd.current_dir(home);
        }
    }
    // SAFETY: only async-signal-safe calls between fork and exec: a new session with the pty as its terminal.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return fail(126, format!("{path}: {e}")).await,
    };
    drop(cmd); // its copies of the slave end must not outlive the spawn, or reading the master never sees the end
    drop(pty.slave); // the child holds the only other end; reading the master ends when it is gone
    let pid = child.id().unwrap_or(0) as i32;
    let master = match Master::new(pty.master) {
        Ok(m) => Arc::new(m),
        Err(e) => {
            let _ = child.kill().await;
            return fail(126, format!("cannot use the terminal: {e}")).await;
        }
    };
    let _ = send(&tx, &Msg::Started).await;

    let reader = {
        let (tx, master) = (tx.clone(), master.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; PIECE];
            loop {
                match master.read(&mut buf).await {
                    Ok(0) | Err(_) => break true,
                    Ok(n) => {
                        if send(&tx, &Msg::Out(buf[..n].to_vec())).await.is_err() {
                            break false;
                        }
                    }
                }
            }
        })
    };
    let feeder = {
        let master = master.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await.and_then(|m| Msg::decode(&m)) {
                    Some(Msg::Input(b)) => {
                        if master.write_all(&b).await.is_err() {
                            break;
                        }
                    }
                    Some(Msg::Resize { rows, cols }) => {
                        pty::set_size(master.raw(), rows.clamp(1, 1000), cols.clamp(1, 1000));
                    }
                    Some(_) => {}
                    None => {
                        // the computer is gone: hang the shell up
                        if pid > 0 {
                            // SAFETY: signals the session we made for this shell.
                            unsafe {
                                libc::kill(-pid, libc::SIGHUP);
                            }
                        }
                        break;
                    }
                }
            }
        })
    };

    let status = child.wait().await;
    let drained = tokio::time::timeout(DRAIN, reader).await;
    feeder.abort();
    if matches!(drained, Ok(Ok(false))) {
        return;
    }
    if pid > 0 {
        // SAFETY: leftover background jobs of this shell's session go with it.
        unsafe {
            libc::kill(-pid, libc::SIGHUP);
        }
    }
    let code = match status {
        Ok(st) => {
            use std::os::unix::process::ExitStatusExt;
            st.code()
                .or_else(|| st.signal().map(|s| 128 + s))
                .unwrap_or(255)
        }
        Err(_) => 255,
    };
    // Whatever status the shell ended with, a stop that is under way is the reason (a killed shell often says "logout", 0).
    if crate::stopping::within(crate::stopping::GRACE).await {
        let _ = send(&tx, &crate::exec::stopped()).await;
        return;
    }
    let _ = send(&tx, &Msg::Exit { code }).await;
}

/// What the computer sends while a shell runs.
pub enum Event {
    Input(Vec<u8>),
    Resize { rows: u16, cols: u16 },
}

/// Run an interactive shell on the machine over `stream`. Output goes to `out` as it arrives.
pub async fn run(
    stream: Stream,
    shell: String,
    term: String,
    size: (u16, u16),
    mut events: mpsc::Receiver<Event>,
    mut out: impl AsyncWrite + Unpin,
) -> Ended {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let open = Msg::ShellOpen {
        shell,
        term,
        rows: size.0,
        cols: size.1,
    };
    if send(&tx, &open).await.is_err() {
        return Ended::Closed {
            started: false,
            on_purpose: false,
        };
    }
    let feeder = {
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                let m = match ev {
                    Event::Input(b) => Msg::Input(b),
                    Event::Resize { rows, cols } => Msg::Resize { rows, cols },
                };
                if send(&tx, &m).await.is_err() {
                    break;
                }
            }
        })
    };
    let ended = pump(&mut rx, &mut out).await;
    feeder.abort();
    ended
}

async fn pump(rx: &mut MsgReceiver, out: &mut (impl AsyncWrite + Unpin)) -> Ended {
    let mut started = false;
    loop {
        let Some(raw) = rx.recv().await else {
            return Ended::Closed {
                started,
                on_purpose: crate::connect::left_on_purpose(|| rx.peer_left_on_purpose()).await,
            };
        };
        match Msg::decode(&raw) {
            Some(Msg::Started) => started = true,
            Some(Msg::Out(b)) => {
                if out.write_all(&b).await.is_err() || out.flush().await.is_err() {
                    return Ended::Closed {
                        started,
                        on_purpose: false,
                    };
                }
            }
            Some(Msg::Exit { code }) => return Ended::Exit(code),
            Some(Msg::Failed { code, text }) => return Ended::Failed { code, text },
            _ => {}
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_listed_shells_are_accepted() {
        let listed = vec!["/bin/sh".to_string(), "/bin/bash".to_string()];
        assert_eq!(choose_shell("/bin/bash", &listed).unwrap(), "/bin/bash");
        let e = choose_shell("/not/in/etc/shells", &listed).unwrap_err();
        assert!(e.contains("not a shell this machine lists"), "{e}");
        assert!(choose_shell("/bin/sh; id", &listed).is_err());
        assert!(listed.contains(&choose_shell("", &listed).unwrap()));
    }

    #[test]
    fn term_names_are_plain_or_replaced() {
        assert_eq!(clean_term("xterm-256color"), "xterm-256color");
        assert_eq!(clean_term("x;rm -rf /"), "xterm");
        assert_eq!(clean_term(""), "xterm");
    }
}
