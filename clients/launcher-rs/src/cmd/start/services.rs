//! The Compose project of one start and the overlays that belong to it.

use std::path::{Path, PathBuf};

use super::request::Request;
use crate::cmd::compose_probe::{ProbeError, check_compose_version};
use crate::cmd::desktop_browser::{
    write_desktop_browser_overlay, write_desktop_browser_registrations_overlay,
};
use crate::cmd::desktop_runtime::{DesktopModelRuntime, write_desktop_runtime_overlay};
use crate::cmd::desktop_terminal::write_desktop_terminal_overlay;
use crate::cmd::version;
use crate::internal::compose::{Compose, profiles};
use crate::internal::config::Env;
use crate::internal::health::{probe_langgraph, wait_for_services};
use crate::internal::openshell::{ALLOW_UNAUTHENTICATED_ENV, prepare_gateway};
use crate::internal::platform::go::{self, Command, Context, Error, Result, getenv};
use crate::internal::runtime::{self, Runtime};
use crate::internal::ui;

/// The container engine, once its Compose command answers.
pub fn select_runtime() -> Result<Runtime> {
    let runtime = runtime::detect().map_err(|err| err.wrap("container runtime unavailable"))?;
    let mut args = runtime.compose_args.clone();
    args.push("version".to_owned());
    let probe = |ctx: &Context| {
        Command::new(&runtime.bin, &args)
            .env(runtime.apply(go::environ()))
            .combined_output(ctx)
    };
    match check_compose_version(&Context::background(), &runtime.name, probe) {
        Ok(()) => {}
        Err(ProbeError::TimedOut(_)) => {
            ui::info("Compose version discovery is slow; checking the actual startup command.")
        }
        Err(ProbeError::Failed(err)) => return Err(err),
    }
    Ok(runtime)
}

/// The overlays that this start wrote. They can name private files, so they are
/// removed when it ends.
#[derive(Default)]
struct Overlays(Vec<PathBuf>);

impl Overlays {
    /// Compose gets the newest overlay only. Each one repeats the one before.
    fn newest(&self) -> Option<&Path> {
        self.0.last().map(PathBuf::as_path)
    }
}

impl Drop for Overlays {
    fn drop(&mut self) {
        for path in &self.0 {
            // Only a leftover file would follow, which the next start ignores.
            drop(std::fs::remove_file(path));
        }
    }
}

pub struct Stack {
    pub compose: Compose,
    gateway_profile: String,
    _overlays: Overlays,
}

impl Stack {
    pub fn new(request: &Request<'_>, runtime: Runtime, home: &Path) -> Result<Self> {
        let mut compose = Compose::new_with_runtime(runtime);
        let overlays = write_overlays(request, home)?;
        compose.overlay_file = overlays.newest().map(Path::to_path_buf);
        if let Some(desktop) = &request.desktop {
            compose.extra_env = desktop_environment(desktop);
        }
        let (gateway_profile, label) = prepare_gateway(home, &compose.runtime).map_err(|err| {
            Error::new(format!(
                "prepare OpenShell gateway: {err}; inspect with `decepticon doctor`"
            ))
        })?;
        ui::info(&format!("Sandbox boundary · OpenShell gateway: {label}"));
        if getenv(ALLOW_UNAUTHENTICATED_ENV).trim() != "1" {
            ui::warning(&format!(
                "OpenShell admission is authenticated and this stack has no OIDC provider configured, so the default openshell provider will fail with UNAUTHENTICATED. Set {ALLOW_UNAUTHENTICATED_ENV}=1 in .env only for the loopback-only local-dev opt-in."
            ));
        }
        Ok(Self {
            compose,
            gateway_profile,
            _overlays: overlays,
        })
    }

    /// Starts the services and waits until the agent answers.
    pub fn start(&mut self, ctx: &Context, request: &Request<'_>, env: &mut Env) -> Result<()> {
        let gateway = self.gateway_profile.as_str();
        let started = if request.mode.is_service() {
            let up = self.compose.up(&[gateway]);
            up.and_then(|()| self.compose.up_desktop())
        } else {
            self.compose.up(&[profiles::CLI, gateway])
        };
        started.map_err(|err| {
            Error::new(format!(
                "start services: {err}; inspect with `decepticon doctor` and `decepticon logs` (services kept)"
            ))
        })?;
        self.compose.refresh_ports(env);
        wait_until_ready(ctx, &self.compose, env, request.mode.is_existing()).map_err(|err| {
            Error::new(format!(
                "service readiness: {err}; inspect `decepticon doctor` and `decepticon logs` (services kept)"
            ))
        })
    }
}

/// The conversation reaches the agent from its own container. Clients on the
/// host use the published port, so for them that one has to work.
pub(super) fn wait_until_ready(
    ctx: &Context,
    compose: &Compose,
    env: &Env,
    for_host: bool,
) -> Result<()> {
    wait_for_services(ctx, |ctx| {
        if for_host {
            probe_langgraph(ctx, env)
        } else {
            compose.probe_cli(ctx)
        }
    })
}

fn write_overlays(request: &Request<'_>, home: &Path) -> Result<Overlays> {
    let mode = &request.mode;
    let mut overlays = Overlays::default();
    if let Some(desktop) = &request.desktop {
        overlays
            .0
            .push(write_desktop_runtime_overlay(home, desktop)?);
    }
    if !mode.browser_descriptor.is_empty() {
        let source = Path::new(mode.browser_descriptor);
        let overlay =
            write_desktop_browser_overlay(home, source, mode.engagement, overlays.newest())?;
        overlays.0.push(overlay);
    }
    if !mode.browser_registrations.is_empty() {
        let source = Path::new(mode.browser_registrations);
        let overlay = write_desktop_browser_registrations_overlay(home, source, overlays.newest())?;
        overlays.0.push(overlay);
    }
    if let Some(owner) = &request.terminal {
        let overlay = write_desktop_terminal_overlay(home, overlays.newest(), owner)?;
        overlays.0.push(overlay);
    }
    Ok(overlays)
}

fn desktop_environment(desktop: &DesktopModelRuntime) -> Vec<String> {
    let mut env = vec![format!("DECEPTICON_DESKTOP_MODEL={}", desktop.model)];
    let version = version();
    if !version.is_empty() && version != "dev" {
        let tag = version.strip_prefix('v').unwrap_or(&version);
        env.push(format!("DECEPTICON_VERSION={tag}"));
    }
    if !desktop.secret.is_empty() {
        env.push(format!("DECEPTICON_DESKTOP_API_KEY={}", desktop.secret));
    }
    env
}
