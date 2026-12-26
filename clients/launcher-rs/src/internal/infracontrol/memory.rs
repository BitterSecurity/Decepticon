//! Memory available to new processes, measured as gopsutil does.

use super::Error;
#[cfg(any(not(windows), test))]
use super::error::wrap;

#[cfg(target_os = "linux")]
pub fn available_memory() -> Result<u64, Error> {
    let proc = crate::internal::platform::go::getenv("HOST_PROC");
    let proc = if proc.is_empty() { "/proc" } else { &proc };
    let meminfo =
        crate::internal::platform::go::read_file(std::path::Path::new(proc).join("meminfo"))?;
    parse_meminfo(&String::from_utf8_lossy(&meminfo))
}

/// `MemAvailable` in bytes. Kernels before 3.14 lack it and are refused rather
/// than estimated.
#[cfg(any(target_os = "linux", test))]
pub fn parse_meminfo(meminfo: &str) -> Result<u64, Error> {
    let value = meminfo
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim() == "MemAvailable")
        .map(|(_, value)| value.trim().trim_end_matches(" kB"))
        .ok_or_else(|| Error::new("MemAvailable is missing from /proc/meminfo"))?;
    let kib: u64 = value
        .parse()
        .map_err(|error| wrap("parse MemAvailable", error))?;
    kib.checked_mul(1024)
        .ok_or_else(|| Error::new("MemAvailable is out of range"))
}

#[cfg(target_os = "macos")]
pub fn available_memory() -> Result<u64, Error> {
    use crate::internal::platform::go::{Command, Context};
    let report = Command::new::<&str>("vm_stat", &[]).output(&Context::background());
    report.result?;
    parse_vm_stat(
        &String::from_utf8_lossy(&report.stdout),
        rustix::param::page_size() as u64,
    )
}

/// Free plus inactive pages of macOS' `vm_stat`, in bytes.
#[cfg(any(target_os = "macos", test))]
pub fn parse_vm_stat(report: &str, page_size: u64) -> Result<u64, Error> {
    let mut pages: u64 = 0;
    for line in report.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if matches!(key.trim(), "Pages free" | "Pages inactive") {
            let count: u64 = value
                .trim_matches([' ', '.'])
                .parse()
                .map_err(|error| wrap("parse vm_stat", error))?;
            pages = pages.saturating_add(count);
        }
    }
    Ok(pages.saturating_mul(page_size))
}

#[cfg(windows)]
pub fn available_memory() -> Result<u64, Error> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a valid MEMORYSTATUSEX whose length field is set.
    if unsafe { GlobalMemoryStatusEx(&raw mut status) } == 0 {
        return Err(Error::new(std::io::Error::last_os_error().to_string()));
    }
    Ok(status.ullAvailPhys)
}
