use super::error::wrap;
use super::{Error, gofs, stack_name};
use crate::internal::config;
use crate::internal::platform::go::getenv;
use crate::internal::platform::goos;

/// Pins the compose project of both the launcher and the daemon, so dynamic
/// workloads join services the user already manages there.
pub const COMPOSE_PROJECT_ENV: &str = "DECEPTICON_COMPOSE_PROJECT";

/// The docker compose `-p` value the launcher and the daemon must both pass.
/// `container_name:` is global to the docker daemon, so two projects that differ
/// would collide on it.
#[must_use]
pub fn compose_project_name() -> String {
    let requested = getenv(COMPOSE_PROJECT_ENV);
    if !requested.trim().is_empty() {
        return requested.trim().to_owned();
    }
    match stack_name() {
        name if name.is_empty() => "decepticon".to_owned(),
        name => format!("decepticon-{name}"),
    }
}

/// The non-root `UID:GID` that LiteLLM runs as.
pub fn litellm_runtime_user_for(
    goos: &str,
    uid: i64,
    gid: i64,
    requested: &str,
) -> Result<String, Error> {
    if !requested.is_empty() {
        return parse_user(requested).ok_or_else(|| {
            Error::new("DECEPTICON_LITELLM_USER must be a non-root numeric UID:GID")
        });
    }
    if goos == "linux" && uid > 0 && gid > 0 {
        return Ok(format!("{uid}:{gid}"));
    }
    Ok("10001:10001".to_owned())
}

fn parse_user(requested: &str) -> Option<String> {
    let (uid, gid) = requested.split_once(':')?;
    let (uid, gid): (i64, i64) = (uid.parse().ok()?, gid.parse().ok()?);
    (uid > 0 && gid > 0).then(|| format!("{uid}:{gid}"))
}

/// The user and group of the launcher, or -1 where there are none.
#[cfg(unix)]
pub fn process_user() -> (i64, i64) {
    (
        rustix::process::getuid().as_raw().into(),
        rustix::process::getgid().as_raw().into(),
    )
}

#[cfg(not(unix))]
pub fn process_user() -> (i64, i64) {
    (-1, -1)
}

/// The environment, as `KEY=value` entries, for every docker compose call of the
/// launcher and the daemon. A later entry wins.
///
/// Both must interpolate the same values: a difference changes compose's
/// per-service config hash, and the next `up` then recreates live containers in
/// the middle of an engagement.
///
/// - An unset stack or project name is passed as empty, not left to `.env`.
/// - `COMPOSE_PROFILES` is always empty. Compose adds it to explicit
///   `--profile` flags, and the launcher and daemon must be the only source of
///   profiles.
/// - The startup timeout matches `--wait-timeout`.
pub fn compose_command_env() -> Result<Vec<String>, Error> {
    let mut env: Vec<String> = std::env::vars_os()
        .map(|(key, value)| format!("{}={}", key.to_string_lossy(), value.to_string_lossy()))
        .collect();
    env.push(format!("DECEPTICON_LITELLM_USER={}", litellm_user()?));
    for key in ["DECEPTICON_STACK_NAME", COMPOSE_PROJECT_ENV] {
        if std::env::var_os(key).is_none() {
            env.push(format!("{key}="));
        }
    }
    env.push("COMPOSE_PROFILES=".to_owned());
    env.push(format!(
        "DECEPTICON_STARTUP_TIMEOUT_SECONDS={}",
        config::startup_timeout_seconds()
    ));
    Ok(env)
}

fn litellm_user() -> Result<String, Error> {
    let env_path = config::env_path();
    let mut requested = getenv("DECEPTICON_LITELLM_USER");
    if gofs::exists(&env_path).unwrap_or(true) {
        let configured = config::load_env(&env_path)
            .map_err(|error| wrap("load LiteLLM runtime user", error))?;
        if let Some(value) = configured.get("DECEPTICON_LITELLM_USER") {
            requested.clone_from(value);
        }
    }
    let (uid, gid) = process_user();
    litellm_runtime_user_for(goos(), uid, gid, &requested)
}
