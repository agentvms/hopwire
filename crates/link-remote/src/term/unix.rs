// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The computer's own terminal: raw mode for the length of a shell, always put back.

use std::io;
use std::os::fd::RawFd;
use std::sync::Mutex;

/// A terminal: a file descriptor number on Unix.
pub type Fd = RawFd;
/// The person's keyboard and screen.
pub const STDIN: Fd = 0;
pub const STDOUT: Fd = 1;

/// The settings to restore, kept where a panic hook or a signal path can reach them too.
static SAVED: Mutex<Option<(RawFd, libc::termios)>> = Mutex::new(None);

/// Raw mode on a terminal until dropped. `restore_now` is also called from the panic hook and the
/// SIGTERM/SIGHUP path, so the person's terminal is never left raw.
pub struct RawGuard {
    fd: RawFd,
}

impl RawGuard {
    pub fn new(fd: RawFd) -> io::Result<RawGuard> {
        // SAFETY: tcgetattr/cfmakeraw/tcsetattr with a valid termios on the person's terminal.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return Err(io::Error::last_os_error());
            }
            *SAVED.lock().unwrap() = Some((fd, t));
            libc::cfmakeraw(&mut t);
            if libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
                *SAVED.lock().unwrap() = None;
                return Err(io::Error::last_os_error());
            }
        }
        Ok(RawGuard { fd })
    }

    /// Keys one at a time without touching the output: no line buffering, no echo, and Ctrl-C arrives as the byte
    /// 0x03 (the caller puts the terminal back and says what was saved) instead of killing the program. Output
    /// processing stays on, so `\n` still starts a new line. Put back on drop, like `new`.
    pub fn keys(fd: RawFd) -> io::Result<RawGuard> {
        // SAFETY: tcgetattr/tcsetattr with a valid termios on the person's terminal.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return Err(io::Error::last_os_error());
            }
            *SAVED.lock().unwrap() = Some((fd, t));
            t.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
            t.c_iflag &= !(libc::ICRNL | libc::IXON);
            t.c_cc[libc::VMIN] = 1;
            t.c_cc[libc::VTIME] = 0;
            if libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
                *SAVED.lock().unwrap() = None;
                return Err(io::Error::last_os_error());
            }
        }
        Ok(RawGuard { fd })
    }

    pub fn fd(&self) -> RawFd {
        self.fd
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        restore_now();
    }
}

/// Put the terminal back (once; later calls do nothing).
pub fn restore_now() {
    if let Some((fd, t)) = SAVED.lock().unwrap().take() {
        // SAFETY: restores the settings saved from the same descriptor.
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &t);
        }
    }
}

/// Make a panic put the terminal back before the message prints (release builds abort on panic, so `Drop` would not run).
pub fn restore_on_panic() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_now();
        prev(info);
    }));
}

/// One byte from `fd`. `Ok(None)` at end of input; an interrupt (Ctrl-C with signals on, EINTR) is an
/// `Interrupted` error, never retried, so a prompt can stop and say what was saved.
pub fn read_byte(fd: RawFd) -> io::Result<Option<u8>> {
    let mut b = 0u8;
    // SAFETY: reads at most one byte into a valid buffer.
    let n = unsafe { libc::read(fd, std::ptr::from_mut(&mut b).cast(), 1) };
    match n {
        1 => Ok(Some(b)),
        0 => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Make Ctrl-C (SIGINT) end a blocking `read_byte` with `Interrupted` instead of killing the program, until the
/// returned guard is dropped (the old behaviour comes back). The handler does nothing; the read returning is the signal.
pub struct InterruptReads {
    old: libc::sigaction,
}

extern "C" fn nothing(_: libc::c_int) {}

impl InterruptReads {
    pub fn new() -> io::Result<InterruptReads> {
        // SAFETY: installs a handler that does nothing, without SA_RESTART, and keeps the old action to put back.
        unsafe {
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = nothing as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut new.sa_mask);
            new.sa_flags = 0;
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGINT, &new, &mut old) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(InterruptReads { old })
        }
    }
}

impl Drop for InterruptReads {
    fn drop(&mut self) {
        // SAFETY: restores the action saved in `new`.
        unsafe {
            libc::sigaction(libc::SIGINT, &self.old, std::ptr::null_mut());
        }
    }
}

/// A program started by the system's service manager on Windows is given a console window; Unix has nothing to give up.
pub fn detach_console() {}

/// `(rows, columns)` of the terminal on `fd`, if it is one.
pub fn window_size(fd: Fd) -> Option<(u16, u16)> {
    crate::pty::get_size(fd)
}

/// Is a byte (or the end of the input) there to read within `ms` milliseconds?
pub fn wait_readable(fd: Fd, ms: u64) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll on one valid pollfd for a bounded time.
    let n = unsafe { libc::poll(&mut p, 1, i32::try_from(ms).unwrap_or(i32::MAX)) };
    n != 0 // an error or a hangup is "something to read": the read says what
}

pub fn is_tty(fd: RawFd) -> bool {
    // SAFETY: isatty on any descriptor number is safe.
    unsafe { libc::isatty(fd) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty;
    use std::os::fd::AsRawFd;

    /// The saved settings are global; tests that touch them take turns.
    static LOCK: Mutex<()> = Mutex::new(());

    fn flags(fd: RawFd) -> libc::tcflag_t {
        // SAFETY: reads termios from a valid terminal descriptor.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(fd, &mut t), 0);
            t.c_lflag
        }
    }

    #[test]
    fn dropping_the_guard_puts_the_terminal_back() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = pty::open(24, 80).unwrap();
        let fd = p.slave.as_raw_fd();
        let before = flags(fd);
        assert!(before & libc::ICANON != 0);
        {
            let _g = RawGuard::new(fd).unwrap();
            assert_eq!(flags(fd) & libc::ICANON, 0, "raw mode is on");
        }
        assert_eq!(flags(fd), before, "restored on drop");
        // restoring twice, or with nothing saved, is harmless
        restore_now();
    }

    #[test]
    fn keys_mode_reads_ctrl_c_as_a_byte_and_drop_puts_the_terminal_back() {
        use std::io::Write;
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = pty::open(24, 80).unwrap();
        let fd = p.slave.as_raw_fd();
        let before = flags(fd);
        let mut master = std::fs::File::from(p.master);
        {
            let _g = RawGuard::keys(fd).unwrap();
            let now = flags(fd);
            assert_eq!(
                now & (libc::ICANON | libc::ECHO | libc::ISIG),
                0,
                "keys mode"
            );
            master.write_all(&[0x03, b'a', 0x1b]).unwrap();
            assert_eq!(
                read_byte(fd).unwrap(),
                Some(3),
                "Ctrl-C is a byte, not a signal"
            );
            assert_eq!(read_byte(fd).unwrap(), Some(b'a'));
            assert_eq!(read_byte(fd).unwrap(), Some(0x1b));
        }
        assert_eq!(flags(fd), before, "restored on drop");
    }

    #[test]
    fn a_non_terminal_is_refused() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let f = std::fs::File::open("/dev/null").unwrap();
        assert!(RawGuard::new(f.as_raw_fd()).is_err());
        assert!(!is_tty(f.as_raw_fd()));
    }
}
