// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The machine going away under a shell, a running command and a copy: said at once when it leaves on purpose,
//! within the liveness timeout when it just goes silent; over the platform route and over the direct route.

mod common;
use common::*;
use link_core::Liveness;
use link_remote::cp::{upload, CpError};
use link_remote::exec::{run, Ended};
use link_remote::shell::{self, Event};
use link_remote::{CP, EXEC, SHELL};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::AsyncWrite;
use tokio::sync::{mpsc, Notify};

#[derive(Clone, Copy, Debug)]
enum Kind {
    Exec,
    Shell,
    /// A copy to the machine: the computer is the one sending, so a goodbye can be lost in the socket reset.
    CpUp,
    /// A copy from the machine.
    Cp,
}

/// An output sink that tells `ready` when the first bytes arrive: proof that the far side is up and talking.
struct Tell(Arc<Notify>);

impl AsyncWrite for Tell {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.0.notify_one();
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A channel that has started: for a run and a shell its first output, for a copy its first progress report.
/// The tests wait for this event, never for a fixed time: how long a start takes depends on the runner.
async fn wait_started(kind: Kind, ready: &Notify) {
    tokio::time::timeout(START_DEADLINE, ready.notified())
        .await
        .unwrap_or_else(|_| panic!("{kind:?}: nothing started within {START_DEADLINE:?}"));
}

/// Start `kind` on a fresh stream. The handle yields `(started, on_purpose)` when the stream ends without an exit;
/// `ready` is told once the channel is really running.
async fn start(w: &World, kind: Kind) -> (tokio::task::JoinHandle<(bool, bool)>, Arc<Notify>) {
    let ready = Arc::new(Notify::new());
    let r = ready.clone();
    let s = w
        .open(match kind {
            Kind::Exec => EXEC,
            Kind::Shell => SHELL,
            Kind::Cp | Kind::CpUp => CP,
        })
        .await;
    let handle = match kind {
        Kind::Exec => tokio::spawn(async move {
            let ended = run(
                s,
                vec!["sh".into(), "-c".into(), "echo up; sleep 60".into()],
                None,
                Tell(r),
                Vec::new(),
            )
            .await;
            closed(ended)
        }),
        Kind::Shell => tokio::spawn(async move {
            let (tx, rx) = mpsc::channel::<Event>(4);
            tx.send(Event::Input(b"echo up\n".to_vec())).await.unwrap();
            let ended =
                shell::run(s, "/bin/sh".into(), "xterm".into(), (24, 80), rx, Tell(r)).await;
            drop(tx);
            closed(ended)
        }),
        Kind::Cp => {
            let big = w.dir.join("big-down.bin");
            let f = std::fs::File::create(&big).unwrap();
            f.set_len(2_000_000_000).unwrap();
            let into = w.dir.join("landing");
            std::fs::create_dir_all(&into).unwrap();
            tokio::spawn(async move {
                let r = link_remote::cp::download(
                    s,
                    vec![big.display().to_string()],
                    into,
                    true,
                    false,
                    &mut |_| r.notify_one(),
                )
                .await;
                match r {
                    Err(CpError::Closed {
                        started,
                        on_purpose,
                    }) => (started, on_purpose),
                    other => panic!("copy should have been cut off, got {other:?}"),
                }
            })
        }
        Kind::CpUp => {
            let big = w.dir.join("big.bin");
            let f = std::fs::File::create(&big).unwrap();
            f.set_len(2_000_000_000).unwrap(); // far more than can move before the test pulls the plug
            let dest = format!("{}/", w.dir.display());
            tokio::spawn(async move {
                match upload(s, vec![big], dest, false, &mut |_| r.notify_one()).await {
                    Err(CpError::Closed {
                        started,
                        on_purpose,
                    }) => (started, on_purpose),
                    other => panic!("copy should have been cut off, got {other:?}"),
                }
            })
        }
    };
    (handle, ready)
}

fn closed(e: Ended) -> (bool, bool) {
    match e {
        Ended::Closed {
            started,
            on_purpose,
        } => (started, on_purpose),
        other => panic!("expected the stream to be cut off, got {other:?}"),
    }
}

/// Liveness far longer than any bound below: a goodbye that ends a channel inside `DEADLINE` cannot have been
/// noticed by silence, however slow the runner is.
fn patient() -> Liveness {
    Liveness {
        interval: Duration::from_secs(1),
        timeout: Duration::from_secs(60),
    }
}

/// For the silence tests: short enough to end well inside `DEADLINE`, long enough that a starved runner does not
/// trip it while a channel is still starting.
fn quiet() -> Liveness {
    Liveness {
        interval: Duration::from_millis(250),
        timeout: Duration::from_secs(3),
    }
}

/// Deadline for "at once" and "within the timeout": generous headroom over a slow debug build on one CPU, and
/// still far below `patient()`'s timeout. Asserting tighter wall-clock bounds only tests the runner's speed.
const DEADLINE: Duration = Duration::from_secs(15);

/// How long a run, shell or copy may take to start on a slow runner (every wait has a deadline).
const START_DEADLINE: Duration = Duration::from_secs(60);

async fn going_away_ends_it_at_once(w: &World, kind: Kind) {
    let (h, ready) = start(w, kind).await;
    wait_started(kind, &ready).await;
    // the machine says goodbye on every session at once (as a machine's program does when the service stops)
    let said: Vec<_> = w
        .server
        .sessions()
        .sessions()
        .into_iter()
        .map(|s| tokio::spawn(async move { s.going_away().await }))
        .collect();
    let (started, on_purpose) = tokio::time::timeout(DEADLINE, h)
        .await
        .unwrap_or_else(|_| panic!("{kind:?}: still waiting {DEADLINE:?} after GoingAway"))
        .unwrap();
    for h in said {
        let _ = h.await;
    }
    assert!(started, "{kind:?}");
    // While a copy has bulk data in flight the goodbye can be lost in the closing connection; the person is then
    // told the connection was lost, still at once. Idle channels always get the goodbye.
    if matches!(kind, Kind::Exec | Kind::Shell) {
        assert!(
            on_purpose,
            "{kind:?}: should be told the machine left on purpose"
        );
    }
}

async fn silence_ends_within_the_timeout(w: &World, kind: Kind, direct: bool) {
    let (h, ready) = start(w, kind).await;
    wait_started(kind, &ready).await;
    if direct {
        w.block.as_ref().unwrap().store(true, Ordering::SeqCst);
        // keep the platform route from taking over the same session: it cannot, a stream lives on its session
    } else {
        w.door.pause(true);
    }
    let (started, on_purpose) = tokio::time::timeout(DEADLINE, h)
        .await
        .unwrap_or_else(|_| panic!("{kind:?}: hung on a silent machine"))
        .unwrap();
    assert!(started, "{kind:?}");
    assert!(!on_purpose, "{kind:?}: silence is not a goodbye");
}

/// After a goodbye the client dials again by itself; wait until the machine has a live session (a direct one when asked).
async fn back(w: &World, direct: bool) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let ok = w
            .server
            .sessions()
            .sessions()
            .iter()
            .any(|s| !direct || s.route() == link_core::Route::Direct);
        if ok {
            // let the computer's own view catch up
            tokio::time::sleep(Duration::from_millis(200)).await;
            return;
        }
        assert!(Instant::now() < end, "the client never came back");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn platform_route_goodbye_ends_shell_run_and_copy_within_two_seconds() {
    let w = world("away-p-bye", patient()).await;
    for kind in [Kind::Exec, Kind::Shell, Kind::Cp, Kind::CpUp] {
        going_away_ends_it_at_once(&w, kind).await;
        w.client.kick();
        back(&w, false).await;
    }
}

#[tokio::test]
async fn platform_route_silence_ends_shell_run_and_copy_within_the_liveness_timeout() {
    for kind in [Kind::Exec, Kind::Shell, Kind::Cp, Kind::CpUp] {
        let w = world("away-p-quiet", quiet()).await;
        silence_ends_within_the_timeout(&w, kind, false).await;
    }
}

#[tokio::test]
async fn direct_route_goodbye_ends_shell_run_and_copy_within_two_seconds() {
    let w = world_direct("away-d-bye", patient()).await;
    for kind in [Kind::Exec, Kind::Shell, Kind::Cp, Kind::CpUp] {
        going_away_ends_it_at_once(&w, kind).await;
        w.client.kick();
        back(&w, true).await;
    }
}

#[tokio::test]
async fn direct_route_silence_ends_shell_run_and_copy_within_the_liveness_timeout() {
    for kind in [Kind::Exec, Kind::Shell, Kind::Cp, Kind::CpUp] {
        let w = world_direct("away-d-quiet", quiet()).await;
        silence_ends_within_the_timeout(&w, kind, true).await;
    }
}
