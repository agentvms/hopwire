// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Sharing a folder over the link: the wire protocol, safe access to the shared folder, and
//! the person-side service that answers the machine's requests.

pub mod limits;
pub mod ntfs;
pub mod proto;
pub mod root;
pub mod serve;
pub use root::Root;
pub use serve::{serve, Service, Stats};
