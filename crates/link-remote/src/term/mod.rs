// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The computer's own terminal: raw mode for the length of a shell, always put back. Unix uses termios; Windows the console modes
//! (`crate::console` holds the arithmetic). Both give the same functions, with `Fd` the descriptor number (0 is the keyboard, 1 the screen).

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
