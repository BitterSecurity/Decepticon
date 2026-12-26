//! Questions asked in the terminal: a form of groups of fields, laid out and
//! operated like the Huh forms of the Go launcher.

mod accessible;
mod confirm;
mod group;
mod input;
mod keymap;
mod multi_select;
mod note;
mod options;
mod select;
mod theme;

pub use accessible::Answers;
pub use confirm::Confirm;
pub use group::Group;
pub use input::Input;
pub use keymap::KeyMap;
pub use multi_select::MultiSelect;
pub use note::Note;
pub use select::Select;
use theme::Appearance;
pub use theme::{FieldStyles, Styles, Theme, theme_base, theme_charm};

pub use super::widget::text_input::EchoMode;

use std::cell::RefCell;
use std::fmt;
use std::io::{self, Write};
use std::rc::Rc;

use super::style::wrap;
use super::tea::{self, Cmd, Msg, Program, View};
use super::widget::binding::Binding;
use crate::internal::platform::go;

const DUMB_TERMINAL_WIDTH: i64 = 80;

/// An answer that the form writes and its caller reads. Clones share it.
#[derive(Debug, Default)]
pub struct Value<T>(Rc<RefCell<T>>);

impl<T> Clone for Value<T> {
    fn clone(&self) -> Self {
        Value(Rc::clone(&self.0))
    }
}

impl<T: Clone> Value<T> {
    pub fn new(value: T) -> Self {
        Value(Rc::new(RefCell::new(value)))
    }

    pub fn get(&self) -> T {
        self.0.borrow().clone()
    }

    pub fn set(&self, value: T) {
        *self.0.borrow_mut() = value;
    }
}

/// Checks an answer; the error text is shown below the form.
pub type Validator<T> = Box<dyn Fn(&T) -> Result<(), String>>;

/// One entry of a select field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice<T> {
    pub key: String,
    pub value: T,
    selected: bool,
}

