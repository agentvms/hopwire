// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No sign-in, or the platform refused the credential (HTTP 401/403).
    #[error("the platform refused the sign-in (HTTP {0})")]
    Unauthorized(u16),
    /// The machine is not available now: stopped or starting (HTTP 503).
    #[error("the machine is not running (retry after {0:?})")]
    Unavailable(Duration),
    /// The machine's address answers 404: the front door does not know it. Not proof the machine is gone.
    #[error("the machine's address is not known (HTTP 404)")]
    AddressUnknown,
    /// The machine's address sends the caller somewhere else (HTTP 30x): true of running, stopped and
    /// deleted machines alike.
    #[error("the machine's address asks for a platform sign-in (HTTP {0})")]
    Redirected(u16),
    #[error("connection failed: {0}")]
    Connect(String),
    /// A relay hub refused in plain words (a limit it holds, such as the month's allowance). The words are the hub's own,
    /// safe to show: they carry no number of an HTTP status and never a credential.
    #[error("{0}")]
    Hub(String),
    #[error("handshake failed: {0}")]
    Handshake(String),
    /// The machine's key is not the one pinned at pairing.
    #[error("the machine's key does not match the pinned key")]
    WrongMachine,
    /// The machine did not accept this device's key.
    #[error("the machine does not accept this device")]
    DeviceRejected,
    #[error("not connected")]
    Offline,
    #[error("the connection or stream is closed")]
    Closed,
    #[error("unknown channel")]
    UnknownChannel,
    #[error("timed out")]
    Timeout,
}

pub type Result<T> = std::result::Result<T, Error>;
