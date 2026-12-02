// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `avr mount` where there is no folder to open in place (Windows): every way in says so in plain words. The real one is `mount.rs`
//! (Linux and Mac), which a Windows build does not carry.

use std::path::{Path, PathBuf};
use std::time::Duration;

use link_core::KeyPair;

use crate::app::Target;
use crate::{provider, store};

/// One mount of ours: the folder it is at and the machine id. Windows has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    pub point: PathBuf,
    pub id: String,
}

/// Nothing is ever mounted here.
pub fn current_mounts(_entries: &[store::Entry]) -> Vec<Mounted> {
    Vec::new()
}

/// What `avr mount` and `avr unmount` say on a system that cannot do it.
pub fn not_here() -> String {
    format!(
        "{bin} mount works on Linux and on a Mac only; it is not on Windows yet. Copy files with {bin} cp, or open a shell with {bin} shell.",
        bin = provider::bin()
    )
}

/// Always `Some`: this system is missing what mounting needs.
pub fn missing_pieces() -> Option<String> {
    Some(not_here())
}

pub struct StartArgs<'a> {
    pub root: &'a Path,
    pub entry: &'a store::Entry,
    pub dir_arg: Option<PathBuf>,
    pub home: &'a Path,
    pub exe: &'a Path,
    pub wake: Option<provider::Wake>,
    pub names: Vec<String>,
    pub wake_timeout: Duration,
}

pub async fn start(_a: StartArgs<'_>) -> Result<u8, String> {
    Err(not_here())
}

pub async fn serve(
    _key: KeyPair,
    _to: Target,
    _entry: &store::Entry,
    _point: &Path,
    _home: &Path,
) -> Result<u8, String> {
    Err(not_here())
}

pub async fn unmount(_root: &Path, _what: Option<&str>, _discard: bool) -> Result<u8, String> {
    Err(not_here())
}
