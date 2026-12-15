use std::{
    ffi::c_void,
    fs::File,
    io,
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path},
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE, LocalFree,
    },
    Security::{
        ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo,
        },
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
        GetTokenInformation, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
        SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

use super::{Result, WorkStoreError};

pub(super) const READ_ACCESS: u32 = FILE_READ_ATTRIBUTES | READ_CONTROL;

pub(super) fn open_handle(
    path: &Path,
    directory: bool,
    access: u32,
    share_delete: bool,
) -> Result<File> {
    let wide = wide_path(path);
    let share =
        FILE_SHARE_READ | FILE_SHARE_WRITE | if share_delete { FILE_SHARE_DELETE } else { 0 };
    let flags = FILE_FLAG_OPEN_REPARSE_POINT
        | if directory {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
    // SAFETY: wide is NUL-terminated and the returned handle is owned by File.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            share,
            null(),
            OPEN_EXISTING,
            flags,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(WorkStoreError::Io(io::Error::last_os_error()));
    }
    // SAFETY: CreateFileW returned a unique valid handle.
    let file = unsafe { File::from_raw_handle(handle) };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    // SAFETY: info is a valid output buffer for the owned handle.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
    {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    Ok(file)
}

pub(super) fn open_chain(path: &Path) -> Result<Vec<File>> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    let mut components = path
        .ancestors()
        .filter(|parent| parent.is_absolute())
        .collect::<Vec<_>>();
    components.reverse();
    let mut held = Vec::with_capacity(components.len());
    for component in components {
        held.push(open_handle(component, true, READ_ACCESS, false)?);
    }
    Ok(held)
}

pub(super) fn identity(file: &File) -> Result<(u64, [u8; 16])> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the output buffer is initialized and its byte count is exact.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            &mut info as *mut _ as *mut c_void,
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

pub(super) fn same_chain(held: &[File], path: &Path) -> Result<()> {
    let fresh = open_chain(path)?;
    if held.len() != fresh.len() {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    for (old, new) in held.iter().zip(fresh.iter()) {
        if identity(old)? != identity(new)? {
            return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn ensure_directory(path: &Path) -> Result<()> {
    ensure_directory_held(path).map(|_| ())
}

pub(super) fn ensure_directory_held(path: &Path) -> Result<Vec<File>> {
    let parent = path
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let mut held = open_chain(parent)?;
    let descriptor = private_descriptor()?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let wide = wide_path(path);
    // SAFETY: the parent is held against replacement; pointers remain valid for the call.
    let created = unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) };
    if created == 0 && unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Err(io::Error::last_os_error().into());
    }
    protect_path(path, true)?;
    held.push(open_handle(path, true, READ_ACCESS, false)?);
    Ok(held)
}

pub(super) fn protect_path(path: &Path, directory: bool) -> Result<()> {
    let _parent = open_chain(
        path.parent()
            .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?,
    )?;
    let file = open_handle(path, directory, READ_ACCESS | WRITE_DAC, false)?;
    let descriptor = private_descriptor()?;
    let desired = descriptor.dacl()?;
    verify_owner(&file, path)?;
    // SAFETY: desired points inside a live private security descriptor.
    let code = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            desired,
            null(),
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    verify_private_acl(&file, path, &descriptor)
}

pub(super) fn verify_private_path(path: &Path, directory: bool) -> Result<File> {
    let file = open_handle(
        path,
        directory,
        READ_ACCESS | if directory { 0 } else { FILE_READ_DATA },
        false,
    )?;
    let descriptor = private_descriptor()?;
    verify_private_acl(&file, path, &descriptor)?;
    Ok(file)
}

fn verify_owner(file: &File, path: &Path) -> Result<()> {
    let current = user_sid()?;
    let mut owner: PSID = null_mut();
    let mut allocated = null_mut();
    // SAFETY: output pointers are valid and allocated is released below.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut allocated,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    let allocated = LocalSecurityDescriptor(allocated);
    if owner.is_null() || sid_string(owner)? != current {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    drop(allocated);
    Ok(())
}

fn verify_private_acl(file: &File, path: &Path, desired: &LocalSecurityDescriptor) -> Result<()> {
    verify_owner(file, path)?;
    let mut actual_acl: *mut ACL = null_mut();
    let mut allocated = null_mut();
    // SAFETY: output pointers are valid and allocated is released below.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut actual_acl,
            null_mut(),
            &mut allocated,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    let allocated = LocalSecurityDescriptor(allocated);
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: allocated points to the security descriptor returned by GetSecurityInfo.
    if actual_acl.is_null()
        || unsafe { GetSecurityDescriptorControl(allocated.0, &mut control, &mut revision) } == 0
        || control & SE_DACL_PROTECTED == 0
    {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    let expected_acl = desired.dacl()?;
    // SAFETY: both ACLs belong to live security descriptors and AclSize bounds their bytes.
    let actual = unsafe {
        std::slice::from_raw_parts(actual_acl as *const u8, (*actual_acl).AclSize as usize)
    };
    let expected = unsafe {
        std::slice::from_raw_parts(expected_acl as *const u8, (*expected_acl).AclSize as usize)
    };
    if actual != expected {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    Ok(())
}

struct LocalSecurityDescriptor(*mut c_void);

impl Drop for LocalSecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: LocalFree owns buffers returned by Advapi32 security functions.
            unsafe { LocalFree(self.0) };
        }
    }
}

impl LocalSecurityDescriptor {
    fn dacl(&self) -> Result<*mut ACL> {
        let mut present = 0;
        let mut dacl = null_mut();
        let mut defaulted = 0;
        // SAFETY: self points to a live security descriptor.
        if unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) }
            == 0
            || present == 0
            || dacl.is_null()
        {
            return Err(WorkStoreError::InvalidStoredState(
                "private DACL unavailable".into(),
            ));
        }
        Ok(dacl)
    }
}

