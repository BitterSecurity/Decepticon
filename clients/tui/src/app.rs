//! Connects the screen with the terminal.

use std::io::{self, Stdout};
use std::rc::Rc;
use std::time::Duration;

use tokio::time::Instant;

use crate::host::Host;
use crate::screen::{Appearance, Request, Screen};
use crate::terminal::kitty::{self, KittyProbe};
use crate::terminal::modes::Modes;
use crate::terminal::output::{Output, is_in_ci};
use crate::terminal::tty::{self, Device, Event, TerminalSize};
use crate::terminal::{Input, InputReader};

/// At most this often, except when an entry is finished.
const FRAME_TIME: Duration = Duration::from_millis(34);

/// How the client ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Code(u8),
    /// The signal that ended it.
    Signal(i32),
}

/// Draws at once, then at most once per [`FRAME_TIME`].
#[derive(Debug, Default)]
struct Throttle {
    /// No frame may be drawn before this.
    until: Option<Instant>,
    pending: bool,
    /// The state changed. Without this a frame that looks the same is skipped;
    /// with it, a frame that fills the inline view is written again, like Ink.
    changed: bool,
    /// The next frame causes another one.
    again: bool,
}

impl Throttle {
    fn is_due(&self, now: Instant) -> bool {
        self.pending && self.until.is_none_or(|until| until <= now)
    }

    fn drawn(&mut self, now: Instant) {
        self.pending = false;
        self.until = Some(now + FRAME_TIME);
    }

    fn deadline(&self) -> Option<Instant> {
        self.until.filter(|_| self.pending)
    }
}

pub struct App {
    host: Rc<Host>,
    screen: Screen,
    device: Device,
    output: Output<Stdout>,
    reader: InputReader,
    probe: KittyProbe,
    /// The keyboard protocol is on.
    kitty: bool,
    /// The modes the terminal is in; `None` before the first frame.
    modes: Option<Modes>,
    paste: bool,
    throttle: Throttle,
    ending: Option<Ending>,
}

fn rows(size: TerminalSize) -> Option<usize> {
    size.known.then_some(size.rows)
}

impl App {
    /// Take over the terminal. Standard input must be one.
    pub fn open(host: Rc<Host>, appearance: Appearance) -> io::Result<Self> {
        let size = tty::measure(&host.env);
        let modes = Modes::new(&host.env, size.known);
        let output = Output::new(io::stdout(), rows(size), is_in_ci(&host.env));
        let mut device = Device::open()?;
        device.enable_raw_mode()?;
        Ok(Self {
            screen: Screen::new(host.clone(), modes, size, appearance),
            host,
            device,
            output,
            reader: InputReader::default(),
            probe: KittyProbe::default(),
            kitty: false,
            modes: None,
            paste: false,
            throttle: Throttle::default(),
            ending: None,
        })
    }

    pub async fn run(mut self) -> io::Result<Ending> {
        self.screen.start();
        if rows(self.screen.size).is_some() && KittyProbe::is_supported(&self.host.env) {
            self.probe.start();
            self.output.raw(kitty::QUERY)?;
        }
        self.draw()?;
        let result = self.watch().await;
        let ended = self.close();
        let ending = result?;
        ended?;
        Ok(ending)
    }

    async fn watch(&mut self) -> io::Result<Ending> {
        loop {
            self.wait().await?;
            // Commands and requests that were just started may change the state.
            settle().await;
            if self.screen.actions.exit.get() {
                return Ok(self.ending.unwrap_or(Ending::Code(0)));
            }
            if let Some(ending) = self.ending {
                return Ok(ending);
            }
            if self.throttle.is_due(Instant::now()) || self.screen.has_finished() {
                self.draw()?;
            } else {
                // The terminal follows at once, also when the frame must wait.
                self.sync()?;
                self.change_modes()?;
            }
        }
    }

    /// Handle the next event.
    async fn wait(&mut self) -> io::Result<()> {
        let deadlines = [
            self.reader.deadline(),
            self.probe.deadline(),
            self.throttle.deadline(),
            self.screen.deadline(),
        ];
        let deadline = deadlines.into_iter().flatten().min();
        let alarm = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        let event = tokio::select! {
            event = self.device.next() => Some(event?),
            () = self.host.redraw.notified() => {
                self.throttle.pending = true;
                self.throttle.changed = true;
                None
            }
            () = alarm => None,
        };
        match event {
            Some(Event::Input(bytes)) => self.type_bytes(bytes)?,
            Some(Event::Resized) => self.resize()?,
            Some(Event::Stop(signal)) => self.stop(signal),
            None => {}
        }
        self.tick()
    }

