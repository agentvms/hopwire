// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `exec`: run one program on the machine. Machine side (`serve`) and computer side (`run`).
//!
//! The machine runs the computer's request as an argument vector (`Command::new(argv[0]).args(rest)`):
//! no shell reads the text, so quotes, `;` and `$()` stay literal. Standard output and error travel as
//! separate message kinds; the exit code is the program's own (128 + N for a signal).

#[cfg(any(unix, windows))]
use std::process::Stdio;
use std::sync::Arc;
#[cfg(any(unix, windows))]
use std::time::Duration;

use link_core::msg::{self, MsgReceiver, MsgSender};
#[cfg(any(unix, windows))]
use link_core::Registry;
use link_core::Stream;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

#[cfg(any(unix, windows))]
use crate::proto::EXEC;
use crate::proto::{Msg, PIECE};

/// How long the machine waits for the first message of a new stream.
#[cfg(any(unix, windows))]
const FIRST: Duration = Duration::from_secs(10);

/// Register the `exec` channel. Handlers run only for sessions that passed the device check.
#[cfg(any(unix, windows))]
pub fn serve(registry: &Registry) {
    registry.handle(EXEC, |stream| {
        tokio::spawn(handle(stream));
    });
}

#[cfg(any(unix, windows))]
async fn handle(stream: Stream) {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    let Ok(Some(first)) = tokio::time::timeout(FIRST, rx.recv()).await else {
        return;
    };
    let Some(Msg::Run { argv }) = Msg::decode(&first) else {
        return;
    };
    if argv.is_empty() || argv.iter().any(|a| a.contains('\0')) {
        let _ = send(
            &tx,
            &Msg::Failed {
                code: 126,
                text: "no command given".into(),
            },
        )
        .await;
        return;
    }
    let mut cmd = tokio::process::Command::new(&argv[0]);
    #[cfg(unix)]
    cmd.args(&argv[1..]);
    #[cfg(windows)]
    if let Err(why) = windows_args(&mut cmd, &argv) {
        let _ = send(
            &tx,
            &Msg::Failed {
                code: 126,
                text: format!("{}: {why}", argv[0]),
            },
        )
        .await;
        return;
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        if std::path::Path::new(&home).is_dir() {
            cmd.current_dir(home);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let (code, why) = match e.kind() {
                std::io::ErrorKind::NotFound => (127, "command not found".to_string()),
                std::io::ErrorKind::PermissionDenied => (126, "permission denied".to_string()),
                _ => (126, e.to_string()),
            };
            let _ = send(
                &tx,
                &Msg::Failed {
                    code,
                    text: format!("{}: {why}", argv[0]),
                },
            )
            .await;
            return;
        }
    };
    #[cfg(unix)]
    let pid = child.id().unwrap_or(0) as i32;
    #[cfg(unix)]
    let kill = move || {
        if pid > 0 {
            // SAFETY: plain signal to the process group we made for this child.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    };
    // Windows: the command was created suspended; it joins its job (everything it starts is in it, ended with it) and only then runs. If the
    // job cannot be made, or the command cannot join it, the command is ended and never runs: it fails closed. The wait below also wakes for
    // `killed` and ends the command through its own handle.
    #[cfg(windows)]
    let job = match contain_command(&child) {
        Ok(j) => Arc::new(j),
        Err(e) => {
            let _ = child.start_kill();
            let _ = send(
                &tx,
                &Msg::Failed {
                    code: 126,
                    text: format!(
                        "{}: could not be contained, so it was not run ({e})",
                        argv[0]
                    ),
                },
            )
            .await;
            return;
        }
    };
    #[cfg(windows)]
    let killed = Arc::new(tokio::sync::Notify::new());
    #[cfg(windows)]
    let kill = {
        let (job, killed) = (job.clone(), killed.clone());
        move || {
            job.kill();
            killed.notify_one();
        }
    };
    let _ = send(&tx, &Msg::Started).await;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");

    let pump_out = {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; PIECE];
            loop {
                match stdout.read(&mut buf).await {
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
    let pump_err = {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; PIECE];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break true,
                    Ok(n) => {
                        if send(&tx, &Msg::ErrOut(buf[..n].to_vec())).await.is_err() {
                            break false;
                        }
                    }
                }
            }
        })
    };
    // The computer's side: stdin pieces; a closed stream (Ctrl-C, connection lost) kills the command.
    // Writing to the program's stdin can block (it may not read); that must never stop us seeing the
    // stream close, so a writer task owns stdin and the feeder only hands it pieces.
    // Credit for the computer's stdin is returned only after the program took the bytes, so a
    // program that never reads stalls the sender (bounded by the stream window) and costs no more memory.
    let (wtx, mut wrx) = tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, u32)>();
    let credit = rx.credit();
    let writer = tokio::spawn(async move {
        while let Some((b, held)) = wrx.recv().await {
            if let Some(s) = stdin.as_mut() {
                if s.write_all(&b).await.is_err() {
                    stdin = None; // the program stopped reading; ignore the rest
                }
            }
            // taken (or the program stopped reading and nobody will): let the peer send more
            credit.grant(held).await;
        }
    });
    let feeder = tokio::spawn(async move {
        loop {
            match rx
                .recv_held()
                .await
                .and_then(|(m, held)| Some((Msg::decode(&m)?, held)))
            {
                Some((Msg::Stdin(b), held)) => {
                    let _ = wtx.send((b, held));
                }
                Some((Msg::StdinEof, held)) => {
                    // drop the sender: the writer drains what is queued, then closes stdin
                    let _ = wtx.send((Vec::new(), held));
                    drop(wtx);
                    // keep watching for the stream to close
                    while let Some((_, held)) = rx.recv_held().await {
                        let _ = held;
                    }
                    kill();
                    break;
                }
                Some((_, held)) => {
                    let _ = wtx.send((Vec::new(), held));
                }
                None => {
                    kill();
                    break;
                }
            }
        }
    });

    #[cfg(unix)]
    let status = child.wait().await;
    #[cfg(windows)]
    let status = tokio::select! {
        s = child.wait() => s,
        _ = killed.notified() => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    let delivered = pump_out.await.unwrap_or(false) & pump_err.await.unwrap_or(false);
    feeder.abort();
    writer.abort();
    if !delivered {
        return;
    }
    let code = match status {
        #[cfg(unix)]
        Ok(st) => {
            use std::os::unix::process::ExitStatusExt;
            st.code()
                .or_else(|| st.signal().map(|s| 128 + s))
                .unwrap_or(255)
        }
        // Windows gives a 32-bit code (`0xC000013A` after Ctrl-C); it travels as the same 32 bits
        #[cfg(windows)]
        Ok(st) => st.code().unwrap_or(255),
        Err(_) => 255,
    };
    // A program a service stop killed ends with 128 + the signal; if the machine is stopping, say that instead.
    if crate::stopping::is_stopping()
        || (code >= 128 && crate::stopping::within(crate::stopping::GRACE).await)
    {
        let _ = send(&tx, &stopped()).await;
        return;
    }
    let _ = send(&tx, &Msg::Exit { code }).await;
}

