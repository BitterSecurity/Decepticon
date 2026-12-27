//! Go standard library behaviour the launcher's messages and files depend on:
//! error text, environment lookup, line scanning and file helpers.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod context;
mod exec;
mod path;
mod stdio;

pub use context::{CancelFlag, Context};
pub use exec::{Command, Output, Stream, look_path};
pub use path::{clean, join};
pub use stdio::{Standard, stderr, stdout};

/// What a caller may need to know about an error besides its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Other,
    NotFound,
    DeadlineExceeded,
    Canceled,
    /// A child process ended with this status (-1 when a signal ended it).
    Exit(i32),
}

/// An error whose text matches what the Go launcher printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
    kind: ErrorKind,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self::with_kind(ErrorKind::Other, message)
    }

    pub fn with_kind(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind,
        }
    }

    /// `fmt.Errorf("<prefix>: %w", err)`: new text, same kind.
    pub fn wrap(&self, prefix: impl fmt::Display) -> Self {
        Self::with_kind(self.kind, format!("{prefix}: {}", self.message))
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn is_not_found(&self) -> bool {
        self.kind == ErrorKind::NotFound
    }

    pub fn exit_code(&self) -> Option<i32> {
        match self.kind {
            ErrorKind::Exit(code) => Some(code),
            _ => None,
        }
    }

    /// The text Go gives a failed file operation: `open /x: no such file or directory`.
    pub fn file(op: &str, path: &Path, err: &io::Error) -> Self {
        let kind = match err.kind() {
            io::ErrorKind::NotFound => ErrorKind::NotFound,
            _ => ErrorKind::Other,
        };
        Self::with_kind(
            kind,
            format!("{op} {}: {}", path.display(), errno_text(err)),
        )
    }

    /// The text for an operation on two paths: `rename /a /b: permission denied`.
    pub fn link(op: &str, from: &Path, to: &Path, err: &io::Error) -> Self {
        Self::file(&format!("{op} {}", from.display()), to, err)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

/// An operating-system error as Go words it: no `(os error N)` suffix, and a
/// lower-case first letter on Unix.
pub fn errno_text(err: &io::Error) -> String {
    let text = err.to_string();
    let text = match text.rfind(" (os error ") {
        Some(at) if err.raw_os_error().is_some() => &text[..at],
        _ => return text,
    };
    if cfg!(windows) {
        return text.to_string();
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn read_file(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let path = path.as_ref();
    let mut file = std::fs::File::open(path).map_err(|err| Error::file("open", path, &err))?;
    let mut data = Vec::new();
    io::Read::read_to_end(&mut file, &mut data).map_err(|err| Error::file("read", path, &err))?;
    Ok(data)
}

/// `os.Rename`.
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    std::fs::rename(from, to).map_err(|err| Error::link("rename", from, to, &err))
}

/// `os.WriteFile`: truncates an existing file and keeps its mode.
pub fn write_file(path: impl AsRef<Path>, data: &[u8], mode: u32) -> Result<()> {
    let path = path.as_ref();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    set_create_mode(&mut options, mode);
    let mut file = options
        .open(path)
        .map_err(|err| Error::file("open", path, &err))?;
    file.write_all(data)
        .map_err(|err| Error::file("write", path, &err))
}

#[cfg(unix)]
pub fn set_create_mode(options: &mut std::fs::OpenOptions, mode: u32) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(mode);
}

#[cfg(not(unix))]
pub fn set_create_mode(_options: &mut std::fs::OpenOptions, _mode: u32) {}

/// Errors name the directory that could not be made, which may be a parent.
pub fn mkdir_all(path: impl AsRef<Path>, mode: u32) -> Result<()> {
    let path = path.as_ref();
    if let Ok(info) = std::fs::metadata(path) {
        if info.is_dir() {
            return Ok(());
        }
        let err = io::Error::from(io::ErrorKind::NotADirectory);
        return Err(Error::file("mkdir", path, &err));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        mkdir_all(parent, mode)?;
    }
    match create_dir(path, mode) {
        Err(err) if !std::fs::symlink_metadata(path).is_ok_and(|info| info.is_dir()) => {
            Err(Error::file("mkdir", path, &err))
        }
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn create_dir(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(mode).create(path)
}

#[cfg(not(unix))]
fn create_dir(path: &Path, _mode: u32) -> io::Result<()> {
    std::fs::create_dir(path)
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    std::fs::metadata(path).is_ok()
}

/// `os.UserHomeDir`: only the environment decides.
pub fn user_home_dir() -> Result<PathBuf> {
    let (name, shown) = if cfg!(windows) {
        ("USERPROFILE", "%userprofile%")
    } else {
        ("HOME", "$HOME")
    };
    match std::env::var_os(name) {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home)),
        _ => Err(Error::new(format!("{shown} is not defined"))),
    }
}

/// `os.Executable`: also after an update replaced the running file, which
/// Linux then reports as deleted.
pub fn executable() -> Result<PathBuf> {
    let path = std::env::current_exe().map_err(|err| Error::new(errno_text(&err)))?;
    let original = path
        .to_str()
        .and_then(|path| path.strip_suffix(" (deleted)"));
    match original {
        Some(original) if cfg!(target_os = "linux") => Ok(PathBuf::from(original)),
        _ => Ok(path),
    }
}

/// `os.Getenv`: unset and empty look the same.
pub fn getenv(name: &str) -> String {
    std::env::var_os(name)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `os.Environ` as `KEY=value` strings. Variables that are not UTF-8 are left
/// out here; [`Command`] still hands them to children unchanged.
pub fn environ() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some(format!("{}={}", key.to_str()?, value.to_str()?)))
        .collect()
}

pub fn setenv(name: &str, value: &str) {
    // SAFETY: the launcher changes its environment only from the main thread,
    // before starting the children that read it; tests hold `testenv`'s lock.
    unsafe { std::env::set_var(name, value) }
}

pub fn unsetenv(name: &str) {
    // SAFETY: as for `setenv`.
    unsafe { std::env::remove_var(name) }
}

/// `strconv.ParseBool` with errors read as false.
pub fn parse_bool(value: &str) -> bool {
    matches!(value, "1" | "t" | "T" | "true" | "TRUE" | "True")
}

/// `%q`.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_ascii() || is_print(c) => out.push(c),
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push('"');
    out
}

