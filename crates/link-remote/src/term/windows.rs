// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The computer's own terminal on Windows: the console's modes set for the length of a shell and always put back. The flag arithmetic
//! is `crate::console` (tested on every platform); this file only applies it with the system calls.
//!
//! Descriptor numbers are the C ones: 0 is the keyboard, 1 the screen, 2 the error stream.

use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    FreeConsole, GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, PeekConsoleInputW,
    ReadConsoleInputW, ReadConsoleW, SetConsoleMode, CONSOLE_SCREEN_BUFFER_INFO, INPUT_RECORD,
    KEY_EVENT, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::console;

/// A terminal: the C descriptor number (0, 1 or 2).
pub type Fd = i32;
/// The person's keyboard and screen.
pub const STDIN: Fd = 0;
pub const STDOUT: Fd = 1;

/// The console handle for a descriptor number.
fn handle(fd: Fd) -> io::Result<HANDLE> {
    let which = match fd {
        0 => STD_INPUT_HANDLE,
        1 => STD_OUTPUT_HANDLE,
        2 => STD_ERROR_HANDLE,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a standard stream",
            ))
        }
    };
    // SAFETY: GetStdHandle reads the process's standard handles.
    let h = unsafe { GetStdHandle(which) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(h)
}

fn get_mode(h: HANDLE) -> io::Result<u32> {
    let mut m = 0u32;
    // SAFETY: a valid out pointer; fails (not crashes) when the handle is not a console.
    if unsafe { GetConsoleMode(h, &mut m) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(m)
}

fn set_mode(h: HANDLE, m: u32) -> io::Result<()> {
    // SAFETY: plain call on a console handle.
    if unsafe { SetConsoleMode(h, m) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A handle (as a number, so it can sit in a static) and the mode it had.
type Saved = (isize, u32);

/// The modes to restore, kept where a panic hook or the console-close path can reach them too.
static SAVED: Mutex<(Option<Saved>, Option<Saved>)> = Mutex::new((None, None));

/// Raw mode on the console until dropped. `restore_now` is also called from the panic hook and the console-close path, so the
/// person's console is never left raw.
pub struct RawGuard {
    fd: Fd,
}

impl RawGuard {
    /// Shell mode: no line collecting, no echo, Ctrl-C and every other key arrive as bytes (terminal sequences for arrows).
    pub fn new(fd: Fd) -> io::Result<RawGuard> {
        RawGuard::apply(fd, console::raw_input, console::raw_output, true)
    }

    /// Keys one at a time for prompts: the same input mode, output left alone apart from showing terminal sequences.
    pub fn keys(fd: Fd) -> io::Result<RawGuard> {
        RawGuard::apply(fd, console::keys_input, console::keys_output, false)
    }

    fn apply(
        fd: Fd,
        input: fn(u32) -> u32,
        output: fn(u32) -> u32,
        output_required: bool,
    ) -> io::Result<RawGuard> {
        let hin = handle(fd)?;
        let saved_in = get_mode(hin)?;
        let out = handle(STDOUT)
            .ok()
            .and_then(|h| get_mode(h).ok().map(|m| (h, m)));
        if out.is_none() && output_required {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the screen is not a console",
            ));
        }
        *SAVED.lock().unwrap() = (
            Some((hin as isize, saved_in)),
            out.map(|(h, m)| (h as isize, m)),
        );
        if let Err(e) = set_mode(hin, input(saved_in)) {
            *SAVED.lock().unwrap() = (None, None);
            return Err(e);
        }
        if let Some((h, m)) = out {
            if let Err(e) = set_mode(h, output(m)) {
                if output_required {
                    restore_now();
                    return Err(io::Error::new(
                        e.kind(),
                        format!("this console cannot show terminal sequences ({e}); it needs Windows 10 or newer"),
                    ));
                }
            }
        }
        Ok(RawGuard { fd })
    }

    pub fn fd(&self) -> Fd {
        self.fd
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        restore_now();
    }
}

/// Put the console back (once; later calls do nothing).
pub fn restore_now() {
    let (input, output) = std::mem::take(&mut *SAVED.lock().unwrap());
    for (h, m) in [input, output].into_iter().flatten() {
        let _ = set_mode(h as HANDLE, m);
    }
}

/// Make a panic put the console back before the message prints (release builds abort on panic, so `Drop` would not run).
pub fn restore_on_panic() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_now();
        prev(info);
    }));
}

/// What was read from the console and not given out yet (UTF-8), and a high surrogate that waits for its partner.
struct Pending {
    bytes: VecDeque<u8>,
    high: Option<u16>,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending {
    bytes: VecDeque::new(),
    high: None,
});

