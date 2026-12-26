//! Node `path` semantics: lexical resolution without touching the file system.

use std::path::{Component, Path, PathBuf};

/// `path.normalize(path)` without a trailing separator.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// `path.resolve(base, path)` with the process directory as the last resort.
pub fn resolve(base: &Path, path: &str) -> PathBuf {
    let joined = base.join(path);
    if joined.is_absolute() {
        return normalize(&joined);
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    normalize(&cwd.join(joined))
}

/// `path.resolve(path)`.
pub fn absolute(path: &str) -> PathBuf {
    resolve(Path::new(""), path)
}

/// `path.join(base, child)` as display text.
pub fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_lexically() {
        for (base, path, expected) in [
            ("/a/b", "../c", "/a/c"),
            ("/a", "/x/./y/", "/x/y"),
            ("/", "../../z", "/z"),
            ("/a", "", "/a"),
        ] {
            assert_eq!(resolve(Path::new(base), path), PathBuf::from(expected));
        }
        assert_eq!(normalize(Path::new("a/../..")), PathBuf::from(".."));
    }
}
