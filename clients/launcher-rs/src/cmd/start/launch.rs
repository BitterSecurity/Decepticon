//! The engagement of a start, and what happens on it once the services run.

use std::path::Path;

use super::request::Request;
use crate::cmd::desktop_sandbox::check_desktop_sandbox_mount;
use crate::cmd::infracontrol::ensure_running;
use crate::cmd::version;
use crate::internal::compose::{Compose, profiles};
use crate::internal::config::{self, Env};
use crate::internal::engagement::{Choice, resolve_existing_at, select};
use crate::internal::infracontrol::record_engagement_workspace;
use crate::internal::inventory;
use crate::internal::platform::go::{Error, Result, getenv, setenv};
use crate::internal::ui;

const DEFAULT_POSTGRES_PORT: u16 = 5432;

/// Tells the runtime and the engagement tools which engagement `/workspace`
/// holds.
pub(super) const RUNTIME_ENGAGEMENT: &str = "DECEPTICON_RUNTIME_ENGAGEMENT";

pub fn select_engagement(request: &Request<'_>, env: &Env, home: &Path) -> Result<Choice> {
    let choice = if request.mode.is_existing() {
        let documents = getenv("DECEPTICON_DESKTOP_WORKSPACE");
        resolve_existing_at(home, request.mode.engagement, documents)?
    } else {
        select(home, &inventory_dsn(env))?
    };
    ui::info("Mode: Red · Decepticon");
    ui::info(if choice.authorization_confirmed {
        "Target scope loaded. Red enforces this scope; /mode plan is optional."
    } else {
        "No engagement scope: create the engagement with targets, or import plan/roe.json with /scope import <file> --confirm. Optional planning: /mode plan."
    });
    Ok(choice)
}

/// The asset inventory in the stack's own Postgres, which Compose publishes on
/// the loopback interface.
pub(super) fn inventory_dsn(env: &Env) -> String {
    let configured = config::get(env, "POSTGRES_PORT", "");
    let port = match configured.trim().parse::<i64>() {
        // No address has such a port, so there is no inventory to ask.
        Ok(port) if port > i64::from(u16::MAX) => return String::new(),
        Ok(port) => u16::try_from(port).unwrap_or(0),
        Err(_) => 0,
    };
    let port = if port == 0 {
        DEFAULT_POSTGRES_PORT
    } else {
        port
    };
    let password = config::get(env, "POSTGRES_PASSWORD", "decepticon");
    inventory::dsn("127.0.0.1", port, "decepticon", &password, "litellm")
}

/// Declares the engagement to Compose and to the infrastructure daemon.
pub fn bind_engagement(
    request: &Request<'_>,
    env: &Env,
    home: &Path,
    choice: &Choice,
) -> Result<()> {
    let workspace = &choice.workspace_path;
    setenv(
        "DECEPTICON_ENGAGEMENT_WORKSPACE",
        &workspace.to_string_lossy(),
    );
    bind_runtime_engagement(&choice.engagement);
    record_engagement_workspace(&choice.engagement, workspace)
        .map_err(|err| err.wrap("record engagement workspace for opscontrol"))?;
    if request.mode.is_existing() {
        let stack = getenv("DECEPTICON_STACK_NAME");
        check_desktop_sandbox_mount(env, stack.trim(), home, request.mode.engagement, workspace)?;
    }
    // Before the services, which mount the daemon's socket. Without it only
    // the tools that start further containers fail.
    match ensure_running() {
        Ok(socket) => setenv("DECEPTICON_OPSCONTROL_SOCK_HOST", &socket.to_string_lossy()),
        Err(err) => ui::warning(&format!("infracontrol daemon not started: {err}")),
    }
    Ok(())
}

/// Every way to start declares the engagement here, so nothing after it has to
/// know which one it was.
pub(super) fn bind_runtime_engagement(engagement: &str) {
    setenv(RUNTIME_ENGAGEMENT, engagement);
}

/// Tells the desktop app that it can connect, and to what.
pub fn announce_service(request: &Request<'_>, choice: &Choice) -> Result<()> {
    if let Some(owner) = &request.terminal {
        let receipt =
            serde_json::to_string(&owner.receipt()?).map_err(|err| Error::new(err.to_string()))?;
        ui::print_raw(&format!("DECEPTICON_DESKTOP_TERMINAL={receipt}\n"));
    }
    ui::success(&format!(
        "Desktop agent service ready for {}",
        choice.engagement
    ));
    ui::print_raw(&format!(
        "DECEPTICON_DESKTOP_ASSISTANT={}\n",
        choice.assistant_id
    ));
    Ok(())
}

/// Opens the conversation, or tells how to do it later. The services keep
/// running afterwards, because starting them again takes more than a minute.
pub fn open_conversation(
    request: &Request<'_>,
    env: &Env,
    choice: &Choice,
    compose: &Compose,
) -> Result<()> {
    let name = &choice.engagement;
    if request.mode.background {
        ui::success(&format!(
            "Engagement {name} ready in the background (thread: {}).",
            request.thread_hint()
        ));
        ui::dim_text(&format!(
            "Attach with 'decepticon attach {name}'. Services kept running."
        ));
        return Ok(());
    }
    let session = session_environment(request, env, choice);
    if let Err(err) = compose.run_interactive(&[profiles::CLI], "cli", &session, &[]) {
        ui::warning(&format!("CLI exited with error: {err}"));
        return Err(err.wrap("cli"));
    }
    ui::dim_text("CLI exited. Services kept running — run 'decepticon stop' to shut down.");
    Ok(())
}

fn session_environment(request: &Request<'_>, env: &Env, choice: &Choice) -> Env {
    let mut session = Env::new();
    let mut set = |name: &str, value: &str| {
        session.insert(name.to_owned(), value.to_owned());
    };
    set("DECEPTICON_VERSION", &version());
    set("DECEPTICON_ASSISTANT_ID", &choice.assistant_id);
    set("DECEPTICON_RUN_MODE", &choice.mode);
    set("DECEPTICON_ENGAGEMENT", &choice.engagement);
    set("DECEPTICON_WORKSPACE_PATH", "/workspace");
    for name in ["DECEPTICON_TUI", "DECEPTICON_MOUSE"] {
        let value = config::get(env, name, "");
        if !value.is_empty() {
            set(name, &value);
        }
    }
    if !choice.target.is_empty() {
        set("DECEPTICON_TARGET", &choice.target);
        set("DECEPTICON_TARGET_TYPE", "direct_scope");
    }
    if choice.authorization_confirmed {
        set("DECEPTICON_AUTHORIZATION_CONFIRMED", "true");
    }
    request.apply_to(&mut session);
    session
}
