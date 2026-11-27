// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Computer side: get one stream on a named channel from a freshly dialed [`Client`], with plain-words failures.
//! Every `avr` shell/run/cp invocation dials its own connection through the same sign-in as the share service.

use std::time::Duration;

use link_core::{Client, LinkState, Route, Stream};

static FAR_END: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// This invocation talks to a paired computer called `name`, not to a machine: the words below name it, and a stream that closes before
/// any answer is a refusal ("not allowed"), not an old program. Set once per process; a later call is ignored.
pub fn set_far_end(name: &str) {
    let _ = FAR_END.set(name.to_string());
}

static MACHINE_PROGRAM: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The name of the program that answers on a machine of a hosted platform, as the words below call it ("the machine's <name> is too old").
/// Set once per process by the program that runs this library; without it the words say "program".
pub fn set_machine_program(name: &'static str) {
    let _ = MACHINE_PROGRAM.set(name);
}

/// The name `set_machine_program` gave, else "program".
pub fn machine_program() -> &'static str {
    MACHINE_PROGRAM.get().copied().unwrap_or("program")
}

/// The paired computer this process talks to, if `set_far_end` named one.
pub fn far_end() -> Option<&'static str> {
    FAR_END.get().map(String::as_str)
}

/// How long to wait for the machine to answer the sign-in.
pub const ONLINE_WAIT: Duration = Duration::from_secs(25);
/// How long a direct route may take to come up before the platform route is used.
pub const DIRECT_WAIT: Duration = Duration::from_secs(4);

/// The plain words for an answer of the machine's address (the table is the one the client was started with).
pub fn answer_words(
    table: &dyn link_core::answer::AnswerTable,
    a: link_core::answer::Answer,
) -> String {
    let r = table.row(a);
    if r.todo.is_empty() {
        r.says.to_string()
    } else {
        format!("{} {}", r.says, r.todo)
    }
}

/// Exit status for every failure of the link itself (like ssh).
pub const LINK_FAILED: i32 = 255;

/// Wait until the machine is reachable (`online`), then open `channel`. `want_direct` waits a few
/// seconds for the direct route so short commands do not always take the platform's longer way.
pub async fn open_channel(
    client: &Client,
    channel: &str,
    online: Duration,
    want_direct: bool,
) -> Result<Stream, String> {
    let mut state = client.watch_state();
    let wait = async {
        loop {
            if *state.borrow() == LinkState::Online {
                return;
            }
            if state.changed().await.is_err() {
                return;
            }
        }
    };
    if tokio::time::timeout(online, wait).await.is_err() {
        if let Some(name) = far_end() {
            return Err(format!(
                "cannot reach {name}: it is off, offline, or not running its background service"
            ));
        }
        return Err(match client.state() {
            LinkState::Unavailable => {
                "the machine is stopped; it is waking. Try again in a minute".to_string()
            }
            s @ (LinkState::AddressUnknown
            | LinkState::Redirected
            | LinkState::Refused
            | LinkState::NoAnswer) => answer_words(
                client.answers(),
                link_core::answer::of_state(&s).expect("these are answers"),
            ),
            LinkState::Offline(why) => format!("cannot reach the machine ({why})"),
            _ => "cannot reach the machine (no answer)".to_string(),
        });
    }
    if want_direct {
        let mut route = client.watch_route();
        let _ = tokio::time::timeout(DIRECT_WAIT, async {
            while route.borrow().route != Route::Direct && route.borrow().why.is_none() {
                if route.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
    }
    client
        .open(channel, false)
        .await
        .map_err(|e| match far_end() {
            Some(name) => format!("cannot reach {name} ({e})"),
            None => format!("cannot reach the machine ({e})"),
        })
}

/// What to tell the person when a stream closed before the machine answered at all: an older
/// program on the machine refuses channels it does not know.
pub fn too_old(what: &str) -> String {
    if let Some(name) = far_end() {
        return format!("{name} has not allowed {what} (or its program is too old)");
    }
    format!(
        "the machine's {} is too old for {what}; update it",
        machine_program()
    )
}

/// The words for a stream that ended without an exit.
pub fn gone_words(started: bool, on_purpose: bool, what: &str) -> String {
    if on_purpose {
        match far_end() {
            Some(name) => format!("{name} went away (stopped or restarting)"),
            None => "the machine went away (stopped or restarting)".to_string(),
        }
    } else if !started {
        too_old(what)
    } else {
        match far_end() {
            Some(name) => {
                format!("lost the connection to {name} (it may have stopped or restarted)")
            }
            None => {
                "lost the connection to the machine (it may have stopped or restarted)".to_string()
            }
        }
    }
}

/// Did the machine say goodbye? A write failing on the closing socket can beat the reader to the goodbye frame,
/// so when the flag is not set yet, give the reader a moment before calling it a failure.
pub async fn left_on_purpose(flag: impl Fn() -> bool) -> bool {
    for _ in 0..15 {
        if flag() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    flag()
}
