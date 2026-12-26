//! Which accounts of the host the model proxy may read, and as which user.

use std::fs::OpenOptions;
use std::path::Path;

use super::request::Request;
use super::settings::persist_host_os;
use crate::internal::config::{self, Env};
use crate::internal::infracontrol::{litellm_runtime_user_for, process_user};
use crate::internal::platform::go::{self, Error, Result, join, quote, setenv};
use crate::internal::platform::goos;
use crate::internal::ui;

pub(super) const EMPTY_CREDENTIAL_FILE: &str = ".empty-credential";
const LITELLM_USER: &str = "DECEPTICON_LITELLM_USER";

/// An account file of another program on the host.
struct Account {
    variable: &'static str,
    /// How the desktop app names the subscription.
    provider: &'static str,
    file: [&'static str; 2],
}

const ACCOUNTS: [Account; 3] = [
    Account {
        variable: "CLAUDE_CREDENTIALS_VOLUME",
        provider: "claude_code",
        file: [".claude", ".credentials.json"],
    },
    Account {
        variable: "CODEX_AUTH_VOLUME",
        provider: "chatgpt",
        file: [".codex", "auth.json"],
    },
    Account {
        variable: "GROK_AUTH_VOLUME",
        provider: "grok",
        file: [".grok", "auth.json"],
    },
];

/// Selects the user of the model proxy and the account files that Compose
/// mounts into it. Returns the file that stands for an absent account.
pub fn mount(request: &Request<'_>, env: &mut Env, home: &Path) -> Result<String> {
    let fallback = mount_fallback(goos(), home)?;
    persist_litellm_user(env)?;
    persist_host_os(env);
    let user_home = go::user_home_dir().inspect_err(|err| {
        // A relative path would be looked up in the current directory.
        ui::warning(&format!(
            "Could not resolve home directory; skipping host credential mounts: {err}"
        ));
    });
    for account in ACCOUNTS {
        let selected = request
            .desktop
            .as_ref()
            .is_none_or(|desktop| desktop.provider == account.provider);
        let [directory, name] = account.file;
        let file = user_home
            .as_ref()
            .ok()
            .map(|home| join(&[home.as_path(), Path::new(directory), Path::new(name)]))
            .filter(|path| selected && go::exists(path));
        let source = file.map_or_else(
            || fallback.clone(),
            |path| path.to_string_lossy().into_owned(),
        );
        setenv(account.variable, &source);
    }
    Ok(fallback)
}

/// Saves the user so that a Compose command outside the launcher uses it too.
fn persist_litellm_user(env: &mut Env) -> Result<()> {
    let requested = match go::getenv(LITELLM_USER) {
        value if value.is_empty() => config::get(env, LITELLM_USER, ""),
        value => value,
    };
    let (uid, gid) = process_user();
    let user = litellm_runtime_user_for(goos(), uid, gid, &requested)?;
    if config::get(env, LITELLM_USER, "") != user {
        config::set_env_key(config::env_path(), LITELLM_USER, &user)
            .map_err(|err| err.wrap("persist LiteLLM runtime user"))?;
        env.insert(LITELLM_USER.to_owned(), user.clone());
    }
    setenv(LITELLM_USER, &user);
    Ok(())
}

/// The mount source for an account that the host does not have. Compose takes
/// the `NUL` of Windows for the name of a volume, so an empty file has to do
/// there.
pub(super) fn mount_fallback(goos: &str, home: &Path) -> Result<String> {
    if goos != "windows" {
        return Ok("/dev/null".to_owned());
    }
    let path = join(&[home, Path::new(EMPTY_CREDENTIAL_FILE)]);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    go::set_create_mode(&mut options, 0o600);
    match options.open(&path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => require_empty(&path)?,
        Err(err) => {
            let err = Error::file("open", &path, &err);
            return Err(err.wrap("prepare empty credential mount"));
        }
    }
    Ok(path.to_string_lossy().into_owned())
}

/// A file with content belongs to someone, and a link could lead anywhere.
fn require_empty(path: &Path) -> Result<()> {
    let info = std::fs::symlink_metadata(path)
        .map_err(|err| Error::file("lstat", path, &err).wrap("inspect empty credential mount"))?;
    if info.is_file() && info.len() == 0 {
        return Ok(());
    }
    let shown = quote(&path.to_string_lossy());
    Err(Error::new(format!(
        "empty credential mount {shown} is not a zero-byte regular file"
    )))
}
