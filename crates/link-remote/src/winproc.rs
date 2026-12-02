// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A job object for a command the machine runs on Windows: everything the command starts is in it, and ending the job ends them all.
//! (The Unix side puts the command in its own process group and signals the group.) Only Windows builds this file.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::RawHandle;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

/// A job that ends its processes when it is terminated or closed. `new` fails when the job cannot be made or set up, and the caller then
/// does not start the command (see `contain`).
pub struct Job(AtomicUsize);

impl Job {
    pub fn new() -> io::Result<Job> {
        // SAFETY: a new unnamed job, then its kill-on-close limit set from a zeroed structure of the right size.
        unsafe {
            let j = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if j.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                j,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast::<c_void>(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                let e = io::Error::last_os_error();
                CloseHandle(j);
                return Err(e);
            }
            Ok(Job(AtomicUsize::new(j as usize)))
        }
    }

    /// Put a process in the job. The process must not have run yet (it is created suspended): a process that has already started something
    /// has not taken its children with it.
    pub fn assign(&self, process: RawHandle) -> io::Result<()> {
        let j = self.0.load(Ordering::SeqCst);
        if j == 0 {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        // SAFETY: the job and the process handle are valid for the call.
        if unsafe { AssignProcessToJobObject(j as HANDLE, process as HANDLE) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// End every process in the job.
    pub fn kill(&self) {
        let j = self.0.load(Ordering::SeqCst);
        if j != 0 {
            // SAFETY: the job handle is open until `drop`.
            unsafe { TerminateJobObject(j as HANDLE, 1) };
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let j = self.0.swap(0, Ordering::SeqCst);
        if j != 0 {
            // SAFETY: the job handle is ours and this is its only close; closing it ends what is left in it.
            unsafe { CloseHandle(j as HANDLE) };
        }
    }
}

/// Let a process that was created suspended run: resume its threads (a suspended process has the one it was created with). A command started
/// through `std` gives no handle to that thread, so it is found by the process id.
pub fn resume_process(pid: u32) -> io::Result<()> {
    // SAFETY: a snapshot handle closed below; the entry structure is zeroed and sized as the call requires.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut resumed = false;
        let mut more = Thread32First(snap, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let t = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !t.is_null() {
                    resumed |= ResumeThread(t) != u32::MAX;
                    CloseHandle(t);
                }
            }
            more = Thread32Next(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
        if resumed {
            Ok(())
        } else {
            Err(io::Error::other(
                "the command's first thread could not be resumed",
            ))
        }
    }
}
