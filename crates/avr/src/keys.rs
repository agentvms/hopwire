// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Keys from a person's terminal, decoded from bytes so tests can type them: arrows, Enter, Tab, Backspace,
//! Ctrl-C and printable characters. `Input` is what a prompt reads from; `Tty` is the real terminal and `Typed`
//! is bytes made up by a test.

use std::collections::VecDeque;
use std::io;
use std::os::fd::RawFd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Tab,
    Backspace,
    /// Ctrl-C: the person wants out.
    CtrlC,
    /// Ctrl-D, or the end of the input.
    CtrlD,
    /// Ctrl-U: clear the line.
    CtrlU,
    /// Ctrl-W: delete the last word.
    CtrlW,
    Esc,
    Char(char),
}

/// Why a prompt stopped without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Ctrl-C (a key in keys mode, a signal in line mode).
    Interrupted,
    /// The input ended (Ctrl-D, closed pipe).
    Ended,
}

/// Where a prompt reads from.
pub trait Input {
    /// The next key. Blocks until one comes.
    fn key(&mut self) -> Result<Key, Stop>;
    /// The next whole line, without its line break (a terminal in its normal line mode).
    fn line(&mut self) -> Result<String, Stop>;
    /// The prompts are done for now: give the terminal back (the next key takes it again).
    fn release(&mut self) {}
    /// Is a key (or the end of the input) there within `ms` milliseconds? Lets a prompt redraw when other news comes.
    fn wait(&mut self, _ms: u64) -> bool {
        true
    }
}

pub trait Bytes {
    /// `Ok(None)` at the end of the input; an interrupt is an `Interrupted` error.
    fn byte(&mut self) -> io::Result<Option<u8>>;
    fn ready(&mut self, _ms: u64) -> bool {
        true
    }
}

/// Decodes keys from any byte source.
pub struct Keys<B: Bytes> {
    pub src: B,
    /// A byte read ahead (after Esc) that was not part of a sequence.
    back: Option<u8>,
}

impl<B: Bytes> Keys<B> {
    pub fn new(src: B) -> Keys<B> {
        Keys { src, back: None }
    }

    fn next_byte(&mut self) -> Result<Option<u8>, Stop> {
        if let Some(b) = self.back.take() {
            return Ok(Some(b));
        }
        match self.src.byte() {
            Ok(b) => Ok(b),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(Stop::Interrupted),
            Err(_) => Ok(None),
        }
    }

    fn escape(&mut self) -> Result<Key, Stop> {
        if !self.src.ready(30) {
            return Ok(Key::Esc);
        }
        let Some(b) = self.next_byte()? else {
            return Ok(Key::Esc);
        };
        if b != b'[' && b != b'O' {
            self.back = Some(b);
            return Ok(Key::Esc);
        }
        // the rest of the sequence, up to its final byte
        let mut last = 0u8;
        for _ in 0..8 {
            if !self.src.ready(30) {
                break;
            }
            let Some(c) = self.next_byte()? else { break };
            last = c;
            if (0x40..=0x7e).contains(&c) {
                break;
            }
        }
        Ok(match last {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            _ => Key::Esc,
        })
    }
}

impl<B: Bytes> Input for Keys<B> {
    fn key(&mut self) -> Result<Key, Stop> {
        loop {
            let Some(b) = self.next_byte()? else {
                return Err(Stop::Ended);
            };
            return Ok(match b {
                3 => Key::CtrlC,
                4 => Key::CtrlD,
                9 => Key::Tab,
                b'\r' | b'\n' => Key::Enter,
                21 => Key::CtrlU,
                23 => Key::CtrlW,
                8 | 127 => Key::Backspace,
                27 => self.escape()?,
                b if b < 32 => continue,
                b if b < 128 => Key::Char(b as char),
                lead => {
                    let extra = match lead {
                        0xc0..=0xdf => 1,
                        0xe0..=0xef => 2,
                        0xf0..=0xf7 => 3,
                        _ => continue,
                    };
                    let mut bytes = vec![lead];
                    for _ in 0..extra {
                        match self.next_byte()? {
                            Some(c) => bytes.push(c),
                            None => break,
                        }
                    }
                    match std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|s| s.chars().next())
                    {
                        Some(c) => Key::Char(c),
                        None => continue,
                    }
                }
            });
        }
    }

    fn line(&mut self) -> Result<String, Stop> {
        let mut raw = Vec::new();
        loop {
            match self.next_byte()? {
                None if raw.is_empty() => return Err(Stop::Ended),
                None | Some(b'\n') => break,
                Some(b'\r') => {}
                Some(b) => raw.push(b),
            }
        }
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }

    fn wait(&mut self, ms: u64) -> bool {
        self.back.is_some() || self.src.ready(ms)
    }
}

