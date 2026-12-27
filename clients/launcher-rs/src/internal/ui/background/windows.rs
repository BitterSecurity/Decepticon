//! The question over a Windows console.

use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_EXTENDED_FLAGS, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_WINDOW_INPUT,
    FlushConsoleInputBuffer, GetConsoleMode, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW,
    SetConsoleMode,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::{QUERY, Reply};

/// Records that are read at once.
const RECORDS: usize = 64;

pub fn is_dark<O>(input: &impl AsRawHandle, output: &O, timeout: Duration) -> bool
where
    for<'a> &'a O: Write,
{
    ask(input.as_raw_handle(), output, timeout).unwrap_or(true)
}

fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Puts the console back into its earlier mode.
struct AnswerMode {
    console: HANDLE,
    earlier: CONSOLE_MODE,
}

impl AnswerMode {
    fn enter(console: HANDLE) -> io::Result<Self> {
        let mode = ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS;
        let mut earlier = 0;
        // SAFETY: standard input stays open, and `earlier` outlives the calls.
        unsafe {
            check(GetConsoleMode(console, &mut earlier))?;
            check(FlushConsoleInputBuffer(console))?;
            check(SetConsoleMode(console, mode))?;
        }
        Ok(Self { console, earlier })
    }
}

impl Drop for AnswerMode {
    fn drop(&mut self) {
        // The console may be gone, and then there is nothing to restore.
        // SAFETY: as in `enter`.
        unsafe { SetConsoleMode(self.console, self.earlier) };
    }
}

fn ask<O>(console: HANDLE, output: &O, timeout: Duration) -> io::Result<bool>
where
    for<'a> &'a O: Write,
{
    let _mode = AnswerMode::enter(console)?;
    let deadline = Instant::now() + timeout;
    let mut output = output;
    output.write_all(QUERY)?;
    output.flush()?;
    let mut reply = Reply::default();
    loop {
        wait_for_input(console, deadline)?;
        if let Some(verdict) = reply.add(&read_characters(console)?) {
            return Ok(verdict);
        }
    }
}

fn wait_for_input(console: HANDLE, deadline: Instant) -> io::Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    let left = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: standard input stays open.
    match unsafe { WaitForSingleObject(console, left) } {
        WAIT_OBJECT_0 => Ok(()),
        _ => Err(io::ErrorKind::TimedOut.into()),
    }
}

/// The console delivers the answer as key presses. Other events, such as a new
/// window size, would block a plain read.
fn read_characters(console: HANDLE) -> io::Result<Vec<u8>> {
    let mut records = [INPUT_RECORD::default(); RECORDS];
    let mut count = 0;
    // SAFETY: the buffer holds as many records as the call is told.
    unsafe {
        check(ReadConsoleInputW(
            console,
            records.as_mut_ptr(),
            RECORDS as u32,
            &mut count,
        ))?;
    }
    let keys = records.iter().take(count as usize);
    let units: Vec<u16> = keys
        .filter(|record| u32::from(record.EventType) == KEY_EVENT)
        .filter_map(|record| {
            // SAFETY: the type says which member of the union is set. Every
            // key has a character, which is 0 for keys without one.
            let (pressed, unit) = unsafe {
                let key = record.Event.KeyEvent;
                (key.bKeyDown != 0, key.uChar.UnicodeChar)
            };
            (pressed && unit != 0).then_some(unit)
        })
        .collect();
    Ok(String::from_utf16_lossy(&units).into_bytes())
}
