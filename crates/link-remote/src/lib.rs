// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The channels that put a terminal's worth of tools on the link: `exec` (run a program), `shell`
//! (an interactive shell on a pty) and `cp` (copy files and folders both ways).
//!
//! Direction of trust: only the computer opens these streams, and only the machine's program registers
//! handlers (`serve_all`). `avr` registers none, so a machine that opens one gets the refused `Open`
//! like any unknown channel. The machine runs the computer's request as an argument vector and
//! never builds shell text from it.

pub mod connect;
pub mod conpty;
#[cfg(windows)]
mod conpty_win;
pub mod console;
#[cfg(any(windows, test))]
mod contain;
pub mod cp;
pub mod desktop;
pub mod exec;
pub mod forward;
mod fsmode;
pub mod gate;
pub mod proto;
#[cfg(unix)]
pub mod pty;
pub mod shell;
pub mod stopping;
pub mod term;
pub mod wincmdline;
#[cfg(windows)]
mod winproc;

pub use desktop::DESKTOP;
pub use forward::{FWD, RFWD};
pub use proto::{CP, EXEC, SHELL};

/// Register every channel this crate serves. Only the machine's program calls this.
pub fn serve_all(registry: &link_core::Registry) {
    serve_all_with(registry, desktop::DesktopConfig::default());
}

/// Like `serve_all`, with the machine's own facts about its desktop. Shell, run and copy are served on Unix (a pty, an argument vector) and on
/// Windows (a pseudo console, a command line written by `wincmdline`); the same channels, the same messages.
pub fn serve_all_with(registry: &link_core::Registry, desktop: desktop::DesktopConfig) {
    desktop::serve(registry, desktop);
    exec::serve(registry);
    forward::serve(registry);
    shell::serve(registry);
    cp::serve(registry);
}