/// The one reply when the machine is stopping or restarting: exit 255, like a lost link.
#[cfg(any(unix, windows))]
pub(crate) fn stopped() -> Msg {
    Msg::Failed {
        code: 255,
        text: crate::stopping::LINE.into(),
    }
}

/// Windows: the arguments as one line written by `wincmdline` and handed over as they are (`std` writes `"program"` and a space in front),
/// the program never found through a shell, a batch file refused, no console window opened for it.
#[cfg(windows)]
fn windows_args(cmd: &mut tokio::process::Command, argv: &[String]) -> Result<(), String> {
    use crate::wincmdline;
    wincmdline::command_line(argv).map_err(|e| e.to_string())?;
    if argv.len() > 1 {
        cmd.raw_arg(wincmdline::args_line(&argv[1..]).map_err(|e| e.to_string())?);
    }
    // suspended: it joins its job object before it runs (`contain`), so nothing it starts can be outside the job
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    Ok(())
}

/// Windows: make the job for a command that was created suspended, put the command in it, and let it run (`contain::release`).
#[cfg(windows)]
fn contain_command(child: &tokio::process::Child) -> std::io::Result<crate::winproc::Job> {
    use crate::contain::{release, Suspended};
    struct Held<'a> {
        job: &'a crate::winproc::Job,
        handle: std::os::windows::io::RawHandle,
        pid: u32,
    }
    impl Suspended for Held<'_> {
        fn assign(&self) -> std::io::Result<()> {
            self.job.assign(self.handle)
        }
        fn resume(&self) -> std::io::Result<()> {
            crate::winproc::resume_process(self.pid)
        }
        fn terminate(&self) {
            self.job.kill();
            // SAFETY: a process handle that is open for as long as `child` is.
            unsafe { windows_sys::Win32::System::Threading::TerminateProcess(self.handle, 1) };
        }
    }
    let job = crate::winproc::Job::new()?;
    let (Some(handle), Some(pid)) = (child.raw_handle(), child.id()) else {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
    };
    release(&Held {
        job: &job,
        handle,
        pid,
    })?;
    Ok(job)
}

