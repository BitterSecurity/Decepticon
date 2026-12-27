use std::convert::Infallible;
use std::process::Command;

use crate::internal::platform::go::{self, Error, Result, errno_text};

/// Continues the user's command in the launcher that an update just installed.
/// It returns only if that fails.
pub(super) fn reexec_self() -> Result<Infallible> {
    let path = go::executable().map_err(|err| err.wrap("get executable path"))?;
    let mut args = std::env::args_os();
    let name = args.next().unwrap_or_else(|| path.clone().into_os_string());
    let mut command = Command::new(&path);
    command.args(args);
    let (action, err) = become_child(command, &name);
    let path = path.display();
    Err(Error::new(format!("{action} {path}: {}", errno_text(&err))))
}

#[cfg(unix)]
pub(super) fn become_child(
    mut command: Command,
    name: &std::ffi::OsStr,
) -> (&'static str, std::io::Error) {
    use std::os::unix::process::CommandExt;
    ("exec", command.arg0(name).exec())
}

/// Windows cannot replace a process, so this one waits and passes on the exit
/// code.
#[cfg(not(unix))]
pub(super) fn become_child(
    mut command: Command,
    _name: &std::ffi::OsStr,
) -> (&'static str, std::io::Error) {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(-1)),
        Err(err) => ("spawn", err),
    }
}
