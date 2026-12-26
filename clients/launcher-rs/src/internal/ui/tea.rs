//! A small event loop for terminal programs: messages go to a model, which
//! answers with commands and a view, as in Bubble Tea.

mod clipboard;
mod event;
mod program;
mod screen;
mod signals;

pub use program::{Error, Program};
pub use screen::Output;

use std::time::Duration;

/// One key press. Printable keys carry their text; the others are known by
/// names such as `enter`, `shift+tab` or `ctrl+c`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub text: String,
    name: String,
}

impl Key {
    pub fn text(text: &str) -> Self {
        Key {
            text: text.to_string(),
            name: if text == " " { "space" } else { text }.to_string(),
        }
    }

    pub fn named(name: &str) -> Self {
        Key {
            text: String::new(),
            name: name.to_string(),
        }
    }

    /// What key bindings compare with.
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    Key(Key),
    Paste(String),
    WindowSize {
        width: i64,
        height: i64,
    },
    WheelUp,
    WheelDown,
    Click {
        button: MouseButton,
        x: i64,
        y: i64,
    },
    Focus,
    Blur,
    /// Time to blink the text cursor with this id, unless a newer blink with
    /// another tag was scheduled.
    Blink {
        id: u64,
        tag: u64,
    },
    /// Text that was asked for with [`Cmd::ReadClipboard`].
    Clipboard(String),
    UpdateField,
    NextField,
    PrevField,
    NextGroup,
    PrevGroup,
    Quit,
    Interrupt,
}

/// Work a model asks for. Its results come back as messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Cmd {
    #[default]
    None,
    Send(Msg),
    After(Duration, Msg),
    ReadClipboard,
    RequestWindowSize,
    Batch(Vec<Cmd>),
}

impl Cmd {
    pub fn quit() -> Self {
        Cmd::Send(Msg::Quit)
    }
}

/// What a model shows and what it needs from the terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub content: String,
    pub alt_screen: bool,
    pub mouse: bool,
    pub report_focus: bool,
}

pub trait Model {
    fn init(&mut self) -> Cmd {
        Cmd::None
    }

    fn update(&mut self, msg: &Msg) -> Cmd;

    fn view(&mut self) -> View;
}
