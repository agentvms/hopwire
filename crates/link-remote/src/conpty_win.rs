// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The Windows half of `conpty.rs`: a pseudo console (ConPTY), the shell started on it, and a job object that ends everything the shell started.
//! Only Windows builds this file. Calls are plain system calls with fixed arguments; the shell's command line is written by
//! `wincmdline` from a program and arguments chosen in `conpty::choose_shell`, never from text the computer sent.
//!
//! Handles are kept as plain integers in small owner types (closed once, in `Drop`), so they can be shared between the threads that read,
//! write and wait. A pseudo console closes by `close` (or the last drop); closing it ends the output pipe, which is what ends `read`.

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetHandleInformation, ERROR_BROKEN_PIPE, HANDLE,
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
    STARTUPINFOEXW,
};

use crate::conpty::{choose_shell, Console, Host, Session, Spec};
use crate::wincmdline;

/// `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`.
const ATTR_PSEUDOCONSOLE: usize = 0x0002_0016;

/// An owned handle, as a number: closed exactly once, when dropped.
struct Owned(AtomicUsize);

impl Owned {
    fn new(h: HANDLE) -> Owned {
        Owned(AtomicUsize::new(h as usize))
    }
    fn raw(&self) -> HANDLE {
        self.0.load(Ordering::SeqCst) as HANDLE
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let h = self.0.swap(0, Ordering::SeqCst);
        if h != 0 && h != INVALID_HANDLE_VALUE as usize {
            // SAFETY: the handle is ours and this is its only close.
            unsafe {
                CloseHandle(h as HANDLE);
            }
        }
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn os_error() -> io::Error {
    io::Error::last_os_error()
}

fn pipe() -> io::Result<(Owned, Owned)> {
    let (mut r, mut w): (HANDLE, HANDLE) = (0 as HANDLE, 0 as HANDLE);
    // SAFETY: two out pointers, no security attributes (not inheritable), the default buffer.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) } == 0 {
        return Err(os_error());
    }
    Ok((Owned::new(r), Owned::new(w)))
}

/// The pseudo console and everything of one shell.
struct Pty {
    /// The pseudo console handle, 0 once it is closed.
    console: AtomicUsize,
    /// We write keys here.
    keys: Owned,
    /// We read output here.
    output: Owned,
    process: Owned,
    /// Ends every process the shell started when closed or terminated; 0 when it could not be made.
    job: Owned,
}

impl Pty {
    fn close_console(&self) {
        let c = self.console.swap(0, Ordering::SeqCst);
        if c != 0 {
            // SAFETY: the pseudo console is ours and this is its only close (the swap above). Older Windows blocks here until the
            // output is read, which is why the session layer closes on a thread of its own and keeps reading.
            unsafe {
                ClosePseudoConsole(c as HPCON);
            }
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.close_console();
    }
}

impl Session for Pty {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0u32;
        let want = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: a valid buffer of `want` bytes and a valid out pointer; a pipe handle read without overlapped I/O.
        let ok = unsafe {
            ReadFile(
                self.output.raw(),
                buf.as_mut_ptr().cast(),
                want,
                &mut n,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            return Ok(n as usize);
        }
        // SAFETY: reads the thread's last error.
        if unsafe { GetLastError() } == ERROR_BROKEN_PIPE {
            return Ok(0);
        }
        Err(os_error())
    }

    fn write(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let mut n = 0u32;
            let want = data.len().min(u32::MAX as usize) as u32;
            // SAFETY: a valid buffer of `want` bytes and a valid out pointer.
            let ok = unsafe {
                WriteFile(
                    self.keys.raw(),
                    data.as_ptr().cast(),
                    want,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(os_error());
            }
            data = &data[n as usize..];
        }
        Ok(())
    }

    fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        let c = self.console.load(Ordering::SeqCst);
        if c == 0 {
            return Err(io::Error::other("the terminal is closed"));
        }
        let size = COORD {
            X: cols.min(i16::MAX as u16) as i16,
            Y: rows.min(i16::MAX as u16) as i16,
        };
        // SAFETY: the pseudo console is open (it is only closed by `close_console`, and a resize racing a close gets an error back).
        let hr = unsafe { ResizePseudoConsole(c as HPCON, size) };
        if hr < 0 {
            return Err(io::Error::other(format!(
                "cannot resize the terminal (0x{:08x})",
                hr as u32
            )));
        }
        Ok(())
    }

    fn wait(&self, wait: Duration) -> io::Result<Option<u32>> {
        let ms = wait.as_millis().min(u32::MAX as u128 - 1) as u32;
        // SAFETY: waits on a process handle we own.
        match unsafe { WaitForSingleObject(self.process.raw(), ms) } {
            WAIT_OBJECT_0 => {
                let mut code = 0u32;
                // SAFETY: a process handle we own and a valid out pointer.
                if unsafe { GetExitCodeProcess(self.process.raw(), &mut code) } == 0 {
                    return Err(os_error());
                }
                Ok(Some(code))
            }
            WAIT_TIMEOUT => Ok(None),
            _ => Err(os_error()),
        }
    }

    fn kill(&self) {
        // SAFETY: handles we own; the job ends every process of the shell, the process handle covers a shell outside the job.
        unsafe {
            if self.job.raw() as usize != 0 {
                TerminateJobObject(self.job.raw(), 1);
            }
            TerminateProcess(self.process.raw(), 1);
        }
    }

