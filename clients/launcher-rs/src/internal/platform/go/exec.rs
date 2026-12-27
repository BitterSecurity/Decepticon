//! `os/exec`: children with Go's lookup rules, environment handling and errors.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{Context, Error, ErrorKind, Result, errno_text};

const POLL: Duration = Duration::from_millis(5);

/// Where a child's output goes. `Null` is what a nil writer means in Go.
#[derive(Default)]
pub enum Stream {
    #[default]
    Null,
    Inherit,
    Writer(Box<dyn Write + Send>),
}

#[derive(Default)]
enum Input {
    #[default]
    Null,
    Inherit,
    Bytes(Vec<u8>),
}

impl Input {
    fn stdio(&self) -> Stdio {
        match self {
            Self::Null => Stdio::null(),
            Self::Inherit => Stdio::inherit(),
            Self::Bytes(_) => Stdio::piped(),
        }
    }
}

/// What a finished child printed, and how it ended.
#[derive(Debug, Clone)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub result: Result<()>,
}

impl Output {
    /// `ExitError.Stderr`: the start and the end of a long error output.
    pub fn exit_stderr(&self) -> String {
        const KEPT: usize = 32 << 10;
        let text = &self.stderr;
        if text.len() <= 2 * KEPT {
            return String::from_utf8_lossy(text).into_owned();
        }
        let (start, end) = (&text[..KEPT], &text[text.len() - KEPT..]);
        format!(
            "{}\n... omitting {} bytes ...\n{}",
            String::from_utf8_lossy(start),
            text.len() - 2 * KEPT,
            String::from_utf8_lossy(end)
        )
    }
}

pub struct Command {
    name: String,
    args: Vec<String>,
    env: Option<Vec<String>>,
    dir: Option<PathBuf>,
    stdin: Input,
    stdout: Stream,
    stderr: Stream,
    wait_delay: Option<Duration>,
}

impl Command {
    pub fn new<S: AsRef<str>>(name: impl Into<String>, args: &[S]) -> Self {
        Self {
            name: name.into(),
            args: args.iter().map(|arg| arg.as_ref().to_string()).collect(),
            env: None,
            dir: None,
            stdin: Input::default(),
            stdout: Stream::default(),
            stderr: Stream::default(),
            wait_delay: None,
        }
    }

    /// The child's whole environment; the last value of a repeated key wins.
    pub fn env(mut self, env: Vec<String>) -> Self {
        self.env = Some(env);
        self
    }

