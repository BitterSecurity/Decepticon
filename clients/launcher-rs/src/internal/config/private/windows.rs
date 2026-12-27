//! Windows ignores Unix modes, so an access list keeps other users out.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::internal::platform::go::{Error, Result, errno_text};

/// Memory that Windows allocated for the caller to free.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a function that documents LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcessToken and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn last_error(prefix: &str) -> Error {
    let cause = errno_text(&io::Error::last_os_error());
    Error::new(format!("{prefix}: {cause}"))
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Copies a string that Windows allocated, and frees it.
///
/// # Safety
/// `text` must be a NUL-terminated string owned by the caller and made with
/// `LocalAlloc`.
unsafe fn take_string(text: *mut u16) -> String {
    let owned = Local(text.cast());
    // SAFETY: the caller promises a terminated string, which `owned` keeps.
    let copy = unsafe {
        let mut length = 0;
        while *text.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
    };
    drop(owned);
    copy
}

/// Allows the current user, the system and administrators, and drops the
/// permissions inherited from the directory.
pub fn protect_private_file(path: &Path) -> Result<()> {
    let user = current_user_sid().map_err(|err| err.wrap("read current user SID"))?;
    let sddl = format!("D:P(A;;FA;;;{user})(A;;FA;;;SY)(A;;FA;;;BA)");
    let sddl = wide(sddl.as_ref());
    let mut descriptor = null_mut();
    // SAFETY: `sddl` ends with NUL and `descriptor` receives an allocation.
    let built = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    };
    if built == 0 {
        return Err(last_error("build private file ACL"));
    }
    let descriptor = Local(descriptor);
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = null_mut();
    // SAFETY: the descriptor stays allocated until this function returns.
    let read =
        unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) };
    if read == 0 {
        return Err(last_error("read private file ACL"));
    }
    if present == 0 || dacl.is_null() {
        // A null list would grant everyone access.
        return Err(Error::new("read private file ACL: no access list"));
    }
    apply(path, dacl)
}

fn apply(path: &Path, dacl: *const ACL) -> Result<()> {
    let name = wide(path.as_os_str());
    // SAFETY: `name` ends with NUL and the caller keeps `dacl` alive.
    let status = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            dacl,
            null(),
        )
    };
    if status == 0 {
        return Ok(());
    }
    let cause = errno_text(&io::Error::from_raw_os_error(status.cast_signed()));
    Err(Error::new(format!("apply private file ACL: {cause}")))
}

fn current_user_sid() -> Result<String> {
    let mut handle = null_mut();
    // SAFETY: the pseudo-handle of the current process needs no closing.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(last_error("open process token"));
    }
    let token = Token(handle);
    // TOKEN_USER holds pointers, so the buffer is made of aligned words.
    const WORDS: usize = 32;
    let mut buffer = [0_u64; WORDS];
    let mut used = 0;
    // SAFETY: the buffer's real size is passed along.
    let read = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (WORDS * 8) as u32,
            &mut used,
        )
    };
    if read == 0 {
        return Err(last_error("read process token"));
    }
    let mut text = null_mut();
    // SAFETY: the buffer now starts with a TOKEN_USER whose SID lies in it, and
    // a successful conversion allocates `text`.
    unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(last_error("format user SID"));
        }
        Ok(take_string(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
    };

    fn sddl_of(path: &Path) -> String {
        let name = wide(path.as_os_str());
        let (mut descriptor, mut text) = (null_mut(), null_mut());
        // SAFETY: every pointer is valid for its call.
        unsafe {
            let status = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            );
            assert_eq!(status, 0);
            let descriptor = Local(descriptor);
            let converted = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                null_mut(),
            );
            assert_ne!(converted, 0);
            take_string(text)
        }
    }

    #[test]
    fn private_file_has_protected_acl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.env");
        std::fs::write(&path, "").unwrap();
        protect_private_file(&path).unwrap();
        let sddl = sddl_of(&path);
        assert!(sddl.contains("D:P"), "{sddl}");
        assert!(!sddl.contains(";;;WD)"), "{sddl}");
        assert!(!sddl.contains(";;;AU)"), "{sddl}");
    }
}
