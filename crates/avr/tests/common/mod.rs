// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Shared by the pairing tests: the fake hub and two computers' worth of state.
#![allow(dead_code)]

pub mod hub;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use avr::pair::{Clock, Options};
use link_core::KeyPair;

static N: AtomicUsize = AtomicUsize::new(0);

/// One computer: its config dir (with a device key's public half known), its own clock.
pub struct Computer {
    pub dir: PathBuf,
    pub key: KeyPair,
    pub name: String,
    pub clock: Clock,
}

impl Computer {
    pub fn new(name: &str) -> Computer {
        let dir = std::env::temp_dir().join(format!(
            "avr-pair-test-{}-{}-{name}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Computer {
            dir,
            key: KeyPair::generate(),
            name: name.to_string(),
            clock: Clock::new(),
        }
    }

    pub fn opts(&self, hub: &str) -> Options {
        let mut o = Options::new(hub, &self.name);
        o.clock = self.clock.clone();
        o
    }

    pub fn peers(&self) -> Vec<(link_core::PublicKey, String)> {
        link_host::devices::read(&self.dir.join("peers"))
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
