// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The person-side program as a library: the commands (setup, share, run, shell, cp, mount ...), the background service and the
//! status views. It dials out; nothing listens on this computer.
//!
//! What belongs to a hosted service on the other side (its sign-in, its machine list, waking a machine, its cloud folder
//! and its words) is not here: a program passes it in as a [`Provider`] and starts with [`run`].

pub mod anyend;
pub mod app;
pub mod ask;
pub mod cloud;
pub mod cmds;
pub mod config;
pub mod credential;
pub mod fingerprint;
pub mod keys;
pub mod live;
#[cfg(unix)]
pub mod macmount;
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // the Mac only says it is not there yet
pub mod mount;
#[cfg(not(unix))]
#[path = "nomount.rs"]
pub mod mount;
pub mod pair;
mod pairwords;
pub mod peers;
pub mod picker;
pub mod platform;
pub mod provider;
pub mod remote;
pub mod route;
pub mod said;
pub mod service;
mod sig;
pub mod store;
pub mod ui;
pub mod view;
pub mod winservice;
pub mod wizard;

pub use provider::{
    provider, words, Ask, Choices, Command, Context, Failure, Listed, Plain, Provider, Redeemed,
    Verdict, Wake, Watch, Words, BINARY_NAME, DEFAULT_HUB, PRODUCT_NAME,
};

/// Run the program with `provider` as its other side: parse the command line, do the command, give the exit status.
pub async fn run(provider: &'static dyn Provider) -> std::process::ExitCode {
    provider::install(provider);
    app::main().await
}
