//! Windows has no service manager here, so the launcher always spawns the
//! daemon. There is no SIGTERM: stopping it is a hard terminate.

use std::io;
use std::os::windows::process::CommandExt as _;
use std::process::Command;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    TerminateProcess,
};

struct Process(HANDLE);

impl Process {
    fn open(pid: i32, access: u32) -> io::Result<Self> {
        let pid = u32::try_from(pid).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: no pointers are passed.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned by this value.
        unsafe { CloseHandle(self.0) };
    }
}

pub fn terminate_daemon(pid: i32) -> io::Result<()> {
    let process = Process::open(pid, PROCESS_TERMINATE)?;
    // SAFETY: the handle is open for termination.
    if unsafe { TerminateProcess(process.0, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn process_alive(pid: i32) -> bool {
    Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION).is_ok()
}

/// Keeps a Ctrl-C in the launcher's console away from the daemon.
pub fn set_detached(command: &mut Command) {
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
}
