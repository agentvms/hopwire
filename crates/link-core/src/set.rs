// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The live sessions of one endpoint (a small pool). New streams go to the least busy one.

use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::session::{Route, Session, Stream};

#[derive(Clone, Default)]
pub struct SessionSet {
    live: Arc<Mutex<Vec<Session>>>,
}

impl SessionSet {
    pub(crate) fn add(&self, s: Session) {
        self.live.lock().unwrap().push(s);
    }

    /// Drop ended sessions; how many platform-route sessions are left (the pool the supervisor refills).
    pub(crate) fn prune_platform(&self) -> usize {
        let mut l = self.live.lock().unwrap();
        l.retain(|s| !s.is_closed());
        l.iter().filter(|s| s.route() == Route::Platform).count()
    }

    /// `Direct` while any direct session is up, else `Platform`.
    pub fn route(&self) -> Route {
        if self
            .live
            .lock()
            .unwrap()
            .iter()
            .any(|s| !s.is_closed() && s.route() == Route::Direct)
        {
            Route::Direct
        } else {
            Route::Platform
        }
    }

    pub fn len(&self) -> usize {
        self.live
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.is_closed())
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn sessions(&self) -> Vec<Session> {
        self.live
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.is_closed())
            .cloned()
            .collect()
    }

    /// Open a stream on the least busy live session (direct sessions first). Fails at once when nothing is connected,
    /// so a caller can report an error instead of hanging.
    pub async fn open(&self, channel: &str, control: bool) -> Result<Stream> {
        let all = self.sessions();
        let direct: Vec<Session> = all
            .iter()
            .filter(|s| s.route() == Route::Direct)
            .cloned()
            .collect();
        // New streams prefer the direct route; a stream stays on its session for its whole life.
        let best = (if direct.is_empty() { all } else { direct })
            .into_iter()
            .min_by_key(|s| s.open_streams())
            .ok_or(Error::Offline)?;
        best.open(channel, control).await
    }
}