/// The real terminal, one byte at a time.
pub struct Tty(pub RawFd);

impl Bytes for Tty {
    fn byte(&mut self) -> io::Result<Option<u8>> {
        link_remote::term::read_byte(self.0)
    }

    fn ready(&mut self, ms: u64) -> bool {
        let mut p = libc::pollfd {
            fd: self.0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll on one valid pollfd for a bounded time.
        let n = unsafe { libc::poll(&mut p, 1, i32::try_from(ms).unwrap_or(i32::MAX)) };
        n != 0 // an error or a hangup is "something to read": the read says what
    }
}

/// The person at the real terminal (stdin): keys one at a time in the fancy look, whole lines in the plain one. The
/// terminal is taken only while a question is open and given back after it (`release`, or on drop).
pub struct Live {
    keys: Keys<Tty>,
    guard: Option<link_remote::term::RawGuard>,
    interrupt: Option<link_remote::term::InterruptReads>,
}

impl Default for Live {
    fn default() -> Live {
        Live::new()
    }
}

impl Live {
    pub fn new() -> Live {
        link_remote::term::restore_on_panic();
        Live {
            keys: Keys::new(Tty(0)),
            guard: None,
            interrupt: None,
        }
    }
}

impl Input for Live {
    fn key(&mut self) -> Result<Key, Stop> {
        if self.guard.is_none() {
            self.guard = link_remote::term::RawGuard::keys(0).ok();
        }
        self.keys.key()
    }

    fn line(&mut self) -> Result<String, Stop> {
        if self.interrupt.is_none() {
            self.interrupt = link_remote::term::InterruptReads::new().ok();
        }
        self.keys.line()
    }

    fn release(&mut self) {
        self.guard = None;
        self.interrupt = None;
    }

    fn wait(&mut self, ms: u64) -> bool {
        // keys must arrive one at a time while a screen waits for them, not a line at a time
        if self.guard.is_none() {
            self.guard = link_remote::term::RawGuard::keys(0).ok();
        }
        self.keys.wait(ms)
    }
}

/// Bytes a test types.
pub struct Typed(VecDeque<u8>);

impl Typed {
    pub fn new(bytes: &[u8]) -> Keys<Typed> {
        Keys::new(Typed(bytes.iter().copied().collect()))
    }
}

impl Bytes for Typed {
    fn byte(&mut self) -> io::Result<Option<u8>> {
        Ok(self.0.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(bytes: &[u8]) -> Vec<Key> {
        let mut k = Typed::new(bytes);
        std::iter::from_fn(|| k.key().ok()).collect()
    }

    #[test]
    fn arrows_numbers_enter_and_the_editing_keys_are_decoded() {
        assert_eq!(
            all(b"\x1b[A\x1b[B\x1b[C\x1b[D\x1bOA2\r\n\t\x7f\x08"),
            vec![
                Key::Up,
                Key::Down,
                Key::Right,
                Key::Left,
                Key::Up,
                Key::Char('2'),
                Key::Enter,
                Key::Enter,
                Key::Tab,
                Key::Backspace,
                Key::Backspace
            ]
        );
        assert_eq!(
            all(&[3, 4, 21, 23]),
            vec![Key::CtrlC, Key::CtrlD, Key::CtrlU, Key::CtrlW]
        );
    }

    #[test]
    fn a_pasted_path_with_non_ascii_letters_arrives_whole_and_odd_sequences_are_dropped() {
        assert_eq!(
            all("é/ü".as_bytes()),
            vec![Key::Char('é'), Key::Char('/'), Key::Char('ü')]
        );
        // a lone Esc, and a longer sequence (Delete) that is not one of ours
        assert_eq!(all(b"\x1b"), vec![Key::Esc]);
        assert_eq!(all(b"\x1b[3~x"), vec![Key::Esc, Key::Char('x')]);
        assert_eq!(
            all(b"\x1b3"),
            vec![Key::Esc, Key::Char('3')],
            "the byte after a lone Esc is not lost"
        );
    }

    #[test]
    fn a_line_is_read_up_to_the_line_break_and_the_end_of_input_is_a_stop() {
        let mut k = Typed::new(b"one\r\ntwo\nlast");
        assert_eq!(k.line().unwrap(), "one");
        assert_eq!(k.line().unwrap(), "two");
        assert_eq!(k.line().unwrap(), "last");
        assert_eq!(k.line(), Err(Stop::Ended));
        assert_eq!(k.key(), Err(Stop::Ended));
    }
}