    fn tick(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let held = self.probe.tick(now);
        if !held.is_empty() {
            self.read(&held)?;
        }
        for input in self.reader.tick(now) {
            self.input(&input)?;
        }
        if self.screen.tick(now) {
            self.throttle.pending = true;
        }
        Ok(())
    }

    fn type_bytes(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        if bytes.is_empty() {
            // The terminal is gone.
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let (bytes, replied) = self.probe.feed(bytes);
        if replied {
            self.output.raw(kitty::ENABLE)?;
            self.kitty = true;
        }
        self.read(&bytes)
    }

    fn read(&mut self, bytes: &[u8]) -> io::Result<()> {
        for input in self.reader.read(bytes) {
            self.input(&input)?;
        }
        Ok(())
    }

    fn input(&mut self, input: &Input) -> io::Result<()> {
        if self.screen.actions.exit.get() {
            return Ok(());
        }
        // Later input goes to what this input opened.
        self.sync()?;
        let before = self.screen.draft_state();
        match self.screen.input(input) {
            Some(Request::Editor) => self.edit()?,
            None => {}
        }
        // Ink learns this after drawing the prompt, and draws once more.
        self.throttle.again |= self.screen.draft_state() != before;
        self.throttle.pending = true;
        Ok(())
    }

    fn edit(&mut self) -> io::Result<()> {
        let modes = self.screen.actions.modes.get();
        self.output.raw(&modes.suspend())?;
        self.device.disable_raw_mode()?;
        self.screen.edit_draft();
        self.device.enable_raw_mode()?;
        self.output.raw(&modes.resume())?;
        self.output.forget_screen();
        Ok(())
    }

    /// Full screen modes handle these signals themselves and end normally.
    fn stop(&mut self, signal: i32) {
        const HANGUP: i32 = 1;
        const TERMINATE: i32 = 15;
        let supported = self.screen.actions.modes.get().is_supported();
        self.ending = Some(match signal {
            TERMINATE if supported => Ending::Code(143),
            HANGUP if supported => Ending::Code(129),
            signal => Ending::Signal(signal),
        });
    }

    fn resize(&mut self) -> io::Result<()> {
        let size = tty::measure(&self.host.env);
        let narrower = size.layout < self.screen.size.layout;
        self.output.resize(rows(size), narrower)?;
        self.screen.size = size;
        self.draw()
    }

    /// Open and close parts of the screen, and tell the terminal.
    fn sync(&mut self) -> io::Result<()> {
        if let Some(paste) = self.screen.sync() {
            self.paste = paste.on;
            self.output.raw(paste.sequence)?;
        }
        Ok(())
    }

    fn draw(&mut self) -> io::Result<()> {
        let writes = self.screen.take_writes();
        if !writes.is_empty() {
            self.output.raw(&writes)?;
        }
        let paste = self.screen.sync();
        let shown = self.screen.draw();
        let alternate = self.modes.is_some_and(|modes| modes.is_fullscreen());
        let changed = std::mem::take(&mut self.throttle.changed);
        if changed || !shown.added.is_empty() || !self.output.is_shown(&shown.frame) {
            self.output.render(&shown.frame, &shown.added, alternate)?;
        }
        self.throttle.drawn(Instant::now());
        self.throttle.changed = std::mem::take(&mut self.throttle.again);
        self.throttle.pending = shown.unsettled || self.throttle.changed;
        if let Some(paste) = paste {
            self.paste = paste.on;
            self.output.raw(paste.sequence)?;
        }
        self.change_modes()
    }

    fn change_modes(&mut self) -> io::Result<()> {
        let modes = self.screen.actions.modes.get();
        let change = modes.change_from(self.modes);
        let entered = modes.is_fullscreen() && !self.modes.is_some_and(|old| old.is_fullscreen());
        self.modes = Some(modes);
        if !change.is_empty() {
            self.output.raw(&change)?;
        }
        if entered {
            // The new screen is empty.
            self.throttle.pending = true;
        }
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        self.device.disable_raw_mode()?;
        if self.kitty {
            self.output.raw(kitty::DISABLE)?;
        }
        self.output.finish()?;
        self.screen.close();
        let paste = if self.paste { "\x1b[?2004l" } else { "" };
        let mut inline = self.screen.actions.modes.get();
        inline.set_fullscreen(false);
        self.output
            .raw(&format!("{paste}{}", inline.change_from(self.modes)))
    }
}

/// Let started tasks run until they wait for something.
async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}
