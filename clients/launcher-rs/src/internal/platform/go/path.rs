//! `path/filepath`: joining and cleaning paths by their text alone.

use std::path::{Component, Path, PathBuf};

/// `filepath.Join`: empty parts vanish, later absolute parts do not replace
/// earlier ones, and the result is cleaned.
pub fn join<P: AsRef<Path>>(parts: &[P]) -> PathBuf {
    let mut joined = std::ffi::OsString::new();
    for part in parts.iter().map(|part| part.as_ref().as_os_str()) {
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push(std::path::MAIN_SEPARATOR_STR);
        }
        joined.push(part);
    }
    if joined.is_empty() {
        return PathBuf::new();
    }
    clean(Path::new(&joined))
}

/// `filepath.Clean`: resolves `.` and `..` without looking at the disk.
pub fn clean(path: &Path) -> PathBuf {
    let mut out: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) => {}
                _ => out.push(component),
            },
            other => out.push(other),
        }
    }
    if out.is_empty() {
        return PathBuf::from(".");
    }
    out.iter().collect()
}
