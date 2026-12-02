// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A job object for a command the machine runs on Windows: everything the command starts is in it, and ending the job ends them all.
//! (The Unix side puts the command in its own process group and signals the group.) Only Windows builds this file.

use std::ffi::c_void;
use std::os::windows::io::RawHandle;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

/// A job that ends its processes when it is terminated or closed. When none could be made, everything here does nothing and the
/// caller ends the command through its own handle.
pub struct Job(AtomicUsize);

impl Job {
    pub fn new() -> Job {
        // SAFETY: a new unnamed job, then its kill-on-close limit set from a zeroed structure of the right size.
        let h = unsafe {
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
            j
        };
        Job(AtomicUsize::new(h as usize))
    }

    /// Put a process in the job. (A process that has already started something has not taken its children with it; the window is the
    /// time between the system starting the command and this call.)
    pub fn assign(&self, process: RawHandle) {
        let j = self.0.load(Ordering::SeqCst);
        if j != 0 {
            // SAFETY: the job and the process handle are valid for the call.
            unsafe { AssignProcessToJobObject(j as HANDLE, process as HANDLE) };
        }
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
