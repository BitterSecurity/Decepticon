//! The runtime user, its home and its credential files.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::Access;

use super::config::make_private_directory;
use super::{Env, variable};
use crate::python_value::int_text;

const DEFAULT_HOME: &str = "/tmp/decepticon-home";
const CREDENTIALS: [&str; 3] = [
    "CLAUDE_CODE_CREDENTIALS_PATH",
    "CODEX_AUTH_PATH",
    "GROK_AUTH_PATH",
];

/// A user and group id.
pub(super) type User = (u32, u32);

/// Reads `UID:GID`, which must not name root.
pub(super) fn runtime_user(value: &str) -> Result<User, String> {
    let id = |text: &str| {
        let id = u32::try_from(int_text(text).ok()?).ok()?;
        (id > 0).then_some(id)
    };
    let user = value.split_once(':');
    user.and_then(|(uid, gid)| Some((id(uid)?, id(gid)?)))
        .ok_or_else(|| "DECEPTICON_LITELLM_USER must be a non-root numeric UID:GID".into())
}

fn text(error: io::Error, path: &Path) -> String {
    format!("{}: {error}", path.display())
}

/// Lets `user` pass through root's home, where the image keeps Prisma.
pub(super) fn open_traverse(home: &Path, (uid, gid): User) -> Result<(), String> {
    if !home.exists() {
        return Ok(());
    }
    let info = fs::metadata(home).map_err(|error| text(error, home))?;
    let bit = if info.uid() == uid {
        0o100
    } else if info.gid() == gid {
        0o010
    } else {
        0o001
    };
    if info.mode() & bit != 0 {
        return Ok(());
    }
    fs::set_permissions(home, Permissions::from_mode(0o711)).map_err(|error| text(error, home))
}

/// Creates the home of the runtime user, which nobody else may read.
pub(super) fn prepare_home(env: &Env, uid: u32) -> Result<PathBuf, String> {
    let home = match variable(env, "HOME") {
        "" => DEFAULT_HOME,
        home => home,
    };
    let home = crate::python_file::python_path(home);
    if !home.is_absolute() {
        return Err("LiteLLM HOME must be an absolute writable path".into());
    }
    make_private_directory(&home).map_err(|error| text(error, &home))?;
    let info = fs::symlink_metadata(&home).map_err(|error| text(error, &home))?;
    if !info.is_dir() || info.uid() != uid || info.mode() & 0o077 != 0 {
        return Err("LiteLLM HOME must be owned by the runtime user with mode 0700".into());
    }
    Ok(home)
}

/// Checks that each credential file is there and can be read.
pub(super) fn check_credentials(env: &Env) -> Result<(), String> {
    for key in CREDENTIALS {
        let path = variable(env, key);
        if !path.is_empty() {
            check_credential(key, Path::new(path))?;
        }
    }
    Ok(())
}

fn check_credential(key: &str, path: &Path) -> Result<(), String> {
    let info = fs::symlink_metadata(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => format!("{key} mount is missing"),
        _ => text(error, path),
    })?;
    if info.file_type().is_char_device() {
        let null = Path::new("/dev/null");
        let null = fs::metadata(null).map_err(|error| text(error, null))?;
        if info.rdev() == null.rdev() {
            return Ok(());
        }
    }
    if !info.is_file() {
        return Err(format!("{key} mount must be a regular file or /dev/null"));
    }
    if info.len() > 0 && rustix::fs::access(path, Access::READ_OK).is_err() {
        return Err(format!(
            "{key} is unreadable by the LiteLLM runtime user; set \
             DECEPTICON_LITELLM_USER to the file owner's non-root UID:GID"
        ));
    }
    Ok(())
}