async fn send(tx: &MsgSender, m: &Msg) -> link_core::Result<()> {
    tx.send(&m.encode()).await
}

/// How a run ended, as seen from the computer.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// The program ran and exited with this code (128 + N after a signal).
    Exit(i32),
    /// The machine could not start it (127 not found, 126 not allowed) or refused.
    Failed { code: i32, text: String },
    /// The stream ended without an exit: the connection was lost, the machine stopped, or it does not know `exec`.
    Closed { started: bool, on_purpose: bool },
}

/// Run `argv` on the machine over `stream`, writing its output to `stdout` and `stderr` as it arrives.
/// `stdin` (when given) is sent until the channel closes, which sends end-of-input.
pub async fn run(
    stream: Stream,
    argv: Vec<String>,
    stdin: Option<mpsc::Receiver<Vec<u8>>>,
    mut stdout: impl AsyncWrite + Unpin,
    mut stderr: impl AsyncWrite + Unpin,
) -> Ended {
    let (tx, mut rx) = msg::split(stream);
    let tx = Arc::new(tx);
    if send(&tx, &Msg::Run { argv }).await.is_err() {
        return Ended::Closed {
            started: false,
            on_purpose: false,
        };
    }
    let feeder = {
        let tx = tx.clone();
        Some(tokio::spawn(async move {
            // No input channel: the program sees end of input at once.
            let Some(mut inp) = stdin else {
                let _ = send(&tx, &Msg::StdinEof).await;
                return;
            };
            while let Some(b) = inp.recv().await {
                for piece in b.chunks(PIECE) {
                    if send(&tx, &Msg::Stdin(piece.to_vec())).await.is_err() {
                        return;
                    }
                }
            }
            let _ = send(&tx, &Msg::StdinEof).await;
        }))
    };
    let ended = pump(&mut rx, &mut stdout, &mut stderr).await;
    if let Some(f) = feeder {
        f.abort();
    }
    ended
}

async fn pump(
    rx: &mut MsgReceiver,
    stdout: &mut (impl AsyncWrite + Unpin),
    stderr: &mut (impl AsyncWrite + Unpin),
) -> Ended {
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
                if stdout.write_all(&b).await.is_err() || stdout.flush().await.is_err() {
                    return Ended::Closed {
                        started,
                        on_purpose: false,
                    };
                }
            }
            Some(Msg::ErrOut(b)) => {
                if stderr.write_all(&b).await.is_err() || stderr.flush().await.is_err() {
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

/// For callers that hold a local reader instead of a channel (tests, files): pump it into the channel `run` wants.
pub fn feed(mut r: impl AsyncRead + Unpin + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let mut buf = vec![0u8; PIECE];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}
