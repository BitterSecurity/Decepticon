//! Console events as the sequences a terminal would send.

use std::io;

use crossterm::event::{Event as ConsoleEvent, EventStream, KeyEventKind};
use futures::StreamExt;

use super::Event;
use super::windows_keys::sequence;

/// Columns and rows if standard output is a console.
pub fn print_size() -> Option<(usize, usize)> {
    if !super::is_terminal().1 {
        return None;
    }
    let (columns, rows) = crossterm::terminal::size().ok()?;
    Some((columns.into(), rows.into()))
}

/// Windows has no signals to die of.
pub fn die(_: i32) -> io::Result<()> {
    Ok(())
}

pub struct Device {
    events: EventStream,
    raw: bool,
}

impl Device {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            events: EventStream::new(),
            raw: false,
        })
    }

    pub fn enable_raw_mode(&mut self) -> io::Result<()> {
        if !std::mem::replace(&mut self.raw, true) {
            crossterm::terminal::enable_raw_mode()?;
        }
        Ok(())
    }

    pub fn disable_raw_mode(&mut self) -> io::Result<()> {
        if std::mem::replace(&mut self.raw, false) {
            crossterm::terminal::disable_raw_mode()?;
        }
        Ok(())
    }

    /// The next event. Dropping the future loses nothing.
    pub async fn next(&mut self) -> io::Result<Event> {
        while let Some(event) = self.events.next().await {
            match event? {
                ConsoleEvent::Key(key) if key.kind != KeyEventKind::Release => {
                    let text = sequence(key.code, key.modifiers);
                    if !text.is_empty() {
                        return Ok(Event::Input(text.into_bytes()));
                    }
                }
                ConsoleEvent::Resize(..) => return Ok(Event::Resized),
                _ => {}
            }
        }
        Ok(Event::Input(Vec::new()))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Nothing is left to report to when even this fails.
        let _ = self.disable_raw_mode();
    }
}
