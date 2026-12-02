// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `exec`: run one program on the machine. Machine side (`serve`) and computer side (`run`).
//!
//! The machine runs the computer's request as an argument vector (`Command::new(argv[0]).args(rest)`):
//! no shell reads the text, so quotes, `;` and `$()` stay literal. Standard output and error travel as
//! separate message kinds; the exit code is the program's own (128 + N for a signal).

#[cfg(unix)]
use std::process::Stdio;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use link_core::msg::{self, MsgReceiver, MsgSender};
#[cfg(unix)]
use link_core::Registry;
use link_core::Stream;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

#[cfg(unix)]
use crate::proto::EXEC;
use crate::proto::{Msg, PIECE};

/// How long the machine waits for the first message of a new stream.
#[cfg(unix)]
const FIRST: Duration = Duration::from_secs(10);

/// Register the `exec` channel. Handlers run only for sessions that passed the device check.
#[cfg(unix)]
pub fn serve(registry: &Registry) {
    registry.handle(EXEC, |stream| {
        tokio::spawn(handle(stream));
    });
}

#[cfg(unix)]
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
    cmd.args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    if let Some(home) = std::env::var_os("HOME") {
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
    let pid = child.id().unwrap_or(0) as i32;
    let kill = move || {
        if pid > 0 {
            // SAFETY: plain signal to the process group we made for this child.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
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

    let status = child.wait().await;
    let delivered = pump_out.await.unwrap_or(false) & pump_err.await.unwrap_or(false);
    feeder.abort();
    writer.abort();
    if !delivered {
        return;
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
#[cfg(unix)]
pub(crate) fn stopped() -> Msg {
    Msg::Failed {
        code: 255,
        text: crate::stopping::LINE.into(),
    }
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
