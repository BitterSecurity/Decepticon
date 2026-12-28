//! Runs a client in a terminal of its own.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

use crate::emulator::Emulator;

const PATIENCE: Duration = Duration::from_secs(20);
/// Output is complete after this long without any.
const QUIET: Duration = Duration::from_millis(400);

struct Shown {
    emulator: Emulator,
    raw: Vec<u8>,
    last: Instant,
}

pub struct Terminal {
    master: File,
    child: Child,
    shown: Arc<Mutex<Shown>>,
}

fn size(columns: u16, rows: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Terminal {
    pub fn run(mut command: Command, columns: u16, rows: u16) -> Self {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("terminal");
        grantpt(&master).expect("grant");
        unlockpt(&master).expect("unlock");
        let name = ptsname(&master, Vec::new())
            .expect("name")
            .into_string()
            .expect("path");
        let slave = File::options()
            .read(true)
            .write(true)
            .open(name)
            .expect("terminal");
        tcsetwinsize(&slave, size(columns, rows)).expect("size");
        let end = || OwnedFd::from(slave.try_clone().expect("terminal"));
        let child = command
            .stdin(end())
            .stdout(end())
            .stderr(end())
            .spawn()
            .expect("client");
        // Closes this process's copies, so that reading ends with the client.
        drop((command, slave));
        let master = File::from(master);
        let shown = Arc::new(Mutex::new(Shown {
            emulator: Emulator::new(columns.into(), rows.into()),
            raw: Vec::new(),
            last: Instant::now(),
        }));
        let (mut reader, target) = (master.try_clone().expect("terminal"), shown.clone());
        std::thread::spawn(move || {
            let mut buffer = [0; 65536];
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                if buffer[..count].windows(4).any(|part| part == b"\x1b[?u") {
                    // Supports the kitty keyboard protocol.
                    reader.write_all(b"\x1b[?0u").expect("reply");
                }
                let mut shown = target.lock().expect("screen");
                shown.raw.extend_from_slice(&buffer[..count]);
                shown.emulator.feed(&buffer[..count]);
                shown.last = Instant::now();
            }
        });
        Self {
            master,
            child,
            shown,
        }
    }

    fn shown(&self) -> MutexGuard<'_, Shown> {
        self.shown.lock().expect("screen")
    }

    pub fn screen<T>(&self, read: impl FnOnce(&Emulator) -> T) -> T {
        read(&self.shown().emulator)
    }

    pub fn raw(&self) -> String {
        String::from_utf8_lossy(&self.shown().raw).into_owned()
    }

    pub fn send(&mut self, text: &str) {
        self.master.write_all(text.as_bytes()).expect("input");
    }

    /// Wait until the screen shows `text`.
    pub fn wait_for(&self, text: &str) {
        self.wait_until(text, |screen| screen.text().contains(text));
    }

    pub fn wait_until(&self, what: &str, done: impl Fn(&Emulator) -> bool) {
        let end = Instant::now() + PATIENCE;
        while !self.screen(&done) {
            assert!(
                Instant::now() < end,
                "no {what:?} in\n{}",
                self.screen(Emulator::text)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Wait until nothing changes any more.
    pub fn settle(&self) {
        std::thread::sleep(QUIET);
        let end = Instant::now() + PATIENCE;
        while self.shown().last.elapsed() < QUIET {
            assert!(Instant::now() < end, "the screen never stops changing");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn signal(&self, signal: Signal) {
        let id = i32::try_from(self.child.id()).expect("process");
        kill_process(Pid::from_raw(id).expect("process"), signal).expect("signal");
    }

    pub fn resize(&mut self, columns: u16, rows: u16) {
        self.shown().emulator.resize(columns.into(), rows.into());
        tcsetwinsize(&self.master, size(columns, rows)).expect("size");
        self.signal(Signal::WINCH);
    }

    pub fn terminate(&self, signal: Signal) {
        self.signal(signal);
    }

    pub fn wait(&mut self) -> ExitStatus {
        let end = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().expect("client") {
                std::thread::sleep(Duration::from_millis(50));
                return status;
            }
            assert!(
                Instant::now() < end,
                "still running:\n{}",
                self.screen(Emulator::text)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // Only the client that this test started.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
