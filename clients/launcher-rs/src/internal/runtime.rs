//! Port of `clients/launcher/internal/runtime`: which container engine to use.
//!
//! The first usable choice wins: `$DECEPTICON_CONTAINER_RUNTIME`, then docker,
//! podman and nerdctl, each only when `<bin> info` succeeds.

use std::fmt;
use std::path::Path;

use crate::internal::platform::go::{self, Command, Context, Error, Result};
use crate::internal::platform::goos;

/// A snapshot of the detected container runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Runtime {
    /// `docker`, `podman` or `nerdctl`.
    pub name: String,
    /// The binary that runs Compose; `podman-compose` when that wrapper is used.
    pub bin: String,
    /// The binary for direct commands such as `inspect`, `ps` and `rm`.
    pub engine_bin: String,
    /// What precedes Compose sub-arguments; empty for `podman-compose`.
    pub compose_args: Vec<String>,
    /// The Docker-API socket of Podman; empty for native Docker.
    pub docker_host: String,
    pub rootless: bool,
    /// The engine's reported version, for diagnostics.
    pub version: String,
}

/// Runs the selection rules.
pub fn detect() -> Result<Runtime> {
    detect_context(&Context::background())
}

/// Bounds the engine and provider probes by the caller's deadline.
pub fn detect_context(ctx: &Context) -> Result<Runtime> {
    let forced = go::getenv("DECEPTICON_CONTAINER_RUNTIME")
        .trim()
        .to_lowercase();
    if !forced.is_empty() {
        return detect_forced(ctx, &forced);
    }
    for name in ["docker", "podman", "nerdctl"] {
        ctx.check()?;
        if let Ok(runtime) = probe(ctx, name) {
            return Ok(runtime);
        }
    }
    ctx.check()?;
    Err(Error::new(
        "no container runtime found on PATH (looked for docker, podman, nerdctl)",
    ))
}

fn detect_forced(ctx: &Context, forced: &str) -> Result<Runtime> {
    if !matches!(forced, "docker" | "podman" | "nerdctl") {
        return Err(Error::new(format!(
            "DECEPTICON_CONTAINER_RUNTIME={} is not one of docker|podman|nerdctl",
            go::quote(forced)
        )));
    }
    probe(ctx, forced).map_err(|err| {
        ctx.err().unwrap_or_else(|| {
            err.wrap(format!(
                "DECEPTICON_CONTAINER_RUNTIME={forced} requested but unusable"
            ))
        })
    })
}

fn probe(ctx: &Context, name: &str) -> Result<Runtime> {
    let bin = go::look_path(name)
        .map_err(|_| Error::new(format!("{name} not on PATH")))?
        .display()
        .to_string();
    // The binary alone proves nothing: Docker Desktop may be stopped.
    Command::new(&bin, &["info"])
        .run(ctx)
        .map_err(|err| err.wrap(format!("{name} installed but daemon not reachable")))?;
    let mut runtime = Runtime {
        name: name.to_string(),
        bin: bin.clone(),
        engine_bin: bin.clone(),
        compose_args: vec!["compose".to_string()],
        docker_host: String::new(),
        version: version_string(ctx, &bin),
        rootless: rootless(ctx, &bin, name),
    };
    if name == "podman" {
        select_podman_compose(ctx, &mut runtime);
    }
    ctx.check()?;
    Ok(runtime)
}

/// Finds Podman's Docker-API socket, and the separate `podman-compose` wrapper
/// that Podman before 4.4 needs.
fn select_podman_compose(ctx: &Context, runtime: &mut Runtime) {
    let socket = podman_socket();
    if !socket.is_empty() {
        runtime.docker_host = format!("unix://{socket}");
    }
    let builtin = Command::new(&runtime.bin, &["compose", "--help"]).run(ctx);
    if builtin.is_err()
        && let Ok(wrapper) = go::look_path("podman-compose")
    {
        runtime.bin = wrapper.display().to_string();
        runtime.compose_args.clear();
    }
}

impl Runtime {
    /// The engine executable, also when Compose uses a wrapper.
    pub fn container_bin(&self) -> &str {
        if self.engine_bin.is_empty() {
            &self.bin
        } else {
            &self.engine_bin
        }
    }

    /// `env` plus the variables this runtime needs. A `DOCKER_HOST` the caller
    /// already set wins.
    pub fn apply(&self, mut env: Vec<String>) -> Vec<String> {
        if !self.docker_host.is_empty() && !env.iter().any(|pair| pair.starts_with("DOCKER_HOST="))
        {
            env.push(format!("DOCKER_HOST={}", self.docker_host));
        }
        env
    }
}

/// An existing Podman API socket: rootless first, then the rootful default.
fn podman_socket() -> String {
    let mut candidates = Vec::new();
    let xdg = go::getenv("XDG_RUNTIME_DIR");
    if !xdg.is_empty() {
        candidates.push(Path::new(&xdg).join("podman").join("podman.sock"));
    }
    // Some distributions do not export XDG_RUNTIME_DIR to interactive shells.
    #[cfg(unix)]
    candidates.push(
        Path::new("/run/user")
            .join(rustix::process::getuid().as_raw().to_string())
            .join("podman")
            .join("podman.sock"),
    );
    candidates.push("/run/podman/podman.sock".into());
    candidates
        .into_iter()
        .find(|path| go::exists(path))
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

fn info_format(ctx: &Context, bin: &str, format: &str) -> Option<String> {
    let done = Command::new(bin, &["info", "--format", format]).output(ctx);
    done.result
        .is_ok()
        .then(|| String::from_utf8_lossy(&done.stdout).into_owned())
}

/// Whether the engine runs without root. Docker Desktop counts as rootless.
fn rootless(ctx: &Context, bin: &str, name: &str) -> bool {
    match name {
        "podman" => match info_format(ctx, bin, "{{.Host.Security.Rootless}}") {
            Some(out) => out.trim() == "true",
            // Older Podman lacks that key; one installed below $HOME is rootless.
            None => bin.starts_with(&go::getenv("HOME")),
        },
        "docker" if goos() != "linux" => true,
        "docker" | "nerdctl" => info_format(ctx, bin, "{{.SecurityOptions}}")
            .is_some_and(|options| options.contains("rootless")),
        _ => false,
    }
}

fn version_string(ctx: &Context, bin: &str) -> String {
    let server = Command::new(bin, &["version", "--format", "{{.Server.Version}}"]).output(ctx);
    let out = if server.result.is_err() || server.stdout.is_empty() {
        let client = Command::new(bin, &["--version"]).output(ctx);
        if client.result.is_err() {
            return "unknown".to_string();
        }
        client.stdout
    } else {
        server.stdout
    };
    String::from_utf8_lossy(&out).trim().to_string()
}

/// One line for the onboarding system check and `decepticon version`.
impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        if !self.version.is_empty() {
            write!(f, " · {}", self.version)?;
        }
        if self.rootless {
            f.write_str(" · rootless")?;
        }
        if !self.docker_host.is_empty() {
            write!(f, " · socket={}", self.docker_host)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
