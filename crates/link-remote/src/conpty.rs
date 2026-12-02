// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `shell` on Windows: the session layer over a pseudo console (ConPTY), behind two small traits so everything but the system calls is
//! written once and tested with stand-ins on any computer. The system calls themselves (`CreatePseudoConsole`, `ResizePseudoConsole`,
//! `ClosePseudoConsole`, the pipes, `CreateProcessW` with the pseudo console attribute) are in `conpty_win.rs`, which only Windows builds.
//!
//! What is the same as the Unix shell (`shell.rs`): the first message must be `ShellOpen` within a deadline; the shell is started with no
//! text from the computer in its command line; output goes back as `Out`, keys come in as `Input`, `Resize` is passed on, and the shell's exit
//! code goes back as `Exit`; a computer that is gone gets its shell killed; a stop of the machine is reported instead of the exit code.
//!
//! What is different, and why:
//! * Reading and writing the pseudo console are blocking calls, so each has a thread of its own. The async side never waits on one, and a shell
//!   that does not read its input stalls only the writer thread, never the stream, a resize or the end of the session.
//! * The output pipe of a pseudo console does not end when the shell does; it ends when the console is closed. So after the shell exits
//!   output is read until it has been quiet for `idle`, then the console is closed (on its own thread: older Windows blocks the close until
//!   the output is read), then output is read to its end, all of it inside `drain`. Nothing waits for ever on the console.
//! * Which shell: PowerShell by default, `cmd` when asked, or the full path of a program (`choose_shell`). Never found through a search path.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use link_core::msg::{self, MsgSender};
use link_core::{Registry, Stream};
use tokio::time::Instant;

use crate::proto::{Msg, PIECE, SHELL};

/// What to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub program: PathBuf,
    /// Fixed arguments chosen here (never text from the computer).
    pub args: Vec<String>,
    pub rows: u16,
    pub cols: u16,
    pub cwd: Option<PathBuf>,
}

/// One running shell on a pseudo console. Every call may block, so the session layer only calls them from threads of its own.
pub trait Session: Send + Sync + 'static {
    /// Output of the shell. `Ok(0)` when the output has ended (the console was closed).
    fn read(&self, buf: &mut [u8]) -> std::io::Result<usize>;
    /// Keys for the shell.
    fn write(&self, data: &[u8]) -> std::io::Result<()>;
    fn resize(&self, rows: u16, cols: u16) -> std::io::Result<()>;
    /// The shell's exit code if it ended within `wait`.
    fn wait(&self, wait: Duration) -> std::io::Result<Option<u32>>;
    /// End the shell and everything it started.
    fn kill(&self);
    /// Close the pseudo console (idempotent). Ends `read`.
    fn close(&self);
}

/// The system: chooses the shell and starts it.
pub trait Console: Send + Sync + 'static {
    /// The program and fixed arguments for what the computer asked (`""` = the default), or the plain reason it is refused.
    fn choose(&self, asked: &str) -> Result<(PathBuf, Vec<String>), String>;
    /// Where the shell starts (the user's profile folder).
    fn home(&self) -> Option<PathBuf>;
    fn start(&self, spec: &Spec) -> std::io::Result<Arc<dyn Session>>;
}

/// The waits of a session. `Default` is what the program uses; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// How long a new stream may take to send `ShellOpen`.
    pub first: Duration,
    /// Quiet time after the shell ended before the console is closed.
    pub idle: Duration,
    /// After the shell ended: the most the rest of its output may take, closing the console included.
    pub drain: Duration,
    /// The most a last message (`Exit`, `Failed`) may wait to be taken.
    pub last: Duration,
    /// How often the exit of the shell is looked for.
    pub poll: Duration,
    /// The most starting the shell may take. A start that is still running then is given up; if it ever ends, the shell it made is ended.
    pub start: Duration,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            first: Duration::from_secs(10),
            idle: Duration::from_millis(150),
            drain: Duration::from_secs(2),
            last: Duration::from_secs(10),
            poll: Duration::from_millis(100),
            start: Duration::from_secs(20),
        }
    }
}