impl<T> Choice<T> {
    pub fn new(key: impl Into<String>, value: T) -> Self {
        Choice {
            key: key.into(),
            value,
            selected: false,
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The user pressed ctrl+c or the program was interrupted.
    UserAborted,
    /// The program ended without an answer.
    Timeout,
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UserAborted => f.write_str("user aborted"),
            Error::Timeout => f.write_str("timeout"),
            Error::Failed(message) => write!(f, "huh: {message}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for go::Error {
    fn from(err: Error) -> Self {
        go::Error::new(err.to_string())
    }
}

/// Where a field is, so that it offers only the moves that are possible.
#[derive(Clone, Copy, Debug)]
pub struct FieldPosition {
    pub is_first: bool,
    pub is_last: bool,
    /// It is the first and also the last field of its group.
    pub is_only: bool,
}

pub trait Field {
    fn init(&mut self) -> Cmd {
        Cmd::None
    }

    fn update(&mut self, msg: &Msg) -> Cmd;

    fn view(&mut self) -> String;

    fn focus(&mut self) -> Cmd;

    fn blur(&mut self);

    fn error(&self) -> Option<&str> {
        None
    }

    /// Whether moving through the form passes over the field.
    fn skip(&self) -> bool {
        false
    }

    fn key_binds(&mut self) -> Vec<Binding>;

    /// Asks line by line, for terminals that cannot move the cursor.
    fn run_accessible(&mut self, out: &mut dyn Write, answers: &mut Answers) -> io::Result<()>;

    /// The first theme set wins.
    fn set_theme(&mut self, theme: &Theme);

    fn set_keymap(&mut self, keymap: &KeyMap);

    fn set_width(&mut self, width: i64);

    fn set_height(&mut self, height: i64);

    fn set_position(&mut self, position: FieldPosition);
}

fn wrap_words(text: &str, width: i64) -> String {
    wrap(text, width, ",.-; ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Normal,
    Completed,
    Aborted,
}

pub struct Form {
    groups: Vec<Group>,
    current: usize,
    state: State,
    theme: Theme,
    keymap: KeyMap,
    width: i64,
    accessible: bool,
}

impl Form {
    pub fn new(groups: Vec<Group>) -> Self {
        let mut form = Form {
            groups,
            current: 0,
            state: State::Normal,
            theme: Rc::new(theme_charm(false)),
            keymap: KeyMap::default(),
            width: 0,
            accessible: false,
        };
        for group in &mut form.groups {
            group.set_keymap(&form.keymap);
        }
        form.update_positions();
        if go::getenv("TERM") == "dumb" {
            form.set_width(DUMB_TERMINAL_WIDTH);
            form.accessible = true;
        }
        form
    }

    /// `theme` builds the styles for a dark or a light terminal.
    pub fn with_theme(mut self, theme: fn(bool) -> Styles) -> Self {
        // Nothing asks the terminal for its background colour, so the light
        // colours always apply. The Go launcher has the same behaviour.
        self.theme = Rc::new(theme(false));
        for group in &mut self.groups {
            group.set_theme(&self.theme);
        }
        self
    }

    pub fn with_accessible(mut self, accessible: bool) -> Self {
        self.accessible = accessible;
        self
    }

    pub fn with_width(mut self, width: i64) -> Self {
        self.set_width(width);
        self
    }

    fn set_width(&mut self, width: i64) {
        self.width = width;
        for group in &mut self.groups {
            group.set_width(width);
        }
    }

    fn update_positions(&mut self) {
        let visible: Vec<bool> = self.groups.iter().map(|group| !group.hidden()).collect();
        let first = visible.iter().position(|&visible| visible);
        let last = visible.iter().rposition(|&visible| visible);
        for (index, group) in self.groups.iter_mut().enumerate() {
            group.update_positions(Some(index) == first, Some(index) == last);
        }
    }

    pub fn init(&mut self) -> Cmd {
        let mut commands = Vec::new();
        for (index, group) in self.groups.iter_mut().enumerate() {
            group.active |= index == 0;
            commands.push(group.init());
        }
        if self.groups[self.current].hidden() {
            commands.push(Cmd::Send(Msg::NextGroup));
        }
        commands.push(Cmd::RequestWindowSize);
        Cmd::Batch(commands)
    }

    pub fn update(&mut self, msg: &Msg) -> Cmd {
        if self.state != State::Normal {
            return Cmd::None;
        }
        match msg {
            Msg::WindowSize { width, height } => self.resize(*width, *height),
            Msg::Key(key) if self.keymap.quit.matches(key) => {
                self.state = State::Aborted;
                return Cmd::Send(Msg::Interrupt);
            }
            Msg::NextGroup => return self.next_group(),
            Msg::PrevGroup => return self.prev_group(),
            _ => {}
        }
        let command = self.groups[self.current].update(msg);
        if matches!(msg, Msg::Key(_)) {
            self.update_positions();
        }
        command
    }

    fn resize(&mut self, width: i64, height: i64) {
        if self.width == 0 {
            for group in &mut self.groups {
                group.set_width(width);
            }
        }
        let needed = self.groups.iter_mut().map(Group::raw_height).max();
        for group in &mut self.groups {
            group.set_height(needed.unwrap_or(0).min(height));
        }
    }

    fn next_group(&mut self) -> Cmd {
        if self.groups[self.current].has_errors() {
            return Cmd::None;
        }
        let next = (self.current + 1..self.groups.len()).find(|&i| !self.groups[i].hidden());
        match next {
            Some(index) => self.enter_group(index),
            None => {
                self.state = State::Completed;
                Cmd::quit()
            }
        }
    }

    fn prev_group(&mut self) -> Cmd {
        if self.groups[self.current].has_errors() {
            return Cmd::None;
        }
        let previous = (0..self.current).rev().find(|&i| !self.groups[i].hidden());
        self.enter_group(previous.unwrap_or(self.current))
    }

    fn enter_group(&mut self, index: usize) -> Cmd {
        self.current = index;
        self.groups[index].active = true;
        self.groups[index].init()
    }

    pub fn view(&mut self) -> String {
        if self.state != State::Normal {
            return String::new();
        }
        let group = self.groups[self.current].view();
        self.theme.form_base.render(&group)
    }

    /// Asks the questions. Answers are in the fields' values afterwards, also
    /// after an error.
    pub fn run(&mut self) -> Result<(), Error> {
        if self.groups.is_empty() {
            return Ok(());
        }
        if self.accessible {
            return self
                .run_accessible(&mut io::stdout(), &mut Answers::Terminal)
                .map_err(|err| Error::Failed(err.to_string()));
        }
        let result = Program::new(&mut *self, tea::Output::Stderr).run();
        match result {
            _ if self.state == State::Aborted => Err(Error::UserAborted),
            Ok(()) => Ok(()),
            Err(tea::Error::Interrupted) => Err(Error::UserAborted),
            Err(tea::Error::Killed(_)) => Err(Error::Timeout),
            Err(tea::Error::Failed(message)) => Err(Error::Failed(message)),
        }
    }

    /// Asks every field in turn as lines of text, hidden groups included. A
    /// field that cannot be asked keeps its value.
    pub fn run_accessible(&mut self, out: &mut dyn Write, answers: &mut Answers) -> io::Result<()> {
        for group in &mut self.groups {
            for field in &mut group.fields {
                field.init();
                field.focus();
                // As in Go, a question that cannot be asked keeps its answer.
                let _ = field.run_accessible(out, answers);
                writeln!(out)?;
            }
        }
        Ok(())
    }
}

impl tea::Model for &mut Form {
    fn init(&mut self) -> Cmd {
        Form::init(self)
    }

    fn update(&mut self, msg: &Msg) -> Cmd {
        Form::update(self, msg)
    }

    fn view(&mut self) -> View {
        View {
            content: Form::view(self),
            report_focus: true,
            ..View::default()
        }
    }
}
