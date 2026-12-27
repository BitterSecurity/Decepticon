//! File transfer confined to the sandbox workspace.
//!
//! A path is resolved, checked, opened without following a final symlink, and
//! then checked again through the open descriptor, so a link swapped in between
//! cannot lead outside. A file with a second hard link is refused, because its
//! other name may be outside.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, fstat, open, openat, statat};
use rustix::io::Errno;

type Denied = &'static str;

const INVALID_PATH: Denied = "invalid_path";
const IS_DIRECTORY: Denied = "is_directory";
const NOT_FOUND: Denied = "file_not_found";
const PERMISSION_DENIED: Denied = "permission_denied";
const TOO_LARGE: Denied = "file_too_large";

/// Work left while a path is resolved.
enum Step {
    Part(Vec<u8>),
    /// The symlink at this path has been resolved to the current path.
    Resolved(Vec<u8>),
}

fn push_parts(rest: &mut Vec<Step>, path: &[u8]) {
    let parts = path.split(|byte| *byte == b'/').rev();
    rest.extend(parts.map(|part| Step::Part(part.to_vec())));
}

fn go_up(path: &mut Vec<u8>) {
    let parent = path.iter().rposition(|byte| *byte == b'/').unwrap_or(0);
    path.truncate(parent.max(1));
}

/// Where a path starts: at the root, or in the current directory.
fn start_of(name: &[u8]) -> Option<Vec<u8>> {
    if name.starts_with(b"/") {
        return Some(b"/".to_vec());
    }
    Some(std::env::current_dir().ok()?.into_os_string().into_vec())
}

/// Python's non-strict `os.path.realpath`: missing parts and symlink loops stay
/// in the result as they are. `None` for a path with a null byte, or a relative
/// one when there is no current directory.
pub(crate) fn realpath(name: &[u8]) -> Option<Vec<u8>> {
    if name.contains(&0) {
        return None;
    }
    let mut path = start_of(name)?;
    let mut seen: HashMap<Vec<u8>, Option<Vec<u8>>> = HashMap::new();
    let mut rest = Vec::new();
    push_parts(&mut rest, name);
    while let Some(step) = rest.pop() {
        let part = match step {
            Step::Resolved(link) => {
                seen.insert(link, Some(path.clone()));
                continue;
            }
            Step::Part(part) => part,
        };
        match part.as_slice() {
            b"" | b"." => continue,
            b".." => {
                go_up(&mut path);
                continue;
            }
            _ => {}
        }
        let mut next = path.clone();
        if next != b"/" {
            next.push(b'/');
        }
        next.extend(part);
        // Not a link, missing or unreadable: the name stands for itself.
        let Ok(target) = std::fs::read_link(OsStr::from_bytes(&next)) else {
            path = next;
            continue;
        };
        if let Some(known) = seen.get(&next) {
            path = known.clone().unwrap_or(next);
            continue;
        }
        let target = target.into_os_string().into_vec();
        if target.starts_with(b"/") {
            path = b"/".to_vec();
        }
        seen.insert(next.clone(), None);
        rest.push(Step::Resolved(next));
        push_parts(&mut rest, &target);
    }
    Some(path)
}

/// Whether the resolved `path` is `root` or below it.
pub(crate) fn within(path: &[u8], root: &[u8]) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

/// Resolves a requested path and refuses one outside the workspace.
fn confined(path: &str, root: &[u8]) -> Result<Vec<u8>, Denied> {
    if !path.starts_with('/') {
        return Err(INVALID_PATH);
    }
    let resolved = realpath(path.as_bytes())
        .filter(|path| within(path, root))
        .ok_or(INVALID_PATH)?;
    // A link can appear between the two passes.
    realpath(&resolved)
        .filter(|path| within(path, root))
        .ok_or(INVALID_PATH)
}

fn denied(error: Errno) -> Denied {
    match error {
        Errno::ACCESS | Errno::PERM => PERMISSION_DENIED,
        Errno::ISDIR => IS_DIRECTORY,
        Errno::LOOP | Errno::XDEV | Errno::NOTDIR | Errno::EXIST => INVALID_PATH,
        _ => NOT_FOUND,
    }
}

fn io_denied(error: &std::io::Error) -> Denied {
    Errno::from_io_error(error).map_or(NOT_FOUND, denied)
}

