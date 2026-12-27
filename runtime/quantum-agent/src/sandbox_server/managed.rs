//! Fixed startup of the daemon inside an admitted workload.
//!
//! Standard input carries the approved scope. It is published in the workspace
//! for the agent to read; it authorizes nothing. A running daemon is reused only
//! when the recorded process is still the same one.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, Stat, flock, fstat, mkdirat, open, openat,
    renameat, statat, unlinkat,
};
use rustix::io::Errno;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::app::Config;
use super::process::{close_other_files, start_new_session};
use super::workspace::WORKSPACE_ROOT;
use super::{decode_base64_strict, log_line};
use crate::python_json::dumps;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const STATE: &str = "/tmp/decepticon-session";
const HOST: &str = "127.0.0.1";
const PORT: u16 = 9999;
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const SCOPE: &str = "roe.json";
const IDENTITY: &str = "daemon.pid";
const FOLDER: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

type Outcome<T> = Result<T, String>;

fn shown(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Start time of a live process, which tells it from a later one with its PID.
pub(crate) fn process_identity(pid: u32) -> Option<String> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    let fields: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    match *fields.first()? {
        "Z" | "X" => None,
        _ => fields.get(19).map(|start| (*start).to_owned()),
    }
}

fn same_file(a: &Stat, b: &Stat) -> bool {
    let key = |info: &Stat| {
        (
            (info.st_dev, info.st_ino, info.st_uid, info.st_mode),
            (info.st_nlink, info.st_size),
            (info.st_mtime, info.st_mtime_nsec),
            (info.st_ctime, info.st_ctime_nsec),
        )
    };
    key(a) == key(b)
}

/// Whether root has already published exactly this scope, read-only. Such a
/// file stays as it is.
fn scope_is_published(plan: BorrowedFd<'_>, content: &[u8]) -> Outcome<bool> {
    let before = match statat(plan, SCOPE, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(false),
        info => info.map_err(shown)?,
    };
    let protected = FileType::from_raw_mode(before.st_mode) == FileType::RegularFile
        && before.st_uid == 0
        && before.st_mode & 0o7777 == 0o444
        && before.st_nlink == 1
        && usize::try_from(before.st_size) == Ok(content.len());
    if !protected {
        return Ok(false);
    }
    let unchanged = |info: Stat| {
        let message = "Published scope changed during verification";
        same_file(&before, &info)
            .then_some(())
            .ok_or_else(|| message.to_owned())
    };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut file = File::from(openat(plan, SCOPE, flags, Mode::empty()).map_err(shown)?);
    unchanged(fstat(&file).map_err(shown)?)?;
    let mut actual = Vec::new();
    (&mut file)
        .take(content.len() as u64 + 1)
        .read_to_end(&mut actual)
        .map_err(shown)?;
    if actual != content {
        return Ok(false);
    }
    unchanged(fstat(&file).map_err(shown)?)?;
    unchanged(statat(plan, SCOPE, AtFlags::SYMLINK_NOFOLLOW).map_err(shown)?)?;
    Ok(true)
}

/// Writes a new file and moves it over `name`, so no reader sees a part of it.
fn replace_file(
    folder: BorrowedFd<'_>,
    prefix: &str,
    name: &str,
    mode: Mode,
    content: &[u8],
) -> Outcome<()> {
    let pending = format!("{prefix}{}", Uuid::new_v4().simple());
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = File::from(openat(folder, &pending, flags, mode).map_err(shown)?);
    let replaced = file
        .write_all(content)
        .and_then(|()| file.sync_all())
        .map_err(shown)
        .and_then(|()| renameat(folder, &pending, folder, name).map_err(shown))
        .and_then(|()| rustix::fs::fsync(folder).map_err(shown));
    match unlinkat(folder, &pending, AtFlags::empty()) {
        // The move has already used it up.
        Ok(()) | Err(Errno::NOENT) => replaced,
        Err(error) => replaced.and(Err(shown(error))),
    }
}

/// Keeps an identical protected scope, or replaces `plan/roe.json` at once.
fn restore_scope(root: &Path, content: &[u8]) -> Outcome<()> {
    let root = open(root, FOLDER, Mode::empty()).map_err(shown)?;
    match mkdirat(&root, "plan", Mode::from_raw_mode(0o755)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(shown(error)),
    }
    let plan = openat(&root, "plan", FOLDER, Mode::empty()).map_err(shown)?;
    if scope_is_published(plan.as_fd(), content)? {
        return Ok(());
    }
    replace_file(plan.as_fd(), ".roe-", SCOPE, Mode::RUSR, content)
}

/// The scope in `message`, once its checksum and shape are right.
fn approved_scope(message: &Value) -> Outcome<Vec<u8>> {
    let fields = message
        .as_object()
        .ok_or("Scope startup message must be an object")?;
    let field = |name| fields.get(name).and_then(Value::as_str);
    let (Some(encoded), Some(digest), 2) = (field("roe_b64"), field("roe_sha256"), fields.len())
    else {
        return Err("Only a fixed approved scope payload is accepted".into());
    };
    let content = decode_base64_strict(encoded).ok_or("Approved scope is not base64")?;
    if content.len() > MAX_BYTES || format!("{:x}", Sha256::digest(&content)) != digest {
        return Err("Approved scope checksum mismatch".into());
    }
    match serde_json::from_slice(&content).map_err(shown)? {
        Value::Object(_) => Ok(content),
        _ => Err("Approved scope must be a JSON object".into()),
    }
}

