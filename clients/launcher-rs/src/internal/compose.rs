//! Runs Docker Compose (or Podman's or nerdctl's) for the Decepticon services.

mod cli_readiness;
mod network_recovery;
mod port_recovery;
mod query;
#[cfg(all(test, unix))]
mod tests;

use std::path::{Path, PathBuf};

use super::config::{self, Env};
use super::infracontrol::{compose_command_env, compose_project_name, user_compose_override_file};
use super::platform::go::{self, Command, Context, Result, Stream};
use super::runtime::{self, Runtime};
use super::ui::NeutralWriter;

/// The Compose profiles that the launcher knows. `decepticon start` activates
/// `CLI` and `OPENSHELL`; the opscontrol daemon starts the others on demand.
pub mod profiles {
    pub const CLI: &str = "cli";
    pub const C2: &str = "c2-sliver";
    pub const AD: &str = "ad";
    pub const REVERSING: &str = "reversing";
    pub const OPENSHELL: &str = "openshell";
}

const UP: &str = "up";

#[derive(Debug, Clone, Default)]
pub struct Compose {
    pub home: PathBuf,
    pub compose_file: PathBuf,
    pub env_file: PathBuf,
    pub overlay_file: Option<PathBuf>,
    pub extra_env: Vec<String>,
    /// Chosen once, so that every call uses the same program and socket.
    pub runtime: Runtime,
}

/// Every profile, for `down`: stopping one that never ran does nothing, and
/// leaving one out would orphan its containers.
pub fn all_profiles() -> Vec<String> {
    use profiles::{AD, C2, CLI, OPENSHELL, REVERSING};
    with_profiles(&[CLI, C2, AD, REVERSING, OPENSHELL])
}

fn with_profiles<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    names
        .iter()
        .flat_map(|name| ["--profile".to_string(), name.as_ref().to_string()])
        .collect()
}

/// The container of a service, as `docker-compose.yml` names it.
pub fn container_name(service: &str) -> String {
    format!("{}-{service}", container_prefix())
}

fn container_prefix() -> String {
    let stack = go::getenv("DECEPTICON_STACK_NAME");
    match stack.trim() {
        "" => "decepticon".to_string(),
        stack => format!("decepticon-{stack}"),
    }
}

