//! Raw bytes from standard input, read only when they are there, so that an
//! editor can use the terminal in between.

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::Timespec;
use rustix::stdio::{stdin, stdout};
use rustix::termios::{
    ControlModes, InputModes, LocalModes, OptionalActions, OutputModes, SpecialCodeIndex, Termios,
    tcgetattr, tcgetwinsize, tcsetattr,
};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::Event;

const NOW: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 0,
};

/// Columns and rows if standard output is a terminal.
pub fn print_size() -> Option<(usize, usize)> {
    let size = tcgetwinsize(stdout()).ok()?;
    Some((size.ws_col.into(), size.ws_row.into()))
}

/// End like a process that did not handle the signal.
pub fn die(number: i32) -> io::Result<()> {
    signal_hook::low_level::emulate_default_handler(number)
}

pub struct Device {
    input: Input,
    resized: Signal,
    stops: Vec<(i32, Signal)>,
    /// Settings to restore while raw mode is on.
    cooked: Option<Termios>,
}

/// Signals that end the client after it cleaned up.
fn stop_signals() -> io::Result<Vec<(i32, Signal)>> {
    use signal_hook::consts::*;
    let numbers = [
        SIGHUP, SIGINT, SIGTERM, SIGQUIT, SIGALRM, SIGABRT, SIGVTALRM, SIGXCPU, SIGXFSZ, SIGUSR2,
        SIGTRAP, SIGSYS,
    ];
    let listen = |number| Ok((number, signal(SignalKind::from_raw(number))?));
    numbers.into_iter().map(listen).collect()
}

impl Device {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            input: Input::watch(),
            resized: signal(SignalKind::window_change())?,
            stops: stop_signals()?,
            cooked: None,
        })
    }

    /// Single keys without echo. Output keeps its line breaks, as with Node.
    pub fn enable_raw_mode(&mut self) -> io::Result<()> {
        if self.cooked.is_some() {
            return Ok(());
        }
        let cooked = tcgetattr(stdin())?;
        let mut raw = cooked.clone();
        raw.input_modes -= InputModes::BRKINT
            | InputModes::ICRNL
            | InputModes::INPCK
            | InputModes::ISTRIP
            | InputModes::IXON;
        raw.output_modes |= OutputModes::ONLCR;
        raw.control_modes |= ControlModes::CS8;
        raw.local_modes -=
            LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN | LocalModes::ISIG;
        raw.special_codes[SpecialCodeIndex::VMIN] = 1;
        raw.special_codes[SpecialCodeIndex::VTIME] = 0;
        tcsetattr(stdin(), OptionalActions::Drain, &raw)?;
        self.cooked = Some(cooked);
        Ok(())
    }

    pub fn disable_raw_mode(&mut self) -> io::Result<()> {
        if let Some(cooked) = self.cooked.take() {
            tcsetattr(stdin(), OptionalActions::Drain, &cooked)?;
        }
        Ok(())
    }

    /// The next event. Dropping the future loses nothing.
    pub async fn next(&mut self) -> io::Result<Event> {
        let stops = self.stops.iter_mut().map(|(number, signal)| {
            Box::pin(async move {
                signal.recv().await;
                *number
            })
        });
        tokio::select! {
            (number, ..) = futures::future::select_all(stops) => Ok(Event::Stop(number)),
            _ = self.resized.recv() => Ok(Event::Resized),
            bytes = self.input.read() => bytes.map(Event::Input),
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Nothing is left to report to when even this fails.
        let _ = self.disable_raw_mode();
    }
}

/// Reports each time that input is waiting, once per request. It never reads,
/// so input that arrives while an editor runs is the editor's.
fn wait_for_input(requests: &Receiver<()>, waiting: &UnboundedSender<rustix::io::Result<()>>) {
    while requests.recv().is_ok() {
        let input = stdin();
        let mut watched = [PollFd::new(&input, PollFlags::IN)];
        let result = rustix::io::retry_on_intr(|| poll(&mut watched, None));
        if waiting.send(result.map(drop)).is_err() {
            return;
        }
    }
}

struct Input {
    request: Sender<()>,
    waiting: UnboundedReceiver<rustix::io::Result<()>>,
    /// The request was sent and not answered yet.
    requested: bool,
}

impl Input {
    fn watch() -> Self {
        let (request, requests) = channel();
        let (sender, waiting) = unbounded_channel();
        std::thread::spawn(move || wait_for_input(&requests, &sender));
        Self {
            request,
            waiting,
            requested: false,
        }
    }

    /// Empty at the end of input.
    async fn read(&mut self) -> io::Result<Vec<u8>> {
        let stopped = || io::Error::other("The terminal reader stopped.");
        loop {
            if !self.requested {
                self.request.send(()).map_err(|_| stopped())?;
                self.requested = true;
            }
            self.waiting.recv().await.ok_or_else(stopped)??;
            self.requested = false;
            let input = stdin();
            let mut waiting = [PollFd::new(&input, PollFlags::IN)];
            if rustix::io::retry_on_intr(|| poll(&mut waiting, Some(&NOW)))? == 0 {
                continue;
            }
            let mut buffer = vec![0; 65536];
            let count = rustix::io::retry_on_intr(|| rustix::io::read(input, &mut buffer))?;
            buffer.truncate(count);
            return Ok(buffer);
        }
    }
}
