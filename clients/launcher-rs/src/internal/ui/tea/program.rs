//! Runs a model on the terminal.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use crossterm::event;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use super::screen::Screen;
use super::signals::Signals;
use super::{Cmd, Model, Msg, Output, clipboard};
use crate::internal::platform::go;

/// How often to look for signals while no key is pressed.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Interrupted,
    /// The program could not go on.
    Killed(String),
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Interrupted => f.write_str("program was killed: program was interrupted"),
            Error::Killed(message) => write!(f, "program was killed: {message}"),
            Error::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

pub struct Program<M> {
    model: M,
    output: Output,
    messages: VecDeque<Msg>,
    timers: Vec<(Instant, Msg)>,
}

impl<M: Model> Program<M> {
    pub fn new(model: M, output: Output) -> Self {
        Program {
            model,
            output,
            messages: VecDeque::new(),
            timers: Vec::new(),
        }
    }

    /// Runs until the model quits. The model can be used further after errors
    /// too.
    pub fn run(&mut self) -> Result<(), Error> {
        check_input()?;
        let failed = |err: io::Error| Error::Failed(format!("bubbletea: {}", go::errno_text(&err)));
        let signals = Signals::catch().map_err(failed)?;
        let _raw = RawMode::enter().map_err(failed)?;
        let mut screen = Screen::open(self.output).map_err(failed)?;

        let (width, height) = screen.measure().map_err(failed)?;
        self.messages.push_back(Msg::WindowSize { width, height });
        let command = self.model.init();
        self.perform(command, &mut screen);
        let result = self.run_loop(&mut screen, &signals);
        if result.is_ok() {
            screen.draw(self.model.view()).map_err(killed)?;
        }
        screen.close().map_err(killed)?;
        result
    }

    fn run_loop(&mut self, screen: &mut Screen, signals: &Signals) -> Result<(), Error> {
        loop {
            while let Some(msg) = self.messages.pop_front() {
                match msg {
                    Msg::Quit => return Ok(()),
                    Msg::Interrupt => return Err(Error::Interrupted),
                    Msg::WindowSize { width, height } => screen.resize(width, height),
                    _ => {}
                }
                let command = self.model.update(&msg);
                self.perform(command, screen);
            }
            screen.draw(self.model.view()).map_err(killed)?;
            self.wait(signals)?;
        }
    }

    /// Waits for the next message.
    fn wait(&mut self, signals: &Signals) -> Result<(), Error> {
        while self.messages.is_empty() {
            let now = Instant::now();
            let next = self.timers.iter().map(|(due, _)| *due).min();
            let until_timer = next.map(|due| due.saturating_duration_since(now));
            let timeout = until_timer.unwrap_or(POLL_INTERVAL).min(POLL_INTERVAL);
            if event::poll(timeout).map_err(killed)? {
                let event = event::read().map_err(killed)?;
                self.messages.extend(super::event::message(event));
            }
            self.messages.extend(signals.message());
            let now = Instant::now();
            let due = self.timers.extract_if(.., |(due, _)| *due <= now);
            self.messages.extend(due.map(|(_, msg)| msg));
        }
        Ok(())
    }

    fn perform(&mut self, command: Cmd, screen: &mut Screen) {
        match command {
            Cmd::None => {}
            Cmd::Send(msg) => self.messages.push_back(msg),
            Cmd::After(delay, msg) => self.timers.push((Instant::now() + delay, msg)),
            Cmd::ReadClipboard => self.messages.extend(clipboard::read().map(Msg::Clipboard)),
            Cmd::RequestWindowSize => {
                // Without a size the last known one stays.
                if let Ok((width, height @ 1..)) = screen.measure() {
                    self.messages.push_back(Msg::WindowSize { width, height });
                }
            }
            Cmd::Batch(commands) => {
                for command in commands {
                    self.perform(command, screen);
                }
            }
        }
    }
}

fn killed(err: io::Error) -> Error {
    Error::Killed(go::errno_text(&err))
}

/// Keys come from standard input or, when that is redirected, from the
/// terminal of the process.
fn check_input() -> Result<(), Error> {
    if io::stdin().is_terminal() {
        return Ok(());
    }
    let terminal = if cfg!(windows) { "CONIN$" } else { "/dev/tty" };
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(terminal)
    {
        Ok(_) => Ok(()),
        Err(err) => Err(Error::Failed(format!(
            "bubbletea: error opening TTY: bubbletea: could not open TTY: open {terminal}: {}",
            go::errno_text(&err)
        ))),
    }
}

struct RawMode;

impl RawMode {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        #[cfg(windows)]
        crossterm::ansi_support::supports_ansi();
        Ok(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // Fails only when the terminal is gone.
        let _ = disable_raw_mode();
    }
}
