// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What a host gives its paired peers, behind their grants (`docs/anyend.md`): the shared folder, and shell, run, copy and ports.
//!
//! One call registers every channel. Each stream is answered only if `grant_of` (asked for the stream's authenticated key, every time,
//! never cached) says the peer may have that thing, and a stream that outlives its permission ends at the next `tick`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use link_core::{PublicKey, Registry};
use link_files::proto::MACHINE_CHANNEL;
use link_files::serve::Access;
use link_remote::gate::Thing;

use crate::grants::Grant;

/// What a peer may do now: nothing for a key that is not paired (the caller's rule), else its line in the grants file.
pub type GrantOf = Arc<dyn Fn(&PublicKey) -> Grant + Send + Sync>;

/// Register the peer channels on `registry`. `state_dir` is the host's own config folder (hidden if it lies inside a shared folder).
pub fn serve(registry: &Registry, grant_of: GrantOf, state_dir: &Path, tick: Duration) {
    let state = state_dir.to_path_buf();
    let g = grant_of.clone();
    link_files::serve::serve_for(
        registry,
        MACHINE_CHANNEL,
        Arc::new(move |key: &PublicKey| {
            let folder = g(key).folder?;
            let root = crate::folder::open_root(&folder.path, &state, &[]).ok()?;
            Some(Access {
                root: Arc::new(root),
                read_only: folder.read_only,
            })
        }),
        tick,
    );
    link_remote::gate::serve_gated(
        registry,
        Arc::new(move |key: &PublicKey, thing: Thing| {
            let g = grant_of(key);
            match thing {
                Thing::Shell => g.shell,
                Thing::Ports => g.ports,
            }
        }),
        tick,
    );
}
