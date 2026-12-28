//! Brings `.env` and the Decepticon home directory in order before the
//! services start.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::request::Request;
use crate::cmd::desktop_bootstrap::bootstrap_desktop_env;
use crate::cmd::legacy_credentials::{
    default_credentials, ensure_bhce_credentials, migrate_legacy_credentials,
};
use crate::cmd::onboard::run_onboard;
use crate::cmd::probe_urls::candidate_probe_urls;
use crate::cmd::version;
use crate::internal::config::{self, Env};
use crate::internal::engagement::API_TOKEN_ENV;
use crate::internal::migrate;
use crate::internal::openshell::ALLOW_UNAUTHENTICATED_ENV;
use crate::internal::platform::go::{self, Context, Error, Result, getenv, join, setenv};
use crate::internal::platform::host_os_family;
use crate::internal::platform::http::{HttpClient, Request as HttpRequest};
use crate::internal::ui;
use crate::internal::updater::{recover_release_config, sync_config_files};

const HOST_OS: &str = "DECEPTICON_HOST_OS";
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(2);

/// Reads `.env`, after creating or upgrading it. The lock keeps the decision
/// about an old history as it is.
pub fn load(request: &Request<'_>) -> Result<(Env, Option<migrate::DecisionLock>)> {
    if !config::env_exists() {
        create(request)?;
    }
    let path = config::env_path();
    match config::migrate_active_compose_profiles(&path) {
        Ok(false) => {}
        Ok(true) => ui::info(&format!(
            "Migrated stale COMPOSE_PROFILES in .env (specialist workloads now spawn via ops_start). Backup at {}.bak",
            path.display()
        )),
        Err(err) => ui::warning(&format!(
            "Could not migrate stale COMPOSE_PROFILES in .env: {err}"
        )),
    }
    let mut env = config::load_env(&path).map_err(|err| err.wrap("load config"))?;
    if config::get(&env, "DECEPTICON_MOUSE", "") == "0" {
        ui::set_disable_mouse(true);
    }
    let version = version();
    if version != "dev" && !version.is_empty() {
        let version = version.strip_prefix('v').unwrap_or(&version);
        env.insert("DECEPTICON_VERSION".into(), version.into());
    }
    let decision = migrate::prepare_start(&mut env)?;
    if request.desktop.is_some() {
        // From here on only the environment of Compose holds the key.
        go::unsetenv("DECEPTICON_DESKTOP_API_KEY");
    } else {
        config::validate_auth(&env)?;
    }
    Ok((env, decision))
}

fn create(request: &Request<'_>) -> Result<()> {
    if !request.mode.is_existing() {
        ui::warning("No configuration found. Running setup wizard...");
        ui::println("");
        run_onboard(false)?;
        ui::println("");
        return Ok(());
    }
    if request.desktop.is_none() {
        return Err(Error::new(
            "complete Decepticon CLI setup before starting the desktop service",
        ));
    }
    bootstrap_desktop_env()
}

/// Completes the home directory and the settings that every service needs.
/// Returns the home directory.
pub fn prepare(request: &Request<'_>, env: &mut Env) -> Result<PathBuf> {
    let saves = request.desktop.is_none();
    if saves {
        probe_ollama_if_selected(env);
    }
    let home = config::decepticon_home();
    restore_config_files(env, &home)?;
    create_directories(&home)?;
    if config::get(env, "DECEPTICON_HOME", "").is_empty() {
        let value = home.to_string_lossy().into_owned();
        if saves
            && let Err(err) = config::append_env_line(config::env_path(), "DECEPTICON_HOME", &value)
        {
            ui::warning(&format!("Could not set DECEPTICON_HOME in .env: {err}"));
        }
        env.insert("DECEPTICON_HOME".to_owned(), value);
    }
    // First the BloodHound credentials: the migration starts the databases, and
    // Compose refuses to render without these.
    ensure_bhce_credentials(env).map_err(|err| err.wrap("ensure BHCE credentials"))?;
    ensure_quantum_api_token(env).map_err(|err| err.wrap("ensure Quantum API token"))?;
    migrate_legacy_credentials(env).map_err(|err| err.wrap("upgrade legacy credentials"))?;
    ensure_openshell_loopback_opt_in(env)
        .map_err(|err| err.wrap("ensure OpenShell admission opt-in"))?;
    Ok(home)
}

/// A release gets missing files from its own tag, a development build from a
/// branch.
fn restore_config_files(env: &Env, home: &Path) -> Result<()> {
    let version = version();
    if version != "dev" && !version.is_empty() {
        return recover_release_config(&Context::background(), &version)
            .map_err(|err| err.wrap("restore release config"));
    }
    if is_missing(&join(&[home, Path::new("docker-compose.yml")])) {
        let branch = config::get(env, "DECEPTICON_BRANCH", "main");
        return sync_config_files(&branch, None).map_err(|err| err.wrap("sync development config"));
    }
    Ok(())
}

/// Unlike an unreadable file, which stays.
pub(super) fn is_missing(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
}

