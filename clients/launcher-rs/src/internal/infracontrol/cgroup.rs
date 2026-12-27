use std::path::{Path, PathBuf};

use super::Error;
use super::error::wrap;
use super::gostd::join;
use crate::internal::platform::go::{clean, read_file};

/// Which cgroup hierarchy limits this process's memory.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Controller {
    V1,
    V2,
}

impl Controller {
    fn files(self) -> (&'static str, &'static str) {
        match self {
            Self::V1 => ("memory.limit_in_bytes", "memory.usage_in_bytes"),
            Self::V2 => ("memory.max", "memory.current"),
        }
    }

    fn filesystem(self) -> &'static str {
        match self {
            Self::V1 => "cgroup",
            Self::V2 => "cgroup2",
        }
    }
}

/// The least memory left in this process's cgroup and all its ancestors, or
/// `u64::MAX` when no memory controller applies. Data that cannot be read or
/// mapped is an error, never "unlimited".
pub fn bhce_cgroup_memory_available(
    root: &Path,
    membership_path: &Path,
    mountinfo_path: &Path,
) -> Result<u64, Error> {
    let membership =
        read_file(membership_path).map_err(|error| wrap("read cgroup membership", error))?;
    let Some((group, controller)) = memory_group(&String::from_utf8_lossy(&membership))? else {
        return Ok(u64::MAX);
    };
    if !group.starts_with('/') || group.contains("..") {
        return Err(Error::new("invalid cgroup path"));
    }
    let base = match controller {
        Controller::V1 => join(root, ["memory"]),
        Controller::V2 => root.to_path_buf(),
    };
    let mountinfo = read_file(mountinfo_path).map_err(|error| wrap("read cgroup mount", error))?;
    let mount_root = mount_root(&String::from_utf8_lossy(&mountinfo), &base, controller)?;
    let relative = relative_group(&group, &mount_root)?;
    least_remaining(&base, &relative, controller)
}

fn memory_group(membership: &str) -> Result<Option<(String, Controller)>, Error> {
    let mut found = None;
    for line in membership.trim().split('\n') {
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(controllers), Some(group)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(Error::new("invalid cgroup membership"));
        };
        if id == "0" && controllers.is_empty() {
            return Ok(Some((group.to_owned(), Controller::V2)));
        }
        if controllers.split(',').any(|name| name == "memory") {
            found = Some((group.to_owned(), Controller::V1));
        }
    }
    Ok(found)
}

/// The cgroup path that is mounted at `base`.
fn mount_root(mountinfo: &str, base: &Path, controller: Controller) -> Result<PathBuf, Error> {
    let base = base.to_string_lossy();
    let mut found = None;
    for line in mountinfo.trim().split('\n') {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let left: Vec<&str> = left.split_whitespace().collect();
        let filesystem = right.split_whitespace().next();
        if left.len() < 5 || left[4] != base || filesystem != Some(controller.filesystem()) {
            continue;
        }
        if found.is_some_and(|root: &str| !root.is_empty()) {
            return Err(Error::new("ambiguous cgroup mount"));
        }
        found = Some(left[3]);
    }
    match found {
        Some(root) if root.starts_with('/') && !root.contains("..") => Ok(clean(Path::new(root))),
        _ => Err(Error::new("cgroup memory mount unavailable")),
    }
}

/// The process's group below the mount root.
fn relative_group(group: &str, mount_root: &Path) -> Result<PathBuf, Error> {
    clean(Path::new(group))
        .strip_prefix(mount_root)
        .map(Path::to_path_buf)
        .map_err(|_| Error::new("cgroup process is outside memory mount"))
}

fn least_remaining(base: &Path, relative: &Path, controller: Controller) -> Result<u64, Error> {
    let mut least = None;
    for ancestor in relative.ancestors() {
        if let Some(remaining) = remaining(&base.join(ancestor), controller)? {
            least = Some(least.map_or(remaining, |seen: u64| seen.min(remaining)));
        }
    }
    least.ok_or_else(|| Error::new("cgroup memory data unavailable"))
}

/// What one group has left. `None` when it has neither file, which the memory
/// controller allows at an ancestor.
fn remaining(dir: &Path, controller: Controller) -> Result<Option<u64>, Error> {
    let (limit_name, usage_name) = controller.files();
    let limit = std::fs::read_to_string(dir.join(limit_name));
    let usage = std::fs::read_to_string(dir.join(usage_name));
    let (limit, usage) = match (limit, usage) {
        (Ok(limit), Ok(usage)) => (limit, usage),
        (Err(limit), Err(usage)) if is_missing(&limit) && is_missing(&usage) => return Ok(None),
        _ => return Err(Error::new("incomplete cgroup memory data")),
    };
    if limit.trim() == "max" {
        return Ok(Some(u64::MAX));
    }
    let limit: u64 = parse(&limit).ok_or_else(|| Error::new("invalid cgroup memory limit"))?;
    let usage: u64 = parse(&usage).ok_or_else(|| Error::new("invalid cgroup memory usage"))?;
    Ok(Some(limit.saturating_sub(usage)))
}

fn is_missing(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
}

/// Go's `strconv.ParseUint`, which takes no sign.
fn parse(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.starts_with('+') {
        return None;
    }
    text.parse().ok()
}