fn image_tag(version: &str) -> &str {
    let version = version.trim();
    version.strip_prefix('v').unwrap_or(version)
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(ToString::to_string).collect()
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Compose {
    /// Uses the Decepticon home directory and the runtime that answers. Without
    /// one it assumes docker, whose first command then reports the problem.
    pub fn new() -> Self {
        let runtime = runtime::detect().unwrap_or_else(|_| Runtime {
            name: "docker".to_string(),
            bin: "docker".to_string(),
            compose_args: vec!["compose".to_string()],
            ..Runtime::default()
        });
        Self::new_with_runtime(runtime)
    }

    /// Keeps the runtime that the startup checks selected.
    pub fn new_with_runtime(runtime: Runtime) -> Self {
        let home = config::decepticon_home();
        Self {
            compose_file: go::join(&[&home, Path::new("docker-compose.yml")]),
            env_file: go::join(&[&home, Path::new(".env")]),
            home,
            runtime,
            ..Self::default()
        }
    }

    /// The arguments that every Compose command starts with. The project name
    /// is explicit because the opscontrol daemon has to use the same one.
    fn base_args(&self) -> Vec<String> {
        let mut args = self.runtime.compose_args.clone();
        if args.is_empty() && self.runtime.bin.is_empty() {
            args.push("compose".to_string());
        }
        args.extend(["-p".to_string(), compose_project_name()]);
        args.extend(["-f".to_string(), path_arg(&self.compose_file)]);
        args.extend(["--env-file".to_string(), path_arg(&self.env_file)]);
        // Compose looks for the user's override only without an explicit `-f`.
        // It goes before the launcher's overlays, whose values must win.
        let overlays = user_compose_override_file(&self.compose_file)
            .into_iter()
            .chain(self.overlay_file.clone())
            .chain(self.opscontrol_overlay());
        for overlay in overlays {
            args.extend(["-f".to_string(), path_arg(&overlay)]);
        }
        args
    }

    /// Only with a bound host socket: the overlay would otherwise mount
    /// /dev/null, which looks like an unreachable daemon to the agent.
    fn opscontrol_overlay(&self) -> Option<PathBuf> {
        let overlay = go::join(&[&self.home, Path::new("docker-compose.opscontrol.yml")]);
        let bound = !go::getenv("DECEPTICON_OPSCONTROL_SOCK_HOST").is_empty();
        (bound && go::exists(&overlay)).then_some(overlay)
    }

    fn with_base(&self, args: &[String]) -> Vec<String> {
        let mut all = self.base_args();
        all.extend_from_slice(args);
        all
    }

    /// The installed version, or nothing when the marker cannot be read.
    /// Compose then uses the `latest` images.
    fn read_version(&self) -> String {
        let marker = go::join(&[&self.home, Path::new(".version")]);
        go::read_file(&marker)
            .map(|data| String::from_utf8_lossy(&data).trim().to_string())
            .unwrap_or_default()
    }

    /// The environment of every Compose command. It wins over `--env-file`, so
    /// the pinned version also replaces a stale value in `.env`.
    fn compose_env(&self) -> Result<Vec<String>> {
        let mut env = compose_command_env()?;
        let version = self.read_version();
        if !version.is_empty() {
            env.push(format!("DECEPTICON_VERSION={}", image_tag(&version)));
        }
        let mut env = self.runtime.apply(env);
        env.extend_from_slice(&self.extra_env);
        Ok(env)
    }

    fn run(&self, args: &[String]) -> Result<()> {
        let stderr = Stream::Writer(Box::new(NeutralWriter::stderr()));
        self.run_with_stderr(args, stderr)
    }

    fn run_with_stderr(&self, args: &[String], stderr: Stream) -> Result<()> {
        let mut env = self.compose_env()?;
        env.push("COMPOSE_ANSI=never".to_string());
        Command::new(&self.runtime.bin, &self.with_base(args))
            .env(env)
            .stdout(Stream::Writer(Box::new(NeutralWriter::stdout())))
            .stderr(stderr)
            .run(&Context::background())
            .map_err(|err| err.wrap(self.label(&args.join(" "))))
    }

    /// How an error names a command.
    fn label(&self, command: &str) -> String {
        format!("{} compose {command}", self.runtime.name)
    }

    /// Starts the services and waits until their health checks pass.
    /// `DECEPTICON_STARTUP_TIMEOUT_SECONDS` limits the wait.
    pub fn up<S: AsRef<str>>(&mut self, profiles: &[S]) -> Result<()> {
        let mut args = with_profiles(profiles);
        args.extend(up_args(&[]));
        self.up_with_network_recovery(args)
    }

    pub fn up_databases(&mut self) -> Result<()> {
        self.up_with_network_recovery(up_args(&["postgres", "neo4j"]))
    }

    /// The desktop has its own interface, so it needs only the agent services.
    pub fn up_desktop(&mut self) -> Result<()> {
        self.up_with_network_recovery(up_args(&["langgraph", "skillogy"]))
    }

    pub fn down(&self) -> Result<()> {
        let mut args = all_profiles();
        args.push("down".to_string());
        self.run(&args)
    }

    /// Also removes the volumes, for `decepticon remove`.
    pub fn down_and_purge(&self) -> Result<()> {
        let mut args = all_profiles();
        args.extend(strings(&["down", "--volumes", "--remove-orphans"]));
        self.run(&args)
    }

    /// Pulls the images of `version`, or of the installed one if it is empty.
    pub fn pull(&self, version: &str) -> Result<()> {
        let mut env = self.compose_env()?;
        if !version.is_empty() {
            env.push(format!("DECEPTICON_VERSION={}", image_tag(version)));
        }
        Command::new(&self.runtime.bin, &self.with_base(&strings(&["pull"])))
            .env(env)
            .stdout(Stream::Inherit)
            .stderr(Stream::Inherit)
            .run(&Context::background())
            .map_err(|err| err.wrap(self.label("pull")))
    }

    pub fn ps(&self) -> Result<()> {
        self.run(&strings(&["ps"]))
    }

    /// Follows the logs of one service, or of all if the name is empty.
    pub fn logs(&self, service: &str) -> Result<()> {
        let mut args = strings(&["logs", "-f"]);
        if !service.is_empty() {
            args.push(service.to_string());
        }
        self.run(&args)
    }

    pub fn exec(&self, service: &str, command: &[&str]) -> Result<()> {
        let mut args = strings(&["exec", "-T", service]);
        args.extend(strings(command));
        self.run(&args)
    }

    /// Serves MCP over the launcher's own standard input and output.
    pub fn run_mcp_stdio(&self) -> Result<()> {
        let args = strings(&[
            "exec",
            "-T",
            "-e",
            "DECEPTICON_SKIP_BOOT=1",
            "langgraph",
            "decepticon-mcp",
            "--transport",
            "stdio",
        ]);
        Command::new(&self.runtime.bin, &self.with_base(&args))
            .env(self.compose_env()?)
            .inherit()
            .run(&Context::background())
            .map_err(|err| err.wrap(self.label(&args.join(" "))))
    }

    /// Runs a one-off container on the launcher's terminal. `compose run` has
    /// no `--no-build`, unlike `up`.
    pub fn run_interactive(
        &self,
        profiles: &[&str],
        service: &str,
        env: &Env,
        command: &[&str],
    ) -> Result<()> {
        let mut args = with_profiles(profiles);
        args.extend(strings(&["run", "--rm"]));
        for (name, value) in env {
            args.extend(["-e".to_string(), format!("{name}={value}")]);
        }
        args.push(service.to_string());
        args.extend(strings(command));
        Command::new(&self.runtime.bin, &self.with_base(&args))
            .env(self.compose_env()?)
            .inherit()
            .run(&Context::background())
            .map_err(|err| err.wrap(self.label(&format!("run {service}"))))
    }

    /// Removes the scratch directories that older versions left at the root of
    /// the sandbox's workspace. The sandbox may not run, so failure is fine.
    pub fn clean_scratch(&self) {
        let args = strings(&[
            "exec",
            &container_name("sandbox"),
            "rm",
            "-rf",
            "/workspace/.scratch",
            "/workspace/.sessions",
        ]);
        let Ok(env) = self.compose_env() else {
            return;
        };
        let command = Command::new(self.runtime.container_bin(), &args).env(env);
        let _ = command.run(&Context::background());
    }

    /// Removes leftover containers of `run_interactive`, as far as possible.
    pub fn remove_orphaned_cli(&self) {
        let Ok(env) = self.compose_env() else {
            return;
        };
        let engine = |args: &[&str]| {
            Command::new(self.runtime.container_bin(), args)
                .env(env.clone())
                .output(&Context::background())
        };
        // Anchored, so that no container of another program matches.
        let filter = format!("name=^{}-cli", container_prefix());
        let listed = engine(&["ps", "-aq", "--filter", &filter]);
        if listed.result.is_err() {
            return;
        }
        for id in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
            let _ = engine(&["rm", "-f", id]);
        }
    }

    /// What a command in a running service prints, and how it ended: a
    /// diagnostic that exits 1 still printed its report.
    pub fn exec_capture(
        &self,
        ctx: &Context,
        service: &str,
        command: &[&str],
    ) -> (Vec<u8>, Result<()>) {
        let env = match self.compose_env() {
            Ok(env) => env,
            Err(err) => return (Vec::new(), Err(err)),
        };
        let mut args = strings(&["exec", "-T", service]);
        args.extend(strings(command));
        let output = Command::new(&self.runtime.bin, &self.with_base(&args))
            .env(env)
            .output(ctx);
        let result = output.result;
        let label = self.label(&format!("exec {service}"));
        (output.stdout, result.map_err(|err| err.wrap(label)))
    }
}

fn up_args(services: &[&str]) -> Vec<String> {
    let timeout = config::startup_timeout_seconds();
    let flags = [UP, "-d", "--no-build", "--wait", "--wait-timeout", &timeout];
    strings(&[&flags, services].concat())
}
