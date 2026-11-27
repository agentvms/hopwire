// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Handlers and hooks that belong to the endpoint, not to any one socket: they outlive every
//! connection and apply again to each new one, on both sides.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::session::{Session, Stream};

pub type Handler = Arc<dyn Fn(Stream) + Send + Sync>;
pub type Hook = Arc<dyn Fn(&Session) + Send + Sync>;

#[derive(Default)]
pub struct Registry {
    handlers: RwLock<HashMap<String, Handler>>,
    hooks: RwLock<Vec<Hook>>,
}

impl Registry {
    pub fn new() -> Arc<Registry> {
        Arc::new(Registry::default())
    }

    /// Serve a named channel: the handler runs for every stream the peer opens on it,
    /// on every connection, now and after each reconnect.
    pub fn handle(&self, channel: &str, h: impl Fn(Stream) + Send + Sync + 'static) {
        self.handlers
            .write()
            .unwrap()
            .insert(channel.to_string(), Arc::new(h));
    }

    /// Run on every new session (register state, announce yourself, ...).
    pub fn on_session(&self, h: impl Fn(&Session) + Send + Sync + 'static) {
        self.hooks.write().unwrap().push(Arc::new(h));
    }

    /// The handler serving `channel`, if one is registered (a program that wraps another's handlers asks for them here).
    pub fn handler(&self, channel: &str) -> Option<Handler> {
        self.handlers.read().unwrap().get(channel).cloned()
    }

    pub(crate) fn run_hooks(&self, s: &Session) {
        let hooks: Vec<Hook> = self.hooks.read().unwrap().clone();
        for h in hooks {
            h(s);
        }
    }
}
