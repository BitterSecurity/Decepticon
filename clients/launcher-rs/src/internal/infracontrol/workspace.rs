use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::error::wrap;
use super::gofs::eval_symlinks;
use super::gostd::join;
use super::{Error, paths};
use crate::internal::config;
use crate::internal::platform::go::{clean, errno_text, mkdir_all, quote};

static ENGAGEMENT_SLUG: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,62}[a-z0-9]$"));

fn check_slug(slug: &str) -> Result<(), Error> {
    if ENGAGEMENT_SLUG.as_ref().is_ok_and(|re| re.is_match(slug)) {
        return Ok(());
    }
    Err(Error::new(format!(
        "invalid engagement slug {}",
        quote(slug)
    )))
}

fn choices_dir() -> PathBuf {
    join(paths::run_dir(), ["engagement-workspaces"])
}

/// Passes the launcher's validated choice to the managed daemon. The agent
/// container can reach the socket, but cannot change this host-only map or
/// select a different host bind path.
pub fn record_engagement_workspace(slug: &str, workspace: &Path) -> Result<(), Error> {
    check_slug(slug)?;
    let resolved = validate_engagement_workspace(slug, workspace, true)?;
    let dir = choices_dir();
    mkdir_all(&dir, 0o700)?;
    let io_error = |error: &std::io::Error| Error::new(errno_text(error));
    // The temporary file is created with mode 0600 and removed unless persisted.
    let mut temp = tempfile::Builder::new()
        .prefix(".workspace-")
        .tempfile_in(&dir)
        .map_err(|error| io_error(&error))?;
    temp.write_all(resolved.as_os_str().as_encoded_bytes())
        .map_err(|error| io_error(&error))?;
    temp.persist(dir.join(slug))
        .map_err(|error| io_error(&error.error))?;
    Ok(())
}

/// The host directory of an engagement: the recorded choice, or the legacy
/// `$DECEPTICON_HOME/workspace/<slug>`.
pub fn engagement_workspace(slug: &str) -> Result<PathBuf, Error> {
    check_slug(slug)?;
    let choice_file = choices_dir().join(slug);
    match std::fs::read(&choice_file) {
        Ok(body) => {
            let recorded = String::from_utf8_lossy(&body);
            validate_engagement_workspace(slug, Path::new(&*recorded), true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let legacy = join(config::decepticon_home(), ["workspace", slug]);
            validate_engagement_workspace(slug, &legacy, false)
        }
        Err(error) => Err(wrap(
            "read engagement workspace choice",
            Error::file("open", &choice_file, &error),
        )),
    }
}

fn validate_engagement_workspace(
    slug: &str,
    workspace: &Path,
    recorded_choice: bool,
) -> Result<PathBuf, Error> {
    if !workspace.is_absolute() {
        return Err(Error::new("engagement workspace must be absolute"));
    }
    let root = eval_symlinks(&config::decepticon_home())
        .map_err(|error| wrap("resolve engagement home", error))?;
    let path =
        eval_symlinks(workspace).map_err(|error| wrap("resolve engagement workspace", error))?;
    let escaped = || Error::new("engagement workspace escaped engagement home");
    let relative = path.strip_prefix(&root).map_err(|_| escaped())?;
    if relative.components().count() != 2 || relative.to_string_lossy().starts_with("..") {
        return Err(escaped());
    }
    if !recorded_choice && relative != Path::new("workspace").join(slug) {
        return Err(Error::new(
            "legacy engagement workspace does not match engagement slug",
        ));
    }
    check_regular_directories(workspace)?;
    if !path.is_dir() {
        return Err(Error::new("engagement workspace is unavailable"));
    }
    Ok(path)
}

/// Neither the workspace nor its parent may be a symbolic link.
fn check_regular_directories(workspace: &Path) -> Result<(), Error> {
    let workspace = clean(workspace);
    let parent = workspace.parent().unwrap_or(&workspace);
    for candidate in [parent, workspace.as_path()] {
        if !std::fs::symlink_metadata(candidate).is_ok_and(|info| info.is_dir()) {
            return Err(Error::new(
                "engagement workspace parent is not a regular directory",
            ));
        }
    }
    Ok(())
}
