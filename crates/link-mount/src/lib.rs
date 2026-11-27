// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A folder on the other side of the link, as an ordinary folder here.
//!
//! `vfs` is the whole behaviour (listing kept current, files fetched when opened and cached, writes pushed back,
//! every wait bounded); `fuse` is the thin kernel-facing shell over it (Linux). Both directions use it: the
//! machine mounts the computer's shared folder, and `avr mount` mounts the machine's folder.

#[cfg(target_os = "linux")]
pub mod fuse;
pub mod vfs;
pub mod webdav;
