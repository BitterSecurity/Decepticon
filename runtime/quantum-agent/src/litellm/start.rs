//! The steps before the proxy, in order.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use rustix::fs::Mode;
use rustix::process::{getegid, geteuid, umask};

use super::config::{catalog_routes, runtime_config, subscriptions, write_private};
use super::prepare::{check_credentials, open_traverse, prepare_home, runtime_user};
use super::requested::requested_models;
use super::{Env, egress, ollama, variable};
use crate::python_object::error_line;

/// The fixed paths of the published LiteLLM image.
pub struct Paths {
    /// The home of root, which holds the Prisma client.
    pub root_home: PathBuf,
    /// The base configuration when no argument names one.
    pub config: PathBuf,
    pub catalog: PathBuf,
    /// Where the runtime configuration is written.
    pub generated: PathBuf,
    pub kernel_version: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            root_home: "/root".into(),
            config: "/app/config.yaml".into(),
            catalog: "/app/litellm_prod_catalog.json".into(),
            generated: "/tmp/decepticon-litellm/config.generated.yaml".into(),
            kernel_version: "/proc/version".into(),
        }
    }
}

/// Why the proxy was not started: the line to print before exit code 1.
#[derive(Debug)]
pub struct Stop(pub String);

impl From<String> for Stop {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<Fail> for Stop {
    fn from(error: Fail) -> Self {
        Self(error_line(&error))
    }
}

/// Points the configuration argument at the runtime configuration, and gives the
/// line that describes it.
pub(super) fn replace_config(
    args: &mut Vec<String>,
    paths: &Paths,
    env: &Env,
) -> Result<String, Stop> {
    let requested = requested_models(env).len();
    let subscribed = subscriptions(env).next().is_some();
    let current = catalog_routes(&paths.catalog, env)?.len();

    let generated = paths.generated.to_string_lossy().into_owned();
    let write = |base: &str| -> Result<(), Stop> {
        let base = crate::python_file::python_path(base);
        let text = runtime_config(&base, &paths.catalog, env)?;
        Ok(write_private(&paths.generated, &text)?)
    };
    let last = args.len().saturating_sub(1);
    let found = args.iter().enumerate().find_map(|(index, arg)| {
        if arg == "--config" && index < last {
            return Some((index + 1, args[index + 1].clone(), generated.clone()));
        }
        let base = arg.strip_prefix("--config=")?;
        Some((index, base.to_owned(), format!("--config={generated}")))
    });
    if let Some((index, base, argument)) = found {
        write(&base)?;
        args[index] = argument;
    } else if paths.config.exists() {
        write(&paths.config.to_string_lossy())?;
        args.extend(["--config".into(), generated]);
    }

    let mut parts = Vec::new();
    if requested > 0 {
        parts.push(format!("{requested} model override(s)"));
    }
    if subscribed {
        parts.push("subscription OAuth route(s)".into());
    }
    if current > 0 {
        parts.push(format!("{current} current model route(s)"));
    }
    if parts.is_empty() {
        parts.push("static route inventory".into());
    }
    Ok(format!(
        "[decepticon] registered dynamic config: {}",
        parts.join(", ")
    ))
}

pub(super) fn is_wsl(env: &Env, paths: &Paths) -> bool {
    let named = ["WSL_DISTRO_NAME", "WSL_INTEROP"];
    if named.iter().any(|name| !variable(env, name).is_empty()) {
        return true;
    }
    let version = std::fs::read(&paths.kernel_version).unwrap_or_default();
    let version = String::from_utf8_lossy(&version).to_lowercase();
    version.contains("microsoft") || version.contains("wsl")
}

fn current_user() -> (u32, u32) {
    (geteuid().as_raw(), getegid().as_raw())
}

/// Starts this program again as `user`, which also leaves every other group.
/// Returns only when that fails.
fn restart_as((uid, gid): (u32, u32)) -> Stop {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => return Stop(format!("cannot find this program: {error}")),
    };
    let args = std::env::args_os().skip(1);
    let error = Command::new(program).args(args).uid(uid).gid(gid).exec();
    Stop(format!(
        "LiteLLM wrapper failed to drop root privileges: {error}"
    ))
}

/// Prepares the proxy and becomes `python PROGRAM ARGS...`, where `command` is
/// the program and its arguments. Returns only when that fails.
pub async fn start(command: Vec<String>, paths: &Paths) -> Stop {
    match prepare(command, paths).await {
        Ok(mut python) => Stop(format!("cannot start python: {}", python.exec())),
        Err(stop) => stop,
    }
}

async fn prepare(mut command: Vec<String>, paths: &Paths) -> Result<Command, Stop> {
    let mut env: Env = crate::httpx::environment().into_iter().collect();
    let default = String::from("10001:10001");
    let user = runtime_user(env.get("DECEPTICON_LITELLM_USER").unwrap_or(&default))?;
    let current = current_user();
    if current.0 == 0 {
        open_traverse(&paths.root_home, user)?;
        return Err(restart_as(user));
    }
    if current != user {
        let message = "LiteLLM wrapper is not running as the selected runtime user";
        return Err(message.to_owned().into());
    }
    let home = prepare_home(&env, user.0)?;
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    check_credentials(&env)?;
    umask(Mode::from_raw_mode(0o077));

    let mut args = command.split_off(1.min(command.len()));
    println!("{}", replace_config(&mut args, paths, &env)?);
    for warning in egress::warnings(&egress::HOSTS, Duration::from_secs(5)) {
        eprint!("{warning}");
    }
    let requested = requested_models(&env);
    ollama::check(&requested, &env, is_wsl(&env, paths), |line| {
        println!("{line}")
    })
    .await;

    let mut python = Command::new("python");
    python.args(command).args(args).env("HOME", home);
    Ok(python)
}