/// Checks where an open descriptor really is, after any swap.
fn check_opened(fd: BorrowedFd<'_>, root: &[u8]) -> Result<(), Denied> {
    let link = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let opened = std::fs::read_link(link).map_err(|error| io_denied(&error))?;
    let opened = opened.into_os_string().into_vec();
    let inside = !opened.ends_with(b" (deleted)")
        && realpath(&opened).is_some_and(|path| within(&path, root));
    inside.then_some(()).ok_or(INVALID_PATH)
}

/// Allows only a regular file with a single name.
fn check_file(info: &Stat) -> Result<(), Denied> {
    match FileType::from_raw_mode(info.st_mode) {
        FileType::Directory => Err(IS_DIRECTORY),
        FileType::RegularFile if info.st_nlink == 1 => Ok(()),
        _ => Err(INVALID_PATH),
    }
}

pub(super) fn upload(workspace: &str, path: &str, content: &[u8]) -> Result<(), Denied> {
    let root = realpath(workspace.as_bytes()).ok_or(INVALID_PATH)?;
    let target = confined(path, &root)?;
    if target == root {
        return Err(IS_DIRECTORY);
    }
    let target = Path::new(OsStr::from_bytes(&target));
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(INVALID_PATH);
    };
    match statat(rustix::fs::CWD, target, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(info)
            if FileType::from_raw_mode(info.st_mode) == FileType::RegularFile
                && info.st_nlink != 1 =>
        {
            return Err(INVALID_PATH);
        }
        Ok(_) | Err(Errno::NOENT) => {}
        Err(Errno::LOOP | Errno::NOTDIR) => return Err(NOT_FOUND),
        Err(error) => return Err(denied(error)),
    }
    std::fs::create_dir_all(parent).map_err(|error| match io_denied(&error) {
        INVALID_PATH => NOT_FOUND,
        other => other,
    })?;
    realpath(parent.as_os_str().as_bytes())
        .filter(|parent| within(parent, &root))
        .ok_or(INVALID_PATH)?;
    write_confined(&root, parent, name, content)
}

/// Opens an existing file, or creates one that is private to this user.
fn open_target(parent: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Errno> {
    let flags = OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    match openat(parent, name, flags, Mode::empty()) {
        Err(Errno::NOENT) => {}
        opened => return opened,
    }
    let create = flags | OFlags::CREATE | OFlags::EXCL;
    match openat(parent, name, create, Mode::RUSR | Mode::WUSR) {
        Err(Errno::EXIST) => openat(parent, name, flags, Mode::empty()),
        opened => opened,
    }
}

fn write_confined(root: &[u8], parent: &Path, name: &OsStr, content: &[u8]) -> Result<(), Denied> {
    use std::os::fd::AsFd;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let parent = open(parent, flags, Mode::empty()).map_err(denied)?;
    check_opened(parent.as_fd(), root)?;
    let fd = open_target(parent.as_fd(), name).map_err(denied)?;
    check_file(&fstat(&fd).map_err(denied)?)?;
    check_opened(fd.as_fd(), root)?;
    // Only now is the file known to be the caller's to change.
    let mut file = File::from(fd);
    file.set_len(0)
        .and_then(|()| file.write_all(content))
        .map_err(|error| io_denied(&error))
}

pub(super) fn download(
    workspace: &str,
    path: &str,
    max_bytes: Option<u64>,
) -> Result<Vec<u8>, Denied> {
    use std::os::fd::AsFd;
    let root = realpath(workspace.as_bytes()).ok_or(INVALID_PATH)?;
    let target = confined(path, &root)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let fd = open(OsStr::from_bytes(&target), flags, Mode::empty()).map_err(denied)?;
    check_file(&fstat(&fd).map_err(denied)?)?;
    check_opened(fd.as_fd(), &root)?;
    let mut content = Vec::new();
    let limit = max_bytes.map_or(u64::MAX, |limit| limit.saturating_add(1));
    File::from(fd)
        .take(limit)
        .read_to_end(&mut content)
        .map_err(|error| io_denied(&error))?;
    if max_bytes.is_some_and(|limit| content.len() as u64 > limit) {
        return Err(TOO_LARGE);
    }
    Ok(content)
}
