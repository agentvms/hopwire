// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `hopwire`: the program on a person's computer. All of it is the `avr` library, run with no platform of its own: it pairs
//! with other computers through a hub (the hosted one by default, or your own) and shares folders, a shell and ports with them.

#[tokio::main]
async fn main() -> std::process::ExitCode {
    avr::run(&avr::Plain).await
}