/// Register the `shell` channel with this console. (`serve` is the same with the system's.)
pub fn serve_with(registry: &Registry, console: Arc<dyn Console>, timeouts: Timeouts) {
    registry.handle(SHELL, move |stream| {
        tokio::spawn(handle(stream, console.clone(), timeouts));
    });
}

/// Register the `shell` channel on the Windows pseudo console.
#[cfg(windows)]
pub fn serve(registry: &Registry) {
    serve_with(
        registry,
        Arc::new(crate::conpty_win::System),
        Timeouts::default(),
    );
}

async fn send(tx: &MsgSender, m: &Msg) -> link_core::Result<()> {
    tx.send(&m.encode()).await
}

async fn send_last(tx: &MsgSender, m: &Msg, t: &Timeouts) {
    let _ = tokio::time::timeout(t.last, send(tx, m)).await;
}

fn close_on_a_thread(s: &Arc<dyn Session>) {
    let s = s.clone();
    std::thread::spawn(move || s.close());
}

async fn handle(stream: Stream, console: Arc<dyn Console>, t: Timeouts) {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let Ok(Some(first)) = tokio::time::timeout(t.first, rx.recv()).await else {
        return;
    };
    let Some(Msg::ShellOpen {
        shell, rows, cols, ..
    }) = Msg::decode(&first)
    else {
        return;
    };
    let fail = |code: i32, text: String| {
        let tx = tx.clone();
        async move { send_last(&tx, &Msg::Failed { code, text }, &t).await }
    };
    let (program, args) = match console.choose(&shell) {
        Ok(p) => p,
        Err(e) => return fail(126, e).await,
    };
    let spec = Spec {
        program: program.clone(),
        args,
        rows: rows.clamp(1, 1000),
        cols: cols.clamp(1, 1000),
        cwd: console.home(),
    };
    // The start is a blocking system call that can hang. It gets a deadline; a start that is given up on cannot be stopped, but if it ever
    // finishes, the shell it made is ended and its console closed (so it is not left running, and the thread is not left holding one).
    let mut starting = {
        let console = console.clone();
        tokio::task::spawn_blocking(move || console.start(&spec))
    };
    let started = match tokio::time::timeout(t.start, &mut starting).await {
        Ok(r) => r,
        Err(_) => {
            tokio::spawn(async move {
                if let Ok(Ok(late)) = starting.await {
                    late.kill();
                    close_on_a_thread(&late);
                }
            });
            return fail(126, format!("{}: did not start in time", program.display())).await;
        }
    };
    let session = match started {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return fail(126, format!("{}: {e}", program.display())).await,
        Err(_) => return fail(126, "cannot open a terminal".into()).await,
    };
    let _ = send(&tx, &Msg::Started).await;

    // output: a thread that reads, handed to the async side in pieces
    let (otx, mut orx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    {
        let s = session.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; PIECE];
            loop {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if otx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    // keys: a thread that writes, so a shell that reads nothing blocks nothing else. The computer's credit for a piece of input is returned
    // only after the shell took it (the same as `exec`): a shell that never reads stalls the sender at the stream window and costs no more memory.
    let (itx, mut irx) = tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, u32)>();
    let credit = rx.credit();
    {
        let s = session.clone();
        let rt = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            while let Some((b, held)) = irx.blocking_recv() {
                let wrote = s.write(&b).is_ok();
                rt.block_on(credit.grant(held));
                if !wrote {
                    break;
                }
            }
        });
    }
    let credit = rx.credit();
    // the end of the shell: a thread that looks every `poll`
    let (xtx, mut xrx) = tokio::sync::oneshot::channel::<Option<u32>>();
    {
        let s = session.clone();
        let poll = t.poll;
        std::thread::spawn(move || loop {
            match s.wait(poll) {
                Ok(Some(code)) => {
                    let _ = xtx.send(Some(code));
                    return;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = xtx.send(None);
                    return;
                }
            }
        });
    }
    // what the computer sends while the shell runs
    let feeder = {
        let s = session.clone();
        tokio::spawn(async move {
            loop {
                match rx
                    .recv_held()
                    .await
                    .and_then(|(m, held)| Some((Msg::decode(&m)?, held)))
                {
                    Some((Msg::Input(b), held)) => {
                        if itx.send((b, held)).is_err() {
                            break;
                        }
                    }
                    Some((Msg::Resize { rows, cols }, held)) => {
                        credit.grant(held).await;
                        let s = s.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            s.resize(rows.clamp(1, 1000), cols.clamp(1, 1000))
                        })
                        .await;
                    }
                    Some((_, held)) => credit.grant(held).await,
                    None => {
                        // the computer is gone: end the shell and what it started
                        s.kill();
                        close_on_a_thread(&s);
                        break;
                    }
                }
            }
        })
    };

    // Output goes to the computer from a task of its own: when the computer stops reading, only that task waits, and the shell's end and the
    // deadlines below are still looked at.
    let activity = Arc::new(tokio::sync::Notify::new());
    let mut sender = {
        let (tx, activity) = (tx.clone(), activity.clone());
        tokio::spawn(async move {
            while let Some(b) = orx.recv().await {
                if send(&tx, &Msg::Out(b)).await.is_err() {
                    return false;
                }
                activity.notify_one();
            }
            true
        })
    };
    let mut exit: Option<Option<u32>> = None;
    let mut deadline: Option<Instant> = None;
    let mut hard: Option<Instant> = None;
    let mut closed = false;
    let mut delivered = true;
    loop {
        let sleeper = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            ended = &mut sender => {
                // the output ended, or the computer stopped taking it
                delivered = ended.unwrap_or(false);
                break;
            }
            () = activity.notified() => {
                if let (Some(h), false) = (hard, closed) {
                    deadline = Some((Instant::now() + t.idle).min(h));
                }
            }
            code = &mut xrx, if exit.is_none() => {
                exit = Some(code.ok().flatten());
                let now = Instant::now();
                hard = Some(now + t.drain);
                deadline = Some(now + t.idle);
            }
            _ = sleeper => {
                if closed {
                    break;
                }
                closed = true;
                close_on_a_thread(&session);
                deadline = Some(Instant::now() + t.drain.saturating_sub(t.idle).max(Duration::from_millis(1)));
            }
        }
    }
    sender.abort();
    feeder.abort();
    // whatever way this ended, nothing of the shell is left running
    session.kill();
    close_on_a_thread(&session);
    if !delivered {
        return;
    }
    // the shell ended, or its output ended first: its code if there is one
    let code = match exit {
        Some(c) => c,
        None => tokio::time::timeout(t.poll * 4, &mut xrx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten(),
    };
    let code = code.map(|c| c as i32).unwrap_or(255);
    if crate::stopping::within(crate::stopping::GRACE).await {
        send_last(&tx, &crate::exec::stopped(), &t).await;
        return;
    }
    send_last(&tx, &Msg::Exit { code }, &t).await;
}

