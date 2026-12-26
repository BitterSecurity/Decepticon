"""Protect an open staging file before any private bytes are written."""

from __future__ import annotations

import os


def protect_file(fd: int) -> None:
    """Restrict a file to its user (plus Windows SYSTEM/administrators).

    Match the launcher's protected Windows DACL convention; chmod alone
    does not restrict Windows readers. Operate on the open file, not a
    pathname that could have been replaced before protection.
    """
    if os.name == "nt":
        _protect_windows_file(fd)
    else:
        os.fchmod(fd, 0o600)


def _protect_windows_file(fd: int) -> None:
    import ctypes
    import ctypes.wintypes as wintypes
    import msvcrt

    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    pointer = wintypes.LPVOID
    handle = wintypes.HANDLE
    dword = wintypes.DWORD
    bool_type = wintypes.BOOL

    kernel32.GetCurrentProcess.argtypes = []
    kernel32.GetCurrentProcess.restype = handle
    kernel32.CloseHandle.argtypes = [handle]
    kernel32.CloseHandle.restype = bool_type
    kernel32.LocalFree.argtypes = [pointer]
    kernel32.LocalFree.restype = pointer
    kernel32.ReOpenFile.argtypes = [handle, dword, dword, dword]
    kernel32.ReOpenFile.restype = handle
    advapi32.OpenProcessToken.argtypes = [handle, dword, ctypes.POINTER(handle)]
    advapi32.OpenProcessToken.restype = bool_type
    advapi32.GetTokenInformation.argtypes = [
        handle,
        ctypes.c_int,
        pointer,
        dword,
        ctypes.POINTER(dword),
    ]
    advapi32.GetTokenInformation.restype = bool_type
    advapi32.ConvertSidToStringSidW.argtypes = [pointer, ctypes.POINTER(wintypes.LPWSTR)]
    advapi32.ConvertSidToStringSidW.restype = bool_type
    advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW.argtypes = [
        wintypes.LPCWSTR,
        dword,
        ctypes.POINTER(pointer),
        ctypes.POINTER(dword),
    ]
    advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW.restype = bool_type
    advapi32.GetSecurityDescriptorDacl.argtypes = [
        pointer,
        ctypes.POINTER(bool_type),
        ctypes.POINTER(pointer),
        ctypes.POINTER(bool_type),
    ]
    advapi32.GetSecurityDescriptorDacl.restype = bool_type
    advapi32.SetSecurityInfo.argtypes = [
        handle,
        ctypes.c_int,
        dword,
        pointer,
        pointer,
        pointer,
        pointer,
    ]
    advapi32.SetSecurityInfo.restype = dword

    token = handle()
    if not advapi32.OpenProcessToken(kernel32.GetCurrentProcess(), 0x0008, ctypes.byref(token)):
        raise ctypes.WinError()
    sid_text = wintypes.LPWSTR()
    try:
        size = dword()
        # TokenUser is variable-sized; the initial query obtains its size.
        advapi32.GetTokenInformation(token, 1, None, 0, ctypes.byref(size))
        if ctypes.get_last_error() != 122:  # ERROR_INSUFFICIENT_BUFFER
            raise ctypes.WinError()
        user = ctypes.create_string_buffer(size.value)
        if not advapi32.GetTokenInformation(token, 1, user, size, ctypes.byref(size)):
            raise ctypes.WinError()
        # TOKEN_USER begins with SID_AND_ATTRIBUTES, whose first field is PSID.
        sid = ctypes.cast(user, ctypes.POINTER(pointer))[0]
        if not advapi32.ConvertSidToStringSidW(sid, ctypes.byref(sid_text)):
            raise ctypes.WinError()
        sddl = f"D:P(A;;FA;;;{sid_text.value})(A;;FA;;;SY)(A;;FA;;;BA)"
    finally:
        if sid_text:
            kernel32.LocalFree(ctypes.cast(sid_text, pointer))
        kernel32.CloseHandle(token)

    descriptor = pointer()
    if not advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl, 1, ctypes.byref(descriptor), None
    ):
        raise ctypes.WinError()
    try:
        present = bool_type()
        defaulted = bool_type()
        dacl = pointer()
        if not advapi32.GetSecurityDescriptorDacl(
            descriptor, ctypes.byref(present), ctypes.byref(dacl), ctypes.byref(defaulted)
        ):
            raise ctypes.WinError()
        if not present.value or not dacl.value:
            raise OSError("Private file security descriptor has no restrictive DACL")
        # NamedTemporaryFile's CRT handle need not have WRITE_DAC. Reopen
        # that same object with READ_CONTROL | WRITE_DAC, sharing deletion
        # so Windows temporary-file cleanup and hard linking still work.
        private_handle = kernel32.ReOpenFile(msvcrt.get_osfhandle(fd), 0x60000, 0x7, 0)
        if private_handle == ctypes.c_void_p(-1).value:
            raise ctypes.WinError()
        try:
            # SE_FILE_OBJECT; DACL_SECURITY_INFORMATION |
            # PROTECTED_DACL_SECURITY_INFORMATION removes inherited grants.
            error = advapi32.SetSecurityInfo(private_handle, 1, 0x80000004, None, None, dacl, None)
            if error:
                raise ctypes.WinError(error)
        finally:
            kernel32.CloseHandle(private_handle)
    finally:
        kernel32.LocalFree(descriptor)