/// Read what the console has (at least one character) into `PENDING`. `Ok(false)` at the end of the input.
fn fill_from_console(h: HANDLE) -> io::Result<bool> {
    let mut wide = [0u16; 128];
    let mut got = 0u32;
    // SAFETY: a valid buffer and out pointer; the last argument (input control) is optional.
    let ok = unsafe {
        ReadConsoleW(
            h,
            wide.as_mut_ptr().cast(),
            wide.len() as u32,
            &mut got,
            std::ptr::null(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if got == 0 {
        return Ok(false);
    }
    let mut p = PENDING.lock().unwrap();
    let mut units: Vec<u16> = p.high.take().into_iter().collect();
    units.extend_from_slice(&wide[..got as usize]);
    if units.last().is_some_and(|u| (0xd800..0xdc00).contains(u)) {
        p.high = units.pop(); // the other half comes with the next read
    }
    let text = String::from_utf16_lossy(&units);
    p.bytes.extend(text.as_bytes());
    Ok(true)
}

/// One byte from the keyboard (`fd` 0). `Ok(None)` at end of input. Text is UTF-8, whatever the console's code page is.
pub fn read_byte(fd: Fd) -> io::Result<Option<u8>> {
    use std::io::Read;
    let h = handle(fd)?;
    if get_mode(h).is_err() {
        // not a console (a pipe or a file): plain reads
        let mut b = [0u8; 1];
        return match std::io::stdin().read(&mut b)? {
            0 => Ok(None),
            _ => Ok(Some(b[0])),
        };
    }
    loop {
        if let Some(b) = PENDING.lock().unwrap().bytes.pop_front() {
            return Ok(Some(b));
        }
        if !fill_from_console(h)? {
            return Ok(None);
        }
    }
}

/// Is a byte (or the end of the input) there to read within `ms` milliseconds?
pub fn wait_readable(fd: Fd, ms: u64) -> bool {
    if !PENDING.lock().unwrap().bytes.is_empty() {
        return true;
    }
    let Ok(h) = handle(fd) else { return true };
    if get_mode(h).is_err() {
        return true; // a pipe or a file: the read says what
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let wait = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: waits on the console input handle for a bounded time.
        if unsafe { WaitForSingleObject(h, wait) } != WAIT_OBJECT_0 {
            return false;
        }
        // something is queued; it may be a mouse move or a key release, which a read would skip and then block on
        // SAFETY: a valid buffer of records and out pointer.
        let mut rec: [INPUT_RECORD; 16] = unsafe { std::mem::zeroed() };
        let mut n = 0u32;
        if unsafe { PeekConsoleInputW(h, rec.as_mut_ptr(), rec.len() as u32, &mut n) } == 0 {
            return true;
        }
        let has_key = rec[..n as usize].iter().any(|r| {
            // SAFETY: the union member read is the one the event type names.
            u32::from(r.EventType) == KEY_EVENT
                && unsafe {
                    r.Event.KeyEvent.bKeyDown != 0 && r.Event.KeyEvent.uChar.UnicodeChar != 0
                }
        });
        if has_key || n == 0 {
            return true;
        }
        // only things nobody wants: throw them away and keep waiting
        let mut eaten = 0u32;
        // SAFETY: reads (and so removes) at most the records just peeked.
        unsafe { ReadConsoleInputW(h, rec.as_mut_ptr(), n, &mut eaten) };
    }
}

/// Ctrl-C ends a blocking read with an interrupt on Unix. On Windows the console ends the program (line mode) or hands Ctrl-C over as
/// the byte 0x03 (keys mode), so there is nothing to arrange; this exists so the same code compiles.
pub struct InterruptReads;

impl InterruptReads {
    pub fn new() -> io::Result<InterruptReads> {
        Ok(InterruptReads)
    }
}

/// A program the Task Scheduler starts at logon is given a console window; let it go, so the person is not left looking at a black window
/// that must stay open. Output after this goes nowhere (the handles were the console's).
pub fn detach_console() {
    // SAFETY: gives up the console of this process; harmless when there is none.
    unsafe { FreeConsole() };
}

/// Is `fd` a console?
pub fn is_tty(fd: Fd) -> bool {
    handle(fd).and_then(get_mode).is_ok()
}

/// `(rows, columns)` of the console window on `fd`, if it is one.
pub fn window_size(fd: Fd) -> Option<(u16, u16)> {
    let h = handle(fd).ok()?;
    // SAFETY: a valid out structure; fails when the handle is not a console screen.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    if unsafe { GetConsoleScreenBufferInfo(h, &mut info) } == 0 {
        return None;
    }
    let w = &info.srWindow;
    let rows = i32::from(w.Bottom) - i32::from(w.Top) + 1;
    let cols = i32::from(w.Right) - i32::from(w.Left) + 1;
    Some((u16::try_from(rows).ok()?, u16::try_from(cols).ok()?))
}
