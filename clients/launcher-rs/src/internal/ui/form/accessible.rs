//! Questions asked as plain lines of text.

use std::io::{self, Read, Write};

/// `bufio.Scanner`, which the Go launcher reads with, takes this much at once
/// and gives up on longer lines than the limit.
const READ_SIZE: usize = 4096;
const LINE_LIMIT: usize = 64 * 1024;

/// Where answers come from.
pub struct Answers<'a> {
    reader: Box<dyn Read + 'a>,
    /// Whether a password can be read without showing it.
    terminal: bool,
}

impl<'a> Answers<'a> {
    pub fn terminal() -> Self {
        Answers {
            reader: Box::new(io::stdin()),
            terminal: true,
        }
    }

    #[cfg(test)]
    pub fn reader(reader: impl Read + 'a) -> Self {
        Answers {
            reader: Box::new(reader),
            terminal: false,
        }
    }
}

/// Reads lines for one question. What it read beyond the answer is lost with
/// it, so several answers in one pipe do not work; the Go launcher is the same.
struct Lines<'a, 'b> {
    answers: &'a mut Answers<'b>,
    buffer: Vec<u8>,
    ended: bool,
}

impl Lines<'_, '_> {
    fn next(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                return Some(line_text(&line[..end]));
            }
            if self.ended || self.buffer.len() >= LINE_LIMIT {
                let line = std::mem::take(&mut self.buffer);
                return (self.ended && !line.is_empty()).then(|| line_text(&line));
            }
            let mut chunk = [0; READ_SIZE];
            match self.answers.reader.read(&mut chunk) {
                Ok(0) => self.ended = true,
                Ok(count) => self.buffer.extend_from_slice(&chunk[..count]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                // A failed read ends the input like its end does.
                Err(_) => self.ended = true,
            }
        }
    }
}

fn line_text(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    String::from_utf8_lossy(line).into_owned()
}

type Check<'a> = &'a dyn Fn(&str) -> Result<(), String>;

/// Asks until the answer is valid. An empty answer means `default`, and so
/// does the end of the input.
pub fn prompt_string(
    out: &mut dyn Write,
    answers: &mut Answers,
    prompt: &str,
    default: &str,
    validate: Check,
) -> io::Result<String> {
    let mut lines = Lines {
        answers,
        buffer: Vec::new(),
        ended: false,
    };
    let mut answer = String::new();
    loop {
        write!(out, "{prompt}")?;
        out.flush()?;
        let Some(line) = lines.next() else {
            writeln!(out)?;
            break;
        };
        answer = line;
        match validate(&answer) {
            Ok(()) => break,
            Err(message) => writeln!(out, "{message}")?,
        }
    }
    Ok(match answer.trim() {
        "" => default.to_string(),
        answer => answer.to_string(),
    })
}

/// Asks for a number from `low` to `high`. Without a default, an empty answer
/// at the end of the input gives 0.
pub fn prompt_int(
    out: &mut dyn Write,
    answers: &mut Answers,
    prompt: &str,
    (low, high): (i64, i64),
    default: Option<i64>,
) -> io::Result<i64> {
    let validate = |text: &str| {
        if text.trim().is_empty() && default.is_some() {
            return Ok(());
        }
        match parse_int(text) {
            Some(number) if (low..=high).contains(&number) => Ok(()),
            _ if low == high => Err(format!("Invalid: must be {low}")),
            _ => Err(format!(
                "Invalid: must be a number between {low} and {high}"
            )),
        }
    };
    let fallback = default.map(|number| number.to_string()).unwrap_or_default();
    let answer = prompt_string(out, answers, prompt, &fallback, &validate)?;
    Ok(parse_int(&answer).unwrap_or(0))
}

/// Reads a number as strictly as Go does: no spaces around it.
fn parse_int(text: &str) -> Option<i64> {
    text.parse().ok()
}

pub fn prompt_bool(
    out: &mut dyn Write,
    answers: &mut Answers,
    prompt: &str,
    default: bool,
) -> io::Result<bool> {
    let validate = |text: &str| {
        if text.trim().is_empty() || parse_bool(text).is_some() {
            return Ok(());
        }
        Err("invalid input. please try again".to_string())
    };
    let fallback = if default { "y" } else { "N" };
    let answer = prompt_string(out, answers, prompt, fallback, &validate)?;
    Ok(parse_bool(&answer).unwrap_or(false))
}

fn parse_bool(text: &str) -> Option<bool> {
    match text.to_lowercase().as_str() {
        "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

/// Asks without showing what is typed, which only works on a terminal.
pub fn prompt_password(
    out: &mut dyn Write,
    answers: &mut Answers,
    prompt: &str,
    validate: Check,
) -> io::Result<String> {
    if !answers.terminal {
        return Err(io::Error::other("password asking needs a tty"));
    }
    loop {
        write!(out, "{prompt}")?;
        out.flush()?;
        let password = read_password()?;
        writeln!(out)?;
        match validate(&password) {
            Ok(()) => return Ok(password),
            Err(message) => writeln!(out, "{message}")?,
        }
    }
}

#[cfg(unix)]
fn read_password() -> io::Result<String> {
    use rustix::termios::{InputModes, LocalModes, OptionalActions, tcgetattr, tcsetattr};

    let stdin = io::stdin();
    let shown = tcgetattr(&stdin)?;
    let mut hidden = shown.clone();
    hidden.local_modes.remove(LocalModes::ECHO);
    hidden
        .local_modes
        .insert(LocalModes::ICANON | LocalModes::ISIG);
    hidden.input_modes.insert(InputModes::ICRNL);
    tcsetattr(&stdin, OptionalActions::Now, &hidden)?;
    let line = read_line_bytes();
    tcsetattr(&stdin, OptionalActions::Now, &shown)?;
    line
}

/// Reads byte by byte so that nothing after the line is taken.
#[cfg(unix)]
fn read_line_bytes() -> io::Result<String> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0];
        let count = match rustix::io::read(io::stdin(), &mut byte) {
            Err(rustix::io::Errno::INTR) => continue,
            result => result?,
        };
        match (count, byte[0]) {
            (0, _) if line.is_empty() => return Err(io::ErrorKind::UnexpectedEof.into()),
            (0, _) | (_, b'\n') => return Ok(String::from_utf8_lossy(&line).into_owned()),
            (_, 0x08) => {
                line.pop();
            }
            (_, byte) => line.push(byte),
        }
    }
}

#[cfg(not(unix))]
fn read_password() -> io::Result<String> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    enable_raw_mode()?;
    let mut line = String::new();
    let result = loop {
        let key = match read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => key,
            Ok(_) => continue,
            Err(err) => break Err(err),
        };
        match key.code {
            KeyCode::Enter => break Ok(line),
            KeyCode::Backspace => {
                line.pop();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                break Err(io::ErrorKind::Interrupted.into());
            }
            KeyCode::Char(c) => line.push(c),
            _ => {}
        }
    };
    disable_raw_mode()?;
    result
}
