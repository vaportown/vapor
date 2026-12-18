// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

// Adapted from vapor-trail 0.6.14 (src/windows/security.rs and src/windows.rs).
/*
MIT License

Copyright (c) 2026 XTE Industries LLC

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

//! Set the owner's permissions at creation. Never replace a pre-existing ACL.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::{MaybeUninit, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Choose a private folder created by Vapor",
    )
}

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: The Windows security APIs below return allocations for LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut handle = null_mut();
    // SAFETY: Private callers retain the process for this call. Query access only.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken returned an owned, non-null handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn user<T>(use_sid: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    // SAFETY: GetCurrentProcess yields a pseudo-handle valid in this process.
    token_user(&process_token(unsafe { GetCurrentProcess() })?, use_sid)
}

fn login(token: &OwnedHandle) -> io::Result<u64> {
    let mut info = TOKEN_STATISTICS::default();
    let mut size = 0;
    // SAFETY: The output structure and length are dedicated, live parameters.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenStatistics,
            (&raw mut info).cast(),
            size_of::<TOKEN_STATISTICS>() as u32,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let id = info.AuthenticationId;
    Ok(((id.HighPart as u64) << 32) | u64::from(id.LowPart))
}

/// Require both the account and the Windows logon session to match.
pub(crate) fn same_login(peer: &OwnedHandle) -> io::Result<bool> {
    // SAFETY: The current process pseudo-handle remains valid throughout.
    let ours = process_token(unsafe { GetCurrentProcess() })?;
    let theirs = process_token(peer.as_raw_handle())?;
    if login(&ours)? != login(&theirs)? {
        return Ok(false);
    }
    token_user(&ours, |a| {
        token_user(&theirs, |b| {
            // SAFETY: Both SIDs come from successful TokenUser calls and both
            // token buffers remain live until these callbacks return.
            Ok(unsafe { EqualSid(a, b) } != 0)
        })
    })
}

/// The SID points into the buffer, so keep both on this stack for the callback.
fn token_user<T>(
    token: &OwnedHandle,
    use_sid: impl FnOnce(PSID) -> io::Result<T>,
) -> io::Result<T> {
    let mut bytes = [0usize; 64];
    let mut returned = 0;
    // SAFETY: The buffer is pointer-aligned and larger than TOKEN_USER plus the
    // maximum SID. TokenUser initializes the structure and its embedded SID.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            bytes.as_mut_ptr().cast(),
            size_of_val(&bytes) as u32,
            &mut returned,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = (*bytes.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        use_sid(sid)
    }
}

/// The owner Windows records on a file that this process creates without a
/// descriptor. An elevated session records the Administrators group.
fn default_owner<T>(use_sid: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    // SAFETY: GetCurrentProcess yields a pseudo-handle valid in this process.
    let token = process_token(unsafe { GetCurrentProcess() })?;
    let mut bytes = [0usize; 64];
    let mut returned = 0;
    // SAFETY: The buffer is pointer-aligned and larger than TOKEN_OWNER plus the
    // maximum SID. TokenOwner initializes the structure and the SID it points to.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenOwner,
            bytes.as_mut_ptr().cast(),
            size_of_val(&bytes) as u32,
            &mut returned,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        use_sid((*bytes.as_ptr().cast::<TOKEN_OWNER>()).Owner)
    }
}

fn descriptor() -> io::Result<Local> {
    user(|sid| {
        let mut text = null_mut();
        // SAFETY: sid remains valid for this callback. The result is a terminated
        // UTF-16 SID which is owned until the local allocation is released.
        let owner = unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _allocated = Local(text.cast());
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            String::from_utf16(std::slice::from_raw_parts(text, len)).map_err(|_| denied())?
        };
        // Protected DACL, one full-control entry. SQLite creates files in this
        // directory, so the entry must apply to both files and subdirectories.
        let rule = format!("O:{owner}D:P(A;OICI;FA;;;{owner})\0")
            .encode_utf16()
            .collect::<Vec<_>>();
        let mut result = null_mut();
        // SAFETY: The rule has a trailing NUL and the API allocates the descriptor.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rule.as_ptr(),
                SDDL_REVISION_1,
                &mut result,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Local(result))
    })
}

fn attributes(desc: &Local) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: desc.0,
        bInheritHandle: 0,
    }
}

#[cfg(feature = "local-reply")]
pub(crate) fn reply_pipe(
    name: &str,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let descriptor = descriptor()?;
    let mut security = attributes(&descriptor);
    // SAFETY: Both the SECURITY_ATTRIBUTES and its non-inheritable, owner-only
    // descriptor live through CreateNamedPipeW. The call retains neither pointer.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .in_buffer_size(512)
            .out_buffer_size(512)
            .create_with_security_attributes_raw(name, (&raw mut security).cast())
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub(super) fn create_directory(path: &Path) -> io::Result<()> {
    let desc = descriptor()?;
    // SAFETY: Both the validated local path and descriptor live through creation.
    if unsafe { CreateDirectoryW(wide(path).as_ptr(), &attributes(&desc)) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn create_file(path: &Path, access: u32) -> io::Result<File> {
    let desc = descriptor()?;
    // SAFETY: All arguments live through the call. CREATE_NEW cannot open an existing entry.
    // Without the reparse flag it would create the target of a dangling link at this name.
    let raw = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attributes(&desc),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The newly created file handle is transferred exactly once.
    Ok(unsafe { File::from_raw_handle(raw) })
}

pub(super) fn private(file: &File, directory: bool) -> io::Result<()> {
    user(|sid| {
        let mut owner = MaybeUninit::uninit();
        let mut dacl = MaybeUninit::uninit();
        let mut descriptor = MaybeUninit::uninit();
        // SAFETY: GetSecurityInfo initializes the descriptor and interior owner
        // and ACL pointers. They remain live until the single LocalFree below.
        let error = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                owner.as_mut_ptr(),
                null_mut(),
                dacl.as_mut_ptr(),
                null_mut(),
                descriptor.as_mut_ptr(),
            )
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        // SAFETY: GetSecurityInfo succeeded with both requested fields. The
        // owner and ACL refer to this descriptor until Local releases it.
        unsafe {
            let descriptor = Local(descriptor.assume_init());
            let owner = owner.assume_init();
            let dacl = dacl.assume_init();
            let mut size = ACL_SIZE_INFORMATION::default();
            if descriptor.0.is_null()
                || IsValidSecurityDescriptor(descriptor.0) == 0
                || owner.is_null()
                || IsValidSid(owner) == 0
            {
                return Err(denied());
            }
            // SQLite creates its journals without a descriptor. In an elevated
            // session Windows records the session's default owner on them. Accept
            // that owner only beside the entry inherited from the private folder.
            let created_here = EqualSid(owner, sid) != 0;
            if !created_here
                && (directory || !default_owner(|group| Ok(EqualSid(owner, group) != 0))?)
            {
                return Err(denied());
            }
            if dacl.is_null()
                || IsValidAcl(dacl) == 0
                || GetAclInformation(
                    dacl,
                    (&raw mut size).cast(),
                    size_of_val(&size) as u32,
                    AclSizeInformation,
                ) == 0
                || size.AceCount != 1
            {
                return Err(denied());
            }
            let mut entry = MaybeUninit::uninit();
            if GetAce(dacl, 0, entry.as_mut_ptr()) == 0 {
                return Err(denied());
            }
            // GetAce returned an entry in the validated ACL. Inspect only
            // its header until the type and complete variable-length SID fit.
            let raw = entry.assume_init();
            let sid_bytes = GetLengthSid(sid) as usize;
            let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            if raw.is_null()
                || raw != dacl.cast::<c_void>().byte_add(size_of::<ACL>())
                || size.AclBytesInUse as usize != size_of::<ACL>() + sid_offset + sid_bytes
            {
                return Err(denied());
            }
            let header = raw.cast::<ACE_HEADER>().read_unaligned();
            if u32::from(header.AceType)
                != windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE
                || usize::from(header.AceSize) != sid_offset + sid_bytes
            {
                return Err(denied());
            }
            let ace = raw.cast::<ACCESS_ALLOWED_ACE>().read_unaligned();
            let flags = u32::from(header.AceFlags);
            let inheritable = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
            // IsValidAcl does not validate the embedded SID. Compare exactly
            // the bytes of our known token SID, bounded by both lengths above.
            let allowed = std::slice::from_raw_parts(raw.cast::<u8>().add(sid_offset), sid_bytes);
            let token = std::slice::from_raw_parts(sid.cast::<u8>(), sid_bytes);
            if allowed != token
                || ace.Mask != FILE_ALL_ACCESS
                || flags & !(inheritable | INHERITED_ACE) != 0
                || (directory && flags & inheritable != inheritable)
                || (!created_here && flags & INHERITED_ACE == 0)
            {
                return Err(denied());
            }
        }
        Ok(())
    })
}