    /// The child's working directory.
    pub fn dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.dir = Some(dir.into());
        self
    }

    pub fn stdin_inherit(mut self) -> Self {
        self.stdin = Input::Inherit;
        self
    }

    pub fn stdin_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Input::Bytes(bytes.into());
        self
    }

    pub fn stdout(mut self, stream: Stream) -> Self {
        self.stdout = stream;
        self
    }

    pub fn stderr(mut self, stream: Stream) -> Self {
        self.stderr = stream;
        self
    }

    /// `WaitDelay`: how long to wait for output after the child ended, because
    /// a process that the child started can keep its pipes open.
    pub fn wait_delay(mut self, delay: Duration) -> Self {
        self.wait_delay = Some(delay);
        self
    }

    /// The child reads and writes the launcher's own terminal.
    pub fn inherit(self) -> Self {
        self.stdin_inherit()
            .stdout(Stream::Inherit)
            .stderr(Stream::Inherit)
    }

    pub fn run(self, ctx: &Context) -> Result<()> {
        let path = resolve(&self.name)?;
        ctx.check()?;
        let mut command = self.prepare(&path);
        let (stdin, stdout, stderr) = (self.stdin, self.stdout, self.stderr);
        command
            .stdin(stdin.stdio())
            .stdout(stdio(&stdout))
            .stderr(stdio(&stderr));
        let mut child = command.spawn().map_err(|err| start_error(&path, &err))?;
        let mut copies = Vec::new();
        copies.extend(feed(&mut child, stdin));
        copies.extend(copy(child.stdout.take(), stdout));
        copies.extend(copy(child.stderr.take(), stderr));
        let status = wait(&mut child, ctx);
        let copied = match self.wait_delay {
            Some(delay) => join_within(copies, delay),
            None => join(copies),
        };
        exit_result(&status?)?;
        copied
    }

    /// `cmd.Start()` without a later wait: the child outlives the launcher.
    pub fn start(self) -> Result<()> {
        let path = resolve(&self.name)?;
        let mut command = self.prepare(&path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
            .spawn()
            .map(drop)
            .map_err(|err| start_error(&path, &err))
    }

    /// `cmd.Output()`, keeping what the child printed before it failed.
    pub fn output(self, ctx: &Context) -> Output {
        let (out, err) = (Shared::default(), Shared::default());
        let command = self
            .stdout(Stream::Writer(Box::new(out.clone())))
            .stderr(Stream::Writer(Box::new(err.clone())));
        let result = command.run(ctx);
        Output {
            stdout: out.take(),
            stderr: err.take(),
            result,
        }
    }

    /// `cmd.CombinedOutput()`: both streams share one pipe, so their order holds.
    pub fn combined_output(self, ctx: &Context) -> Output {
        let mut stdout = Vec::new();
        let result = self.run_combined(ctx, &mut stdout);
        Output {
            stdout,
            stderr: Vec::new(),
            result,
        }
    }

    fn run_combined(self, ctx: &Context, output: &mut Vec<u8>) -> Result<()> {
        let path = resolve(&self.name)?;
        ctx.check()?;
        let pipe_error = |err: io::Error| Error::new(format!("pipe: {}", errno_text(&err)));
        let (mut reader, writer) = io::pipe().map_err(pipe_error)?;
        let mut command = self.prepare(&path);
        command
            .stdin(self.stdin.stdio())
            .stdout(writer.try_clone().map_err(pipe_error)?)
            .stderr(writer);
        let mut child = command.spawn().map_err(|err| start_error(&path, &err))?;
        // The builder still owns the write ends; the reader would never finish.
        drop(command);
        let fed = feed(&mut child, self.stdin);
        let copy = std::thread::spawn(move || {
            let mut data = Vec::new();
            reader.read_to_end(&mut data).map(|_| data)
        });
        let status = wait(&mut child, ctx);
        let copied = copy
            .join()
            .map_err(|_| Error::new("output reader stopped"))?;
        let failure = copied
            .map(|data| *output = data)
            .map_err(|err| Error::new(errno_text(&err)));
        let fed = join(fed.into_iter().collect());
        exit_result(&status?)?;
        failure.and(fed)
    }

    fn prepare(&self, path: &Path) -> std::process::Command {
        let mut command = std::process::Command::new(path);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::arg0(&mut command, &self.name);
        command.args(&self.args);
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        if let Some(env) = &self.env {
            command.env_clear();
            command.envs(undecodable_env());
            command.envs(env.iter().filter_map(|pair| split_pair(pair)));
        }
        command
    }
}

fn split_pair(pair: &str) -> Option<(&str, &str)> {
    pair.split_once('=').filter(|(key, _)| !key.is_empty())
}

fn undecodable_env() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(|(key, value)| key.to_str().is_none() || value.to_str().is_none())
}

fn stdio(stream: &Stream) -> Stdio {
    match stream {
        Stream::Null => Stdio::null(),
        Stream::Inherit => Stdio::inherit(),
        Stream::Writer(_) => Stdio::piped(),
    }
}

type Copy = JoinHandle<io::Result<()>>;

fn copy(source: Option<impl Read + Send + 'static>, stream: Stream) -> Option<Copy> {
    let (Some(mut source), Stream::Writer(mut writer)) = (source, stream) else {
        return None;
    };
    Some(std::thread::spawn(move || {
        let mut chunk = [0_u8; 32 * 1024];
        loop {
            match source.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Ok(count) => writer.write_all(&chunk[..count])?,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
    }))
}

fn feed(child: &mut Child, stdin: Input) -> Option<Copy> {
    let (Input::Bytes(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) else {
        return None;
    };
    Some(std::thread::spawn(move || match pipe.write_all(&bytes) {
        // A child that exits without reading its input is not a failure.
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => Err(err),
        _ => Ok(()),
    }))
}

fn join(copies: Vec<Copy>) -> Result<()> {
    let mut first = Ok(());
    for copy in copies {
        let done = match copy.join() {
            Ok(done) => done.map_err(|err| Error::new(errno_text(&err))),
            Err(_) => Err(Error::new("output writer stopped")),
        };
        first = first.and(done);
    }
    first
}

/// Leaves copies that are still blocked to end when their pipe closes.
fn join_within(copies: Vec<Copy>, delay: Duration) -> Result<()> {
    let deadline = Instant::now() + delay;
    while copies.iter().any(|copy| !copy.is_finished()) {
        if Instant::now() >= deadline {
            let message = "exec: WaitDelay expired before I/O complete";
            return Err(Error::new(message));
        }
        std::thread::sleep(POLL);
    }
    join(copies)
}

fn wait(child: &mut Child, ctx: &Context) -> Result<ExitStatus> {
    let failed = |err: io::Error| Error::new(format!("wait: {}", errno_text(&err)));
    if !ctx.can_end() {
        return child.wait().map_err(failed);
    }
    loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            return Ok(status);
        }
        if ctx.err().is_some() {
            child.kill().map_err(failed)?;
            return child.wait().map_err(failed);
        }
        std::thread::sleep(POLL);
    }
}