/// Docker would create a missing directory for root, and the launcher and the
/// CLI could then not write there.
fn create_directories(home: &Path) -> Result<()> {
    for name in ["workspace", "telemetry"] {
        // Compose reports a directory that it cannot mount.
        drop(go::mkdir_all(join(&[home, Path::new(name)]), 0o755));
    }
    go::mkdir_all(join(&[home, Path::new("langgraph")]), 0o700)
}

/// The agent API refuses to listen for its containers without a token, which
/// earlier installations lack. A value of the user stays.
pub(super) fn ensure_quantum_api_token(env: &mut Env) -> Result<()> {
    const KEY: &str = API_TOKEN_ENV;
    let process = getenv(KEY);
    if !process.trim().is_empty() {
        env.insert(KEY.to_owned(), process.trim().to_owned());
        return Ok(());
    }
    let saved = env.get(KEY).map_or("", |value| value.trim());
    if !saved.is_empty() {
        setenv(KEY, saved);
        return Ok(());
    }
    let token = config::new_quantum_api_token()?;
    config::set_env_key(config::env_path(), KEY, &token)?;
    setenv(KEY, &token);
    env.insert(KEY.to_owned(), token);
    Ok(())
}

/// The OpenShell gateway is reachable only from this machine and the internal
/// network, and the stack has no identity provider for its client. Without a
/// choice of the user, unauthenticated admission is therefore allowed once and
/// for all. An explicit value stays, including `0`, which fails closed.
pub(super) fn ensure_openshell_loopback_opt_in(env: &mut Env) -> Result<()> {
    const KEY: &str = ALLOW_UNAUTHENTICATED_ENV;
    let process = getenv(KEY);
    if !process.trim().is_empty() {
        env.insert(KEY.to_owned(), process.trim().to_owned());
        return Ok(());
    }
    let saved = env.get(KEY).map_or("", |value| value.trim());
    if !saved.is_empty() {
        setenv(KEY, saved);
        return Ok(());
    }
    let path = config::env_path();
    config::set_env_key(&path, KEY, "1")?;
    env.insert(KEY.to_owned(), "1".to_owned());
    setenv(KEY, "1");
    ui::warning(&format!(
        "Persisted {KEY}=1 in {}: the OpenShell gateway is reachable only via the internal bridge network and loopback-published ports, and this stack has no OIDC provider for the tokenless SDK client. Set it to 0 in .env to enforce authenticated admission (which fails closed until an OIDC provider is configured).",
        path.display()
    ));
    Ok(())
}

/// Telemetry in a container cannot see the host's system. Only its family is
/// recorded, no version or other detail.
pub(super) fn persist_host_os(env: &mut Env) {
    let family = host_os_family();
    if family.is_empty() {
        return;
    }
    if config::get(env, HOST_OS, "") != family
        && let Err(err) = config::set_env_key(config::env_path(), HOST_OS, family)
    {
        ui::warning(&format!("Could not set {HOST_OS} in .env: {err}"));
    }
    env.insert(HOST_OS.to_owned(), family.to_owned());
    setenv(HOST_OS, family);
}

/// Compose falls back to published credentials, which is fine for development
/// but would give anyone who can reach the services access.
pub fn check_default_credentials(env: &Env) -> Result<()> {
    let insecure = default_credentials(env);
    if insecure.is_empty() {
        return Ok(());
    }
    let path = config::env_path();
    let path = path.display();
    Err(Error::new(format!(
        "refusing to start with missing or default credentials in {path}: {}.\n\
         For a new install, delete {path} and run `decepticon onboard`.\n\
         For an initialized install, do not change database passwords in .env alone; \
         back up the engagement, run `decepticon remove`, then onboard again so credentials and volumes are recreated together.",
        insecure.join(", ")
    )))
}

/// Tells the user when the selected Ollama does not answer. The start goes on,
/// because Ollama may follow or be reachable only from the containers.
fn probe_ollama_if_selected(env: &Env) {
    let priority = env
        .get("DECEPTICON_AUTH_PRIORITY")
        .map_or(String::new(), |value| value.to_lowercase());
    let selected = priority.split(',').any(|method| method == "ollama_local");
    let base = env.get("OLLAMA_API_BASE").map_or("", |base| base.trim());
    if base.is_empty() {
        if selected {
            ui::warning(
                "ollama_local selected but OLLAMA_API_BASE is empty — skipping reachability probe.",
            );
        }
        return;
    }
    match probe_ollama(base) {
        Some(status) if status < 400 => ui::dim_text(&format!("Ollama reachable at {base}.")),
        Some(status) => ui::warning(&format!(
            "Ollama responded with {status} at {base} — verify the URL is correct."
        )),
        None => ui::warning(&format!(
            "Ollama not reachable at {base} (host-side probe). Start it with 'ollama serve' or check OLLAMA_API_BASE."
        )),
    }
}

/// The first good status of the candidate addresses, or else the last bad one.
fn probe_ollama(base: &str) -> Option<u16> {
    let client = HttpClient::new(OLLAMA_TIMEOUT);
    let mut last = None;
    for candidate in candidate_probe_urls(base) {
        let request = HttpRequest::get(format!("{candidate}/api/tags"));
        // Only the status matters, so none of the body is read.
        let Ok(response) = client.send(&Context::background(), &request, 0) else {
            continue;
        };
        last = Some(response.status);
        if response.status < 400 {
            break;
        }
    }
    last
}