    fn close(&self) {
        self.close_console();
    }
}

/// The real system: PowerShell and cmd from the Windows system folder, a shell on a pseudo console.
pub struct System;

struct RealHost;

impl Host for RealHost {
    fn system_dir(&self) -> PathBuf {
        let mut buf = vec![0u16; 260];
        loop {
            // SAFETY: a buffer of `buf.len()` units; the call says how many it wrote, or how many it needs.
            let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if n == 0 {
                return PathBuf::from(r"C:\Windows\System32");
            }
            if n < buf.len() {
                buf.truncate(n);
                return PathBuf::from(std::ffi::OsString::from(String::from_utf16_lossy(&buf)));
            }
            buf.resize(n + 1, 0);
        }
    }

    fn is_file(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

impl Console for System {
    fn choose(&self, asked: &str) -> Result<(PathBuf, Vec<String>), String> {
        choose_shell(asked, &RealHost)
    }

    fn home(&self) -> Option<PathBuf> {
        let p = PathBuf::from(std::env::var_os("USERPROFILE")?);
        p.is_dir().then_some(p)
    }

    fn start(&self, spec: &Spec) -> io::Result<Arc<dyn Session>> {
        let mut argv = vec![spec.program.to_string_lossy().into_owned()];
        argv.extend(spec.args.iter().cloned());
        let line = wincmdline::command_line(&argv).map_err(|e| io::Error::other(e.to_string()))?;
        let mut line = wide(OsStr::new(&line));
        let app = wide(spec.program.as_os_str());
        let cwd = spec.cwd.as_ref().map(|c| wide(c.as_os_str()));

        let (in_read, keys) = pipe()?;
        let (output, out_write) = pipe()?;
        // The two ends the pseudo console takes are marked inheritable: the system hands them to the console host it starts, and some
        // systems (Wine) only pass on handles marked this way. The shell itself is started without inheriting any handle.
        for h in [&in_read, &out_write] {
            // SAFETY: a handle we own.
            if unsafe { SetHandleInformation(h.raw(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                == 0
            {
                return Err(os_error());
            }
        }
        let size = COORD {
            X: spec.cols.min(i16::MAX as u16) as i16,
            Y: spec.rows.min(i16::MAX as u16) as i16,
        };
        let mut console: HPCON = 0 as HPCON;
        // SAFETY: two pipe ends we own and an out pointer; the pseudo console keeps its own copies of the two ends.
        let hr =
            unsafe { CreatePseudoConsole(size, in_read.raw(), out_write.raw(), 0, &mut console) };
        if hr < 0 {
            return Err(io::Error::other(format!(
                "cannot open a terminal (0x{:08x})",
                hr as u32
            )));
        }
        let pty_console = AtomicUsize::new(console as usize);
        // from here the pseudo console closes with `pty` (or the guard below on an early return)
        struct Guard<'a>(&'a AtomicUsize);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                let c = self.0.swap(0, Ordering::SeqCst);
                if c != 0 {
                    // SAFETY: closes the pseudo console made above, once.
                    unsafe { ClosePseudoConsole(c as HPCON) };
                }
            }
        }
        let guard = Guard(&pty_console);
        drop(in_read);
        drop(out_write);

        // the job first, so the shell is in it before it runs a single instruction
        // SAFETY: a new unnamed job, then its kill-on-close limit set from a zeroed structure of the right size.
        let job = unsafe {
            let j = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !j.is_null() {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    j,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast::<c_void>(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
            }
            Owned::new(j)
        };

        // the attribute list that attaches the pseudo console to the new process
        let mut bytes = 0usize;
        // SAFETY: the documented size query (a null list; it fails and fills `bytes`).
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut bytes) };
        let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>()).max(1)];
        let list = storage.as_mut_ptr().cast::<c_void>();
        // SAFETY: `list` points at `bytes` writable, pointer-aligned bytes; one attribute, set to the pseudo console handle by value.
        unsafe {
            if InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) == 0 {
                return Err(os_error());
            }
            if UpdateProcThreadAttribute(
                list,
                0,
                ATTR_PSEUDOCONSOLE,
                console as *const c_void,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            ) == 0
            {
                let e = os_error();
                DeleteProcThreadAttributeList(list);
                return Err(e);
            }
        }
        // SAFETY: a zeroed structure is a valid starting point for these plain fields.
        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = list;
        // SAFETY: a zeroed structure the call fills in.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `app` and `line` are NUL-terminated and live through the call (`line` writable, as the call may edit it); no handle is
        // inherited; the environment is the service's own; the shell starts suspended so it joins the job before it runs.
        let made = unsafe {
            CreateProcessW(
                app.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
                std::ptr::null(),
                cwd.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                std::ptr::from_ref(&si.StartupInfo),
                &mut pi,
            )
        };
        let failed = (made == 0).then(os_error);
        // SAFETY: the list was initialised above and is deleted once.
        unsafe { DeleteProcThreadAttributeList(list) };
        if let Some(e) = failed {
            return Err(e);
        }
        let process = Owned::new(pi.hProcess);
        let thread = Owned::new(pi.hThread);
        // SAFETY: handles we own. A shell that cannot join the job still runs (and is ended through its own handle).
        unsafe {
            if job.raw() as usize != 0 {
                AssignProcessToJobObject(job.raw(), process.raw());
            }
            if ResumeThread(thread.raw()) == u32::MAX {
                let e = os_error();
                TerminateProcess(process.raw(), 1);
                return Err(e);
            }
        }
        drop(thread);
        std::mem::forget(guard); // the console now belongs to the session
        Ok(Arc::new(Pty {
            console: pty_console,
            keys,
            output,
            process,
            job,
        }))
    }
}
