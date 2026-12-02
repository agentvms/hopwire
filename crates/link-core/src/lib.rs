// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Connection layer shared by the person-side and machine-side programs. General on purpose:
//! named channels over one end-to-end encrypted connection; files are the first user, terminals
//! and port forwards could be later ones. See `docs/protocol.md`.

pub mod acl;
pub mod answer;
pub mod client;
mod dial;
pub mod direct;
pub mod error;
pub mod frame;
pub mod keys;
pub mod msg;
mod noise;
pub mod registry;
pub mod relay;
pub mod server;
pub mod session;
pub mod set;
pub mod stun;
#[cfg(windows)]
mod winacl;
#[cfg(windows)]
pub use winacl::current_user_sid;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;

pub use client::{Client, ClientConfig, LinkState};
pub use dial::{connect_ws, Dialer, WsDialer};
pub use error::{Error, Result};
pub use keys::{KeyPair, PublicKey, Secret};
pub use registry::Registry;
pub use relay::{RelayDialer, RendezvousId, Side};
pub use server::Server;
pub use session::{
    Addrs, Counters, Credit, Liveness, Route, Session, Stream, StreamCloser, StreamRx, StreamTx,
};

/// Version of the wire protocol both sides must agree on.
pub const PROTOCOL_VERSION: u32 = 1;

/// `<version> (protocol <n>)`: what follows the program name in `--version` output (clap adds the name).
pub fn version_tail() -> String {
    format!(
        "{} (protocol {PROTOCOL_VERSION})",
        env!("CARGO_PKG_VERSION")
    )
}

/// The whole `--version` line: `<program> <version> (protocol <n>)`.
pub fn version_line(program: &str) -> String {
    format!("{program} {}", version_tail())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_program_and_protocol() {
        let l = version_line("link");
        assert!(l.starts_with("link "));
        assert!(l.ends_with("(protocol 1)"));
    }
}