// ---------------------------------------------------------------------------------------------- which shell

/// The facts about the computer the choice of shell needs, so the choice is a plain function.
pub trait Host {
    /// The Windows system folder (`C:\\Windows\\System32`), asked of the system, never read from a search path or the current folder.
    fn system_dir(&self) -> PathBuf;
    fn is_file(&self, path: &Path) -> bool;
}

/// Decide which shell to start, or say why not. `""`, `powershell` and `powershell.exe` are Windows PowerShell from the system folder;
/// `cmd` and `cmd.exe` are `cmd.exe` from it; anything else must be the full path (a drive letter and a backslash or slash) of an existing
/// program ending in `.exe`, with names Windows could read as something else (a device, a data stream, a trailing dot) refused. No share
/// (`\\\\server\\x`), no `\\\\?\\` path, no relative path, no batch file: nothing is looked for, and nothing from the computer is ever put in a
/// command line (the shell starts with arguments fixed here).
pub fn choose_shell(asked: &str, host: &dyn Host) -> Result<(PathBuf, Vec<String>), String> {
    let lower = asked.to_ascii_lowercase();
    match lower.as_str() {
        "" | "powershell" | "powershell.exe" => {
            let p = host
                .system_dir()
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            return Ok((p, vec!["-NoLogo".into()]));
        }
        "cmd" | "cmd.exe" => return Ok((host.system_dir().join("cmd.exe"), Vec::new())),
        _ => {}
    }
    let refuse = || {
        Err(format!(
            "{asked:?} is not a shell this computer offers: powershell, cmd, or the full path of a program ending in .exe; nothing was started"
        ))
    };
    let b = asked.as_bytes();
    let drive_path =
        b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if !drive_path || !lower.ends_with(".exe") {
        return refuse();
    }
    let rest = &asked[3..];
    if rest
        .split(['\\', '/'])
        .any(|part| part.is_empty() || link_files::ntfs::name_problem(part).is_some())
    {
        return refuse();
    }
    let path = PathBuf::from(asked);
    if !host.is_file(&path) {
        return Err(format!("{asked}: no such program; nothing was started"));
    }
    Ok((path, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl Host for Fake {
        fn system_dir(&self) -> PathBuf {
            PathBuf::from(r"C:\Windows\System32")
        }
        fn is_file(&self, p: &Path) -> bool {
            p.to_str()
                .is_some_and(|s| s.to_ascii_lowercase().contains("exists"))
        }
    }

    #[test]
    fn the_default_is_powershell_from_the_system_folder_and_cmd_can_be_asked_for() {
        for asked in ["", "powershell", "PowerShell.exe", "POWERSHELL"] {
            let (p, a) = choose_shell(asked, &Fake).unwrap();
            assert_eq!(
                p,
                PathBuf::from(r"C:\Windows\System32")
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe")
            );
            assert_eq!(a, vec!["-NoLogo".to_string()]);
        }
        for asked in ["cmd", "CMD.EXE", "Cmd"] {
            let (p, a) = choose_shell(asked, &Fake).unwrap();
            assert_eq!(p, PathBuf::from(r"C:\Windows\System32").join("cmd.exe"));
            assert!(a.is_empty());
        }
    }

    #[test]
    fn a_full_path_to_an_existing_exe_is_accepted_and_nothing_else() {
        assert!(choose_shell(r"C:\exists\pwsh.exe", &Fake).is_ok());
        assert!(choose_shell("c:/exists/Git/bin/bash.EXE", &Fake).is_ok());
        for bad in [
            "pwsh",
            "pwsh.exe",
            r"exists\pwsh.exe",
            r"\exists\pwsh.exe",
            r"\\server\exists\pwsh.exe",
            r"\\?\C:\exists\pwsh.exe",
            r"\\.\C:\exists\pwsh.exe",
            r"C:exists\pwsh.exe",
            r"C:\exists\run.bat",
            r"C:\exists\run.cmd",
            r"C:\exists\pwsh.exe:stream",
            r"C:\exists\NUL.exe",
            r"C:\exists\..\x.exe",
            r"C:\exists\.\x.exe",
            r"C:\exists\\x.exe",
            "C:\\exists\\x.exe\0",
            r#"C:\exists\"x.exe"#,
            r"C:\exists\x.exe /c calc",
            "powershell -Command calc",
            "cmd /c calc",
            "/bin/sh",
        ] {
            assert!(choose_shell(bad, &Fake).is_err(), "{bad:?}");
        }
        let e = choose_shell(r"C:\missing\x.exe", &Fake).unwrap_err();
        assert!(e.contains("no such program"), "{e}");
    }
}
