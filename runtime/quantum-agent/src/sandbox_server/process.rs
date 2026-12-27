//! Child processes, as Python's `subprocess.run` runs them for the daemon.

use std::ffi::OsString;
use std::fmt;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::python_file::{os_fail, universal_newlines};
use crate::python_value::python_repr_str as str_repr;

/// Longest wait, so that a huge requested timeout stays a valid `Duration`.
const MAX_WAIT_SECONDS: f64 = 1e9;

/// Failures the daemon tells apart. The variants follow the Python exception
/// each handler catches.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum KernelError {
    /// `RuntimeError`, which is what a failed tmux command raises.
    Runtime(String),
    /// `OSError`.
    Os(String),
    /// `subprocess.TimeoutExpired`.
    Timeout(String),
    /// Anything no handler catches; the request fails with status 500.
    Other(String),
}

impl fmt::Display for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(text) | Self::Os(text) | Self::Timeout(text) | Self::Other(text) => {
                formatter.write_str(text)
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Finished {
    pub(super) code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

/// Python's `returncode`: a signal shows as its negative number.
pub(crate) fn return_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .signal()
        .map_or_else(|| status.code().unwrap_or(-1), |signal| -signal)
}

fn decode(bytes: &[u8]) -> String {
    universal_newlines(&String::from_utf8_lossy(bytes))
}

fn os_error(error: &std::io::Error, path: &str) -> KernelError {
    match os_fail(error, Path::new(path)) {
        Fail::Py(_, text) if error.raw_os_error().is_some() => KernelError::Os(text),
        _ => KernelError::Other("embedded null byte".into()),
    }
}

/// Feeds stdin and drains both outputs until they close, then reaps.
async fn communicate(child: &mut Child, stdin: Option<&[u8]>) -> std::io::Result<Finished> {
    let (input, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let feed = async {
        if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
            match pipe.write_all(bytes).await {
                // A command may exit without reading its input.
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                written => written,
            }
        } else {
            Ok(())
        }
    };
    let drain = |pipe| async move {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let mut pipe: std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>> = pipe;
            pipe.read_to_end(&mut bytes).await?;
        }
        std::io::Result::Ok(bytes)
    };
    let (fed, out, err) = tokio::join!(
        feed,
        drain(stdout.map(|pipe| Box::pin(pipe) as _)),
        drain(stderr.map(|pipe| Box::pin(pipe) as _)),
    );
    fed?;
    let (out, err) = (out?, err?);
    let status = child.wait().await?;
    Ok(Finished {
        code: return_code(status),
        stdout: decode(&out),
        stderr: decode(&err),
    })
}

/// The variable that gives children a UTF-8 locale where this process has only
/// the plain `C` one. Python sets it at its own start (PEP 538); without it, tmux
/// garbles its output.
pub(crate) fn utf8_locale(
    variable: impl Fn(&str) -> Option<OsString>,
) -> Option<(&'static str, &'static str)> {
    let given = |name| variable(name).filter(|value| !value.is_empty());
    let plain = given("LC_ALL").is_none()
        && given("LC_CTYPE")
            .or_else(|| given("LANG"))
            .is_none_or(|locale| locale == "C" || locale == "POSIX");
    plain.then_some(("LC_CTYPE", "C.UTF-8"))
}

/// Runs `argv` without a shell and captures its output. When `timeout` passes,
/// the child itself is killed and reaped; like Python, its descendants are not.
pub(super) async fn run(
    argv: &[&str],
    stdin: Option<&[u8]>,
    timeout: f64,
) -> Result<Finished, KernelError> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| KernelError::Other("empty command".into()))?;
    let mut command = Command::new(program);
    close_other_files(command.as_std_mut());
    let mut child = command
        .args(args)
        .envs(utf8_locale(|name| std::env::var_os(name)))
        .stdin(stdin.map_or_else(Stdio::inherit, |_| Stdio::piped()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| os_error(&error, program))?;
    let limit = Duration::from_secs_f64(timeout.clamp(0.0, MAX_WAIT_SECONDS));
    let finished = if timeout > 0.0 {
        tokio::time::timeout(limit, communicate(&mut child, stdin))
            .await
            .ok()
    } else {
        // No time at all: even a command that is done at once has timed out.
        None
    };
    match finished {
        Some(finished) => finished.map_err(|error| os_error(&error, program)),
        None => {
            child
                .kill()
                .await
                .map_err(|error| os_error(&error, program))?;
            let shown: Vec<_> = argv.iter().map(|arg| str_repr(arg)).collect();
            Err(KernelError::Timeout(format!(
                "Command '[{}]' timed out after {timeout} seconds",
                shown.join(", ")
            )))
        }
    }
}

/// Keeps this process's other open files from the child, as Python's
/// `close_fds=True` does. Rust marks the files it opens itself, but not those
/// that this process was started with.
pub(crate) fn close_other_files(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure makes only raw system calls on a stack buffer, so it
    // neither allocates nor takes a lock between fork and exec.
    unsafe {
        command.pre_exec(|| close_on_exec().map_err(Into::into));
    }
}

/// Marks every file above stderr. They are not closed here, because the standard
/// library still reports a failed exec through one of them.
fn close_on_exec() -> rustix::io::Result<()> {
    use rustix::fs::{Mode, OFlags, RawDir, open};
    use rustix::io::{FdFlags, fcntl_setfd};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let folder = open(c"/proc/self/fd", flags, Mode::empty())?;
    let mut buffer = [std::mem::MaybeUninit::uninit(); 2048];
    let mut entries = RawDir::new(&folder, &mut buffer);
    while let Some(entry) = entries.next() {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        let number = name.iter().try_fold(0, |number: i32, digit| {
            let digit = digit.checked_sub(b'0').filter(|digit| *digit < 10)?;
            number.checked_mul(10)?.checked_add(digit.into())
        });
        if let Some(number) = number.filter(|number| *number > 2) {
            // SAFETY: the directory has just listed this descriptor as open, and
            // the forked child has no other thread that could close it.
            let file = unsafe { BorrowedFd::borrow_raw(number) };
            fcntl_setfd(file, FdFlags::CLOEXEC)?;
        }
    }
    Ok(())
}

/// Makes the child the leader of its own session, as Python's
/// `start_new_session=True` does.
pub(crate) fn start_new_session(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid is async-signal-safe, and the closure neither allocates
    // nor touches memory shared with the parent.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
}