/// The recorded daemon, if exactly that process still runs.
fn running_daemon(state: BorrowedFd<'_>) -> Outcome<Option<Value>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = match openat(state, IDENTITY, flags, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(None),
        file => File::from(file.map_err(shown)?),
    };
    let mut recorded = Vec::new();
    file.take(128).read_to_end(&mut recorded).map_err(shown)?;
    let recorded: Value = serde_json::from_slice(&recorded).map_err(shown)?;
    let (Some(pid), Some(start)) = (recorded.get("pid"), recorded.get("start")) else {
        return Err("Recorded daemon identity is incomplete".into());
    };
    let live = pid
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 1)
        .and_then(process_identity);
    Ok((live.is_some() && live.as_deref() == start.as_str())
        .then(|| json!({"pid": pid, "start": start, "reused": true})))
}

/// Program and arguments that start the daemon, and its environment.
struct Launch {
    program: PathBuf,
    args: Vec<OsString>,
}

impl Launch {
    fn this_program() -> Outcome<Self> {
        Ok(Self {
            program: std::env::current_exe().map_err(shown)?,
            args: vec!["managed-serve".into()],
        })
    }

    fn spawn(&self, root: &Path, log: OwnedFd) -> std::io::Result<Child> {
        let errors = log.try_clone()?;
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(root)
            .envs([
                ("SANDBOX_ROOT_DIR", WORKSPACE_ROOT.to_owned()),
                ("SANDBOX_DAEMON_HOST", HOST.to_owned()),
                ("SANDBOX_DAEMON_PORT", PORT.to_string()),
                ("DECEPTICON_MANAGED_SESSION", "1".to_owned()),
                ("HOME", WORKSPACE_ROOT.to_owned()),
                ("SHELL", "/bin/bash".to_owned()),
            ])
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(errors);
        close_other_files(&mut command);
        start_new_session(&mut command);
        command.spawn()
    }
}

/// Stops a daemon that this call has just started and no request has used.
fn stop_unused(child: &mut Child) -> std::io::Result<()> {
    if let Some(pid) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        match rustix::process::kill_process(pid, rustix::process::Signal::TERM) {
            Ok(()) | Err(Errno::SRCH) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill()?;
    child.wait().map(drop)
}

fn record_daemon(state: BorrowedFd<'_>, pid: u32) -> Outcome<String> {
    let start = process_identity(pid)
        .ok_or("Session daemon exited before startup identity was recorded")?;
    let identity = dumps(&json!({"pid": pid, "start": start}));
    let mode = Mode::RUSR | Mode::WUSR;
    replace_file(state, ".pid-", IDENTITY, mode, identity.as_bytes())?;
    Ok(start)
}

fn start_daemon(root: &Path, state: BorrowedFd<'_>, launch: &Launch) -> Outcome<Value> {
    let flags =
        OFlags::CREATE | OFlags::WRONLY | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let log = openat(state, "daemon.log", flags, Mode::RUSR | Mode::WUSR).map_err(shown)?;
    let mut child = launch.spawn(root, log).map_err(shown)?;
    let pid = child.id();
    match record_daemon(state, pid) {
        Ok(start) => Ok(json!({"pid": pid, "start": start, "reused": false})),
        Err(error) => {
            if let Err(failed) = stop_unused(&mut child) {
                log_line(&format!("could not stop the unused daemon: {failed}"));
            }
            Err(error)
        }
    }
}

fn bootstrap(message: &Value, root: &Path, state: &Path, launch: &Launch) -> Outcome<Value> {
    use std::os::unix::fs::DirBuilderExt;
    let content = approved_scope(message)?;
    match std::fs::DirBuilder::new().mode(0o700).create(state) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(shown(error));
        }
        _ => {}
    }
    let state = open(state, FOLDER, Mode::empty()).map_err(shown)?;
    let flags = OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let lock = OsStr::new("startup.lock");
    let lock = openat(&state, lock, flags, Mode::RUSR | Mode::WUSR).map_err(shown)?;
    // Released when `lock` closes.
    flock(&lock, FlockOperation::LockExclusive).map_err(shown)?;
    restore_scope(root, &content)?;
    match running_daemon(state.as_fd())? {
        Some(daemon) => Ok(daemon),
        None => start_daemon(root, state.as_fd(), launch),
    }
}

/// Reads the scope message, makes sure the daemon runs, and returns its identity
/// as one line of JSON.
pub fn start_managed(input: impl Read) -> Outcome<String> {
    let mut message = Vec::new();
    input
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut message)
        .map_err(shown)?;
    if message.len() > MAX_BYTES {
        return Err("Scope startup message too large".into());
    }
    let message = serde_json::from_slice(&message).map_err(shown)?;
    let launch = Launch::this_program()?;
    bootstrap(
        &message,
        Path::new(WORKSPACE_ROOT),
        Path::new(STATE),
        &launch,
    )
    .map(|identity| dumps(&identity))
}

/// Settings of a managed daemon. Its address and workspace are fixed, whatever
/// the environment says.
pub fn managed_config() -> Outcome<Config> {
    let mut config = Config {
        host: HOST.into(),
        port: PORT,
        workspace: WORKSPACE_ROOT.into(),
        default_timeout: 0,
        token: None,
        managed: true,
    };
    config.read_shared_settings()?;
    Ok(config)
}

#[cfg(test)]
mod tests;
