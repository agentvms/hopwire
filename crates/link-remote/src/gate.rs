// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The permission gate for a paired peer's shell, run, copy and port forwards (`docs/anyend.md`).
//!
//! The channels' own handlers (`exec`, `shell`, `cp`, `forward`) are unchanged and know nothing of permissions. This wraps each of
//! them: when a stream opens, `permit` is asked for the stream's authenticated key and the stream is closed unanswered (no byte,
//! nothing run) if the answer is no. For a stream let through, a task asks again every `tick` and closes **that stream** (the
//! session and its other streams stay) the first time the answer is no. `permit` reads its files every time; nothing is cached here.

use std::sync::Arc;
use std::time::Duration;

use link_core::registry::Handler;
use link_core::{PublicKey, Registry, Stream};

use crate::forward;
use crate::proto::{CP, EXEC, SHELL};
use crate::{cp, exec, shell};

/// What a peer may be given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Thing {
    /// `shell`, `exec` (run) and `cp`.
    Shell,
    /// `fwd` and `rfwd`.
    Ports,
}

/// May this peer (by its authenticated key) have this thing now? Called at every stream open and every tick.
pub type Permit = Arc<dyn Fn(&PublicKey, Thing) -> bool + Send + Sync>;

/// Register `exec`, `shell`, `cp`, `fwd` and `rfwd` on `registry`, each behind `permit`. The same on every system: on Windows the shell is a pseudo console,
/// run starts the program by a command line written for it, and copy takes Windows paths; the gate around them is the same.
pub fn serve_gated(registry: &Registry, permit: Permit, tick: Duration) {
    let inner = Registry::new();
    exec::serve(&inner);
    shell::serve(&inner);
    cp::serve(&inner);
    forward::serve(&inner);
    let channels = [
        (EXEC, Thing::Shell),
        (SHELL, Thing::Shell),
        (CP, Thing::Shell),
        (forward::FWD, Thing::Ports),
        (forward::RFWD, Thing::Ports),
    ];
    for (channel, thing) in channels {
        let handler = inner
            .handler(channel)
            .expect("every gated channel is registered above");
        registry.handle(channel, gated(handler, thing, permit.clone(), tick));
    }
}

/// `handler` behind `permit`, for one kind of thing.
pub fn gated(
    handler: Handler,
    thing: Thing,
    permit: Permit,
    tick: Duration,
) -> impl Fn(Stream) + Send + Sync + 'static {
    move |stream: Stream| {
        let key = stream.remote_key();
        if !permit(&key, thing) {
            return; // dropped: the stream closes, no byte goes back
        }
        let closer = stream.closer();
        let permit = permit.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(tick).await;
                if !closer.is_open() {
                    return;
                }
                if !permit(&key, thing) {
                    closer.close().await;
                    return;
                }
            }
        });
        handler(stream);
    }
}
