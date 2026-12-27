//! Checkpoint and exit on SIGINT or SIGTERM (Windows: console events).
//!
//! The first signal writes what an operator needs into the engagement
//! workspace and ends the process with `128 + signal`. The writes have a time
//! limit. A second signal ends the process at once.

mod files;
mod flush;

use std::io::{self, Write};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use quantum_agent_harness::prelude::Fail;
use serde_json::Value;

use flush::{FlushResult, run_flush};

/// The limit for all writes after a signal.
pub const MAX_FLUSH: Duration = Duration::from_secs(5);

/// The limit for each part, so that a write that hangs leaves time for the rest.
pub const PER_COMPONENT_FLUSH: Duration = Duration::from_secs(2);

/// A second signal in this time after the first ends the process at once.
pub const DUPLICATE_SIGNAL_WINDOW: Duration = Duration::from_secs(2);

/// Gives the run state at the time of the signal.
pub type StateProvider = Arc<dyn Fn() -> Result<Value, Fail> + Send + Sync>;

struct Shared {
    provider: Option<StateProvider>,
    installed: bool,
    last_signal: Option<Instant>,
    flushing: bool,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    provider: None,
    installed: false,
    last_signal: None,
    flushing: false,
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Signal {
    Interrupt,
    Terminate,
}

impl Signal {
    fn name(self) -> &'static str {
        match self {
            Self::Interrupt => "SIGINT",
            Self::Terminate => "SIGTERM",
        }
    }

    fn exit_code(self) -> i32 {
        match self {
            Self::Interrupt => 130,
            Self::Terminate => 143,
        }
    }
}

/// Installs the signal handlers. A later call only replaces the provider.
pub fn install_shutdown_handlers(provider: StateProvider) {
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    shared.provider = Some(provider);
    if shared.installed {
        return;
    }
    match listen() {
        Ok(()) => shared.installed = true,
        Err(error) => eprintln!("Could not register the shutdown handlers: {error}"),
    }
}

/// Registers the handlers and waits for signals on a thread of its own, so that
/// a busy or blocked main program cannot hold them up.
fn listen() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    let mut signals = {
        let _context = runtime.enter();
        os::Signals::register()
    };
    thread::Builder::new()
        .name("decepticon-shutdown".into())
        .spawn(move || {
            runtime.block_on(async {
                loop {
                    let signal = signals.next().await;
                    let handler = thread::Builder::new().name("decepticon-shutdown-signal".into());
                    if handler.spawn(move || on_signal(signal)).is_err() {
                        std::process::exit(signal.exit_code());
                    }
                }
            })
        })
        .map(drop)
}

#[cfg(unix)]
mod os {
    use tokio::signal::unix::{Signal as Stream, SignalKind, signal};

    use super::Signal;

    pub(super) struct Signals {
        interrupt: Option<Stream>,
        terminate: Option<Stream>,
    }

    fn register(kind: SignalKind, name: &str) -> Option<Stream> {
        signal(kind)
            .inspect_err(|error| eprintln!("Could not register {name} handler: {error}"))
            .ok()
    }

    /// The next signal; never, if the handler could not be registered.
    async fn next(stream: &mut Option<Stream>) {
        let received = match stream {
            Some(stream) => stream.recv().await,
            None => None,
        };
        if received.is_none() {
            std::future::pending::<()>().await;
        }
    }

    impl Signals {
        pub(super) fn register() -> Self {
            Self {
                interrupt: register(SignalKind::interrupt(), "SIGINT"),
                terminate: register(SignalKind::terminate(), "SIGTERM"),
            }
        }

        pub(super) async fn next(&mut self) -> Signal {
            tokio::select! {
                () = next(&mut self.interrupt) => Signal::Interrupt,
                () = next(&mut self.terminate) => Signal::Terminate,
            }
        }
    }
}

#[cfg(windows)]
mod os {
    use std::io;

    use tokio::signal::windows::{
        CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown, ctrl_break, ctrl_c, ctrl_close,
        ctrl_logoff, ctrl_shutdown,
    };

    use super::Signal;

    pub(super) struct Signals {
        interrupt: Option<CtrlC>,
        interrupt_break: Option<CtrlBreak>,
        close: Option<CtrlClose>,
        logoff: Option<CtrlLogoff>,
        shutdown: Option<CtrlShutdown>,
    }

    fn registered<T>(stream: io::Result<T>) -> Option<T> {
        stream
            .inspect_err(|error| eprintln!("Could not register a console handler: {error}"))
            .ok()
    }

    macro_rules! next {
        ($stream:expr) => {
            async {
                let received = match $stream {
                    Some(stream) => stream.recv().await,
                    None => None,
                };
                if received.is_none() {
                    std::future::pending::<()>().await;
                }
            }
        };
    }

    impl Signals {
        pub(super) fn register() -> Self {
            Self {
                interrupt: registered(ctrl_c()),
                interrupt_break: registered(ctrl_break()),
                close: registered(ctrl_close()),
                logoff: registered(ctrl_logoff()),
                shutdown: registered(ctrl_shutdown()),
            }
        }

        pub(super) async fn next(&mut self) -> Signal {
            tokio::select! {
                () = next!(&mut self.interrupt) => Signal::Interrupt,
                () = next!(&mut self.interrupt_break) => Signal::Interrupt,
                () = next!(&mut self.close) => Signal::Terminate,
                () = next!(&mut self.logoff) => Signal::Terminate,
                () = next!(&mut self.shutdown) => Signal::Terminate,
            }
        }
    }
}

impl Shared {
    /// Notes a signal. True means: write the checkpoint; false: exit at once.
    fn first_signal(&mut self, now: Instant) -> bool {
        let recent = self
            .last_signal
            .is_some_and(|last| now.duration_since(last) <= DUPLICATE_SIGNAL_WINDOW);
        self.last_signal = Some(now);
        if recent || self.flushing {
            return false;
        }
        self.flushing = true;
        true
    }
}

fn on_signal(signal: Signal) {
    let provider = {
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        if !shared.first_signal(Instant::now()) {
            std::process::exit(signal.exit_code());
        }
        shared.provider.clone()
    };
    let result = bounded_flush(provider, signal.name());
    // The process ends either way, also if nobody reads the output any more.
    let mut stdout = io::stdout();
    writeln!(stdout, "{}", result.summary_line(signal.name()))
        .and_then(|()| stdout.flush())
        .ok();
    std::process::exit(signal.exit_code());
}

/// Writes the checkpoint on a thread and waits for it no longer than the limit.
fn bounded_flush(provider: Option<StateProvider>, signal_name: &'static str) -> FlushResult {
    let (sender, receiver) = channel();
    let deadline = Instant::now() + MAX_FLUSH;
    let worker = thread::Builder::new()
        .name("decepticon-shutdown-flush".into())
        .spawn(move || {
            // The receiver is gone once the limit has passed.
            sender
                .send(run_flush(provider.as_ref(), signal_name, deadline))
                .ok();
        });
    let failed = |message: &str| FlushResult::failed(message.into());
    if let Err(error) = worker {
        return failed(&format!("flush crashed: {error}"));
    }
    receiver
        .recv_timeout(MAX_FLUSH)
        .unwrap_or_else(|error| match error {
            RecvTimeoutError::Timeout => failed("flush exceeded deadline; partial state"),
            RecvTimeoutError::Disconnected => failed("flush crashed: panic"),
        })
}

#[cfg(test)]
mod tests;
