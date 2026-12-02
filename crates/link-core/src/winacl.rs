// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The Windows half of key-file protection: make a file with an access list that names only the person, and read a file's access list back for the
//! check in `acl.rs`. Only compiled on Windows. Every call here is checked; nothing is guessed when one fails.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_ALWAYS, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, WRITE_DAC,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::acl::{self, Ace, Dacl, FileSecurity, KeyFileSecurity};

/// What the system hands out with `LocalFree`: freed when dropped.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a call documented to need `LocalFree`, and is freed once.
            unsafe { LocalFree(self.0) };
        }
    }
}

fn wide(p: &Path) -> io::Result<Vec<u16>> {
    let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
    if w.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a path cannot hold a zero",
        ));
    }
    w.push(0);
    Ok(w)
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_pwstr(p: *const u16) -> String {
    // SAFETY: the system gives a zero-ended string; it is read up to the zero.
    unsafe {
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

fn sid_text(sid: *mut c_void) -> io::Result<String> {
    let mut s: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` is a SID the system gave; the text it makes is freed with `LocalFree`.
    if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _free = Local(s.cast());
    Ok(from_pwstr(s))
}

/// The SID of the user this process runs as.
pub fn current_user_sid() -> io::Result<String> {
    // SAFETY: the process's own token, opened for reading, closed below.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut need = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut need);
            if need == 0 {
                return Err(io::Error::last_os_error());
            }
            // aligned for the structure the system writes
            let mut buf = vec![0u64; (need as usize).div_ceil(8)];
            if GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), need, &mut need) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
            sid_text(user.User.Sid)
        })();
        CloseHandle(token);
        result
    }
}

/// The system, for `acl::verify`.
pub struct System;

impl KeyFileSecurity for System {
    fn current_user(&self) -> io::Result<String> {
        current_user_sid()
    }

    fn inspect(&self, path: &Path) -> io::Result<FileSecurity> {
        let name = wide(path)?;
        let mut owner: *mut c_void = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid out pointers; the descriptor it returns is freed by `Local` below.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let _sd = Local(sd);
        if owner.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the file has no owner",
            ));
        }
        let owner = sid_text(owner)?;
        if dacl.is_null() {
            return Ok(FileSecurity { owner, dacl: None });
        }
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: `sd` is the descriptor the call above returned.
        if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        const SE_DACL_PROTECTED: u16 = 0x1000;
        let mut info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: `dacl` is a list inside `sd`; `info` is the size the call asks for.
        if unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut aces = Vec::new();
        for i in 0..info.AceCount {
            let mut p: *mut c_void = std::ptr::null_mut();
            // SAFETY: `i` is below the count the list gave.
            if unsafe { GetAce(dacl, i, &mut p) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every entry starts with its header.
            let header = unsafe { &*(p.cast::<ACE_HEADER>()) };
            const ACCESS_ALLOWED: u8 = 0;
            const ACCESS_DENIED: u8 = 1;
            const INHERIT_ONLY: u8 = 0x08;
            const INHERITED: u8 = 0x10;
            let allow = match header.AceType {
                ACCESS_ALLOWED => true,
                ACCESS_DENIED => false,
                // any other kind of entry (audit, object, callback, ...): not understood, so not trusted: counted as letting an unknown
                // account in
                _ => {
                    aces.push(Ace {
                        sid: "S-1-0-0".into(),
                        allow: true,
                        inherited: header.AceFlags & INHERITED != 0,
                        inherit_only: header.AceFlags & INHERIT_ONLY != 0,
                    });
                    continue;
                }
            };
            // allow and deny entries share a layout: header, mask, then the SID
            // SAFETY: the type says the entry is this shape; the SID starts where `SidStart` is.
            let sid = unsafe {
                let ace = &*(p.cast::<ACCESS_ALLOWED_ACE>());
                (&ace.SidStart as *const u32).cast_mut().cast::<c_void>()
            };
            aces.push(Ace {
                sid: sid_text(sid)?,
                allow,
                inherited: header.AceFlags & INHERITED != 0,
                inherit_only: header.AceFlags & INHERIT_ONLY != 0,
            });
        }
        Ok(FileSecurity {
            owner,
            dacl: Some(Dacl {
                protected: control & SE_DACL_PROTECTED != 0,
                aces,
            }),
        })
    }
}

/// Create the file with the owner-only access list already on it, so no byte of a key is ever written to a file anyone else could open.
/// `create_new`: fail if it exists. Otherwise an existing file is emptied, and gets the same list before anything is written.
pub fn create_private(path: &Path, create_new: bool) -> io::Result<File> {
    let sddl = acl::owner_only_sddl(&current_user_sid()?)?;
    let sddl_w = wide_str(&sddl);
    let mut sd: *mut c_void = std::ptr::null_mut();
    // SAFETY: a zero-ended string of our own making; the descriptor is freed by `Local`.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let _sd = Local(sd);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let name = wide(path)?;
    // SAFETY: valid path and attributes for the length of the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE | WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attrs,
            if create_new {
                CREATE_NEW
            } else {
                CREATE_ALWAYS
            },
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a handle we just opened and own; the file takes it over and closes it.
    let file = unsafe { File::from_raw_handle(handle) };
    if !create_new {
        // a file that was there keeps its old list when it is opened, so put ours on before writing
        let mut present = 0i32;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut defaulted = 0i32;
        // SAFETY: `sd` is the descriptor made above; the list stays inside it.
        if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) } == 0
            || present == 0
            || dacl.is_null()
        {
            return Err(io::Error::other("no access list could be made"));
        }
        use std::os::windows::io::AsRawHandle;
        // SAFETY: our own open handle, opened with the right to change the list.
        let rc = unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
    }
    Ok(file)
}
