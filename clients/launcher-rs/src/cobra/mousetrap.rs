//! A double click in the Explorer opens a console that closes with the
//! launcher, so the user has to see why nothing else happens.

use std::mem::size_of;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

const TEXT: &str = "This is a command line tool.\n\n\
    You need to open cmd.exe and run it from there.\n";

pub(super) fn check() {
    if is_started_by_explorer() {
        super::print(TEXT);
        std::thread::sleep(Duration::from_secs(5));
        std::process::exit(1);
    }
}

struct Snapshot(HANDLE);

impl Drop for Snapshot {
    fn drop(&mut self) {
        // SAFETY: the handle is open and only this value owns it.
        unsafe { CloseHandle(self.0) };
    }
}

fn processes() -> Vec<PROCESSENTRY32W> {
    // SAFETY: the call takes no pointers.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snapshot = Snapshot(handle);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut entries = Vec::new();
    // SAFETY: the handle is open and `entry` has its size set.
    let mut found = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while found != 0 {
        entries.push(entry);
        // SAFETY: as above.
        found = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    entries
}

fn is_started_by_explorer() -> bool {
    let processes = processes();
    let find = |id| processes.iter().find(|entry| entry.th32ProcessID == id);
    let parent = find(std::process::id()).and_then(|own| find(own.th32ParentProcessID));
    parent.is_some_and(|parent| {
        let name = parent.szExeFile.split(|unit| *unit == 0).next();
        String::from_utf16_lossy(name.unwrap_or_default()) == "explorer.exe"
    })
}
