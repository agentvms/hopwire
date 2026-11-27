// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The machine is stopping or restarting. the machine's program calls [`begin`] first thing when it is told to stop; the
//! `exec` and `shell` handlers then report that instead of the exit status of the program the service manager
//! killed at the same moment (a shell said "logout" and exit 0, a command exit 143). One flag for the process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The one plain line the computer shows (after `avr: `) when a session ended because the machine stopped.
pub const LINE: &str = "the machine is stopping or restarting; this session ended";

/// How long a handler waits, after its program ended in a way a stop can cause, for the stop to be announced.
/// The service manager signals the program and the machine's own program together, so either can be seen first.
pub(crate) const GRACE: Duration = Duration::from_millis(300);

static STOPPING: AtomicBool = AtomicBool::new(false);

/// The machine has been told to stop.
pub fn begin() {
    STOPPING.store(true, Ordering::SeqCst);
}

pub fn is_stopping() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

/// Is the machine stopping, waiting at most `grace` for the announcement to arrive?
pub async fn within(grace: Duration) -> bool {
    let end = tokio::time::Instant::now() + grace;
    while !is_stopping() {
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// After [`begin`]: give the open shells and commands a moment to report the stop, then say goodbye on every session
/// (each bounded) so whatever is still open ends at once with "the machine went away".
pub async fn farewell(sessions: Vec<link_core::Session>) {
    tokio::time::sleep(GRACE + Duration::from_millis(200)).await;
    for s in sessions {
        let _ = tokio::time::timeout(Duration::from_secs(2), s.going_away()).await;
    }
}

/// For tests that stop and start a machine inside one process.
#[doc(hidden)]
pub fn reset() {
    STOPPING.store(false, Ordering::SeqCst);
}