fn private_descriptor() -> Result<LocalSecurityDescriptor> {
    let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{})", user_sid()?);
    let wide = sddl.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut pointer = null_mut();
    // SAFETY: the string is terminated and pointer receives an allocated descriptor.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            1,
            &mut pointer,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(LocalSecurityDescriptor(pointer))
}

fn user_sid() -> Result<String> {
    let mut handle = null_mut();
    // SAFETY: the current process pseudo-handle is valid and output is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut length = 0u32;
    // SAFETY: first call obtains the buffer length.
    unsafe { GetTokenInformation(handle, TokenUser, null_mut(), 0, &mut length) };
    if length < size_of::<TOKEN_USER>() as u32 || length > 4096 {
        unsafe { CloseHandle(handle) };
        return Err(WorkStoreError::InvalidStoredState(
            "invalid token user length".into(),
        ));
    }
    let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    // SAFETY: aligned buffer is large enough for TOKEN_USER and the SID it references.
    let ok = unsafe {
        GetTokenInformation(
            handle,
            TokenUser,
            buffer.as_mut_ptr() as *mut c_void,
            length,
            &mut length,
        )
    };
    let error = io::Error::last_os_error();
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return Err(error.into());
    }
    let token = buffer.as_ptr() as *const TOKEN_USER;
    // SAFETY: GetTokenInformation populated the aligned TOKEN_USER buffer.
    sid_string(unsafe { (*token).User.Sid })
}

fn sid_string(sid: PSID) -> Result<String> {
    let mut pointer = null_mut();
    // SAFETY: SID comes from a live token or GetSecurityInfo descriptor.
    if unsafe { ConvertSidToStringSidW(sid, &mut pointer) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut length = 0usize;
    // SAFETY: ConvertSidToStringSidW produces a terminated wide string.
    while length < 256 && unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    let result = if length < 256 {
        // SAFETY: the string has length measured above.
        String::from_utf16(unsafe { std::slice::from_raw_parts(pointer, length) })
            .map_err(|_| WorkStoreError::InvalidStoredState("invalid user SID".into()))
    } else {
        Err(WorkStoreError::InvalidStoredState(
            "user SID is too long".into(),
        ))
    };
    // SAFETY: pointer was allocated by ConvertSidToStringSidW.
    unsafe { LocalFree(pointer as *mut c_void) };
    result
}

pub(super) fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