fn exit_result(status: &ExitStatus) -> Result<()> {
    if status.success() {
        return Ok(());
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(status) {
        let core = std::os::unix::process::ExitStatusExt::core_dumped(status);
        let suffix = if core { " (core dumped)" } else { "" };
        let message = format!("signal: {}{suffix}", signal_name(signal));
        return Err(Error::with_kind(ErrorKind::Exit(-1), message));
    }
    let code = status.code().unwrap_or(-1);
    Err(Error::with_kind(
        ErrorKind::Exit(code),
        format!("exit status {code}"),
    ))
}

#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "hangup",
        2 => "interrupt",
        3 => "quit",
        4 => "illegal instruction",
        6 => "aborted",
        8 => "floating point exception",
        9 => "killed",
        11 => "segmentation fault",
        13 => "broken pipe",
        14 => "alarm clock",
        15 => "terminated",
        other => return format!("signal {other}"),
    };
    name.to_string()
}

fn start_error(path: &Path, err: &io::Error) -> Error {
    let kind = match err.kind() {
        io::ErrorKind::NotFound => ErrorKind::NotFound,
        _ => ErrorKind::Other,
    };
    let message = format!("fork/exec {}: {}", path.display(), errno_text(err));
    Error::with_kind(kind, message)
}

/// `exec.Command` searches only for bare names; a path is tried as it is.
fn resolve(name: &str) -> Result<PathBuf> {
    if has_separator(name) && !cfg!(windows) {
        return Ok(PathBuf::from(name));
    }
    look_path(name)
}

/// `exec.LookPath`: the launcher's own `PATH`, not the child's.
pub fn look_path(name: &str) -> Result<PathBuf> {
    let fail = |kind, reason: &str| {
        let quoted = super::quote(name);
        Err(Error::with_kind(kind, format!("exec: {quoted}: {reason}")))
    };
    if has_separator(name) {
        return match executable(Path::new(name)) {
            Ok(path) => Ok(path),
            Err(err) => {
                let err = Error::file("stat", Path::new(name), &err);
                fail(err.kind(), &err.to_string())
            }
        };
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        // Go refuses to run something it found only through a relative entry.
        let relative = !dir.is_absolute();
        let dir = if dir.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            dir
        };
        match executable(&dir.join(name)) {
            Ok(_) if relative => {
                let reason = "cannot run executable found relative to current directory";
                return fail(ErrorKind::Other, reason);
            }
            Ok(found) => return Ok(found),
            Err(_) => {}
        }
    }
    let variable = if cfg!(windows) { "%PATH%" } else { "$PATH" };
    let reason = format!("executable file not found in {variable}");
    fail(ErrorKind::NotFound, &reason)
}

fn has_separator(name: &str) -> bool {
    name.contains('/') || cfg!(windows) && name.contains(['\\', ':'])
}

#[cfg(unix)]
fn executable(path: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let info = std::fs::metadata(path)?;
    if info.is_dir() {
        return Err(io::Error::from(io::ErrorKind::IsADirectory));
    }
    if info.permissions().mode() & 0o111 == 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(path.to_path_buf())
}

#[cfg(not(unix))]
fn executable(path: &Path) -> io::Result<PathBuf> {
    if path.extension().is_some() && path.is_file() {
        return Ok(path.to_path_buf());
    }
    let extensions = std::env::var("PATHEXT")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ".com;.exe;.bat;.cmd".to_string());
    for extension in extensions.split(';').filter(|part| !part.is_empty()) {
        let mut candidate = path.as_os_str().to_os_string();
        if !extension.starts_with('.') {
            candidate.push(".");
        }
        candidate.push(extension.to_lowercase());
        let candidate = PathBuf::from(candidate);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(io::Error::from(io::ErrorKind::NotFound))
}

/// A writer whose bytes the parent collects after the child ends.
#[derive(Debug, Clone, Default)]
struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.lock())
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.lock().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