/// Combining marks print in Go although Rust's debug form escapes them.
fn is_print(c: char) -> bool {
    c.escape_debug().count() == 1
        || unicode_width::UnicodeWidthChar::width(c) == Some(0)
            && {
                !c.is_control()
                    && !matches!(c as u32, 0x00ad | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0xfeff)
            }
}

/// `bufio.Scanner` over a whole input: lines without their `\n` or `\r\n`,
/// and an error for a line that does not fit its 64 KiB buffer.
pub fn scan_lines(data: &[u8]) -> Result<Vec<&[u8]>> {
    const MAX_TOKEN: usize = 64 * 1024;
    let mut lines: Vec<&[u8]> = data.split(|byte| *byte == b'\n').collect();
    if lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    if lines.iter().any(|line| line.len() >= MAX_TOKEN) {
        return Err(Error::new("bufio.Scanner: token too long"));
    }
    Ok(lines
        .into_iter()
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect())
}

/// `os.CreateTemp`: a new file only its owner can read, whose name replaces
/// `*` with a random number. Dropping it removes the file.
pub fn create_temp(dir: &Path, pattern: &str) -> Result<tempfile::NamedTempFile> {
    let (prefix, suffix) = pattern.rsplit_once('*').unwrap_or((pattern, ""));
    let mut attempts = 0;
    loop {
        let mut number = [0_u8; 4];
        random_bytes(&mut number)?;
        let path = dir.join(format!("{prefix}{}{suffix}", u32::from_ne_bytes(number)));
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        set_create_mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(file) => {
                let path = tempfile::TempPath::try_from_path(&path)
                    .map_err(|err| Error::file("open", &path, &err))?;
                return Ok(tempfile::NamedTempFile::from_parts(file, path));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempts < 10_000 => {
                attempts += 1;
            }
            Err(err) => return Err(Error::file("open", &path, &err)),
        }
    }
}

/// For comparing as `strings.EqualFold` does.
pub fn fold(text: &str) -> String {
    // A mapping to several characters is no simple folding.
    fn single(c: char, mut mapped: impl ExactSizeIterator<Item = char>) -> char {
        let first = mapped.next().filter(|_| mapped.len() == 0);
        first.unwrap_or(c)
    }
    let upper = text.chars().map(|c| single(c, c.to_uppercase()));
    upper.map(|c| single(c, c.to_lowercase())).collect()
}

/// Random bytes from the operating system.
pub fn random_bytes(buffer: &mut [u8]) -> Result<()> {
    getrandom::fill(buffer).map_err(|err| Error::new(err.to_string()))
}

pub fn random_hex(byte_length: usize) -> Result<String> {
    let mut value = vec![0_u8; byte_length];
    random_bytes(&mut value)?;
    Ok(hex(&value))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Time left before `deadline`, never negative.
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

#[cfg(test)]
mod tests;
