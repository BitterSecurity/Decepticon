use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::bhce_digest::{FreeMemory, free_memory};
use super::error::{check_output, wrap};
use super::gostd::{abs, join};
use super::labels::labeled_compose_override;
use super::workspace::engagement_workspace;
use super::{
    Backend, Context, Error, Handle, WorkloadState, WorkloadStatus, compose_command_env,
    compose_project_name,
};
use crate::internal::config;
use crate::internal::platform::go::{Command, clean, quote};
use crate::internal::runtime::{self, Runtime};

const OVERRIDE_NAME: &str = "docker-compose.override.yml";

pub(super) type InstallationProbe = Box<dyn Fn(&Context) -> Result<bool, Error> + Send + Sync>;
pub(super) type QueryRunner =
    Box<dyn Fn(&Context, &[String], &str) -> Result<Vec<u8>, Error> + Send + Sync>;

#[derive(Debug, Clone)]
struct WorkloadRun {
    engagement: String,
    run_id: String,
}

/// Runs `docker compose` to start and stop workloads. Profile resolution,
/// health checks and waiting stay in upstream compose (ADR-0006 §5').
pub struct DockerComposeBackend {
    /// `-f` for every compose call.
    pub compose_file: PathBuf,
    /// `--env-file` for every compose call.
    pub env_file: PathBuf,
    /// Daemon overlays, merged after the user's override.
    pub extra_files: Vec<PathBuf>,
    /// `--wait-timeout` of `up`. BHCE cold starts run migrations and an index
    /// build, hence the 180 s default.
    pub wait_timeout_seconds: u64,
    pub runtime: Runtime,
    pub(super) probe_bhce_installation: Option<InstallationProbe>,
    pub(super) run_bhce_query: Option<QueryRunner>,
    pub(super) free_memory: FreeMemory,
    runs: Mutex<HashMap<String, WorkloadRun>>,
}

/// The documented user override next to the base compose file, when it exists.
///
/// An explicit `-f` turns off compose's own override discovery, so callers must
/// list the file or user settings (for example sandbox network isolation) are
/// silently ignored. Anything present at that path is returned, including a
/// dangling link, a directory or an unreadable file: compose then fails loudly
/// instead of starting without the user's settings.
#[must_use]
pub fn user_compose_override_file(compose_file: &Path) -> Option<PathBuf> {
    let named = clean(Path::new(compose_file.to_string_lossy().trim()));
    if named == Path::new(".") || named.file_name().is_some_and(|name| name == OVERRIDE_NAME) {
        return None;
    }
    let named = abs(&named).unwrap_or(named);
    let candidate = join(named.parent().unwrap_or(&named), [OVERRIDE_NAME]);
    match std::fs::symlink_metadata(&candidate) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some(candidate),
    }
}

fn new_run_id() -> String {
    // A version 4 UUID fixes bits only in bytes 6 and 8; the first six and last
    // six bytes are random.
    let id = uuid::Uuid::new_v4();
    let bytes = id.as_bytes();
    let random = bytes[..6].iter().chain(&bytes[10..]);
    random.map(|byte| format!("{byte:02x}")).collect()
}

impl DockerComposeBackend {
    /// A backend with the standard `$DECEPTICON_HOME` paths and the detected
    /// container runtime.
    pub fn new() -> Result<Self, Error> {
        let runtime = runtime::detect().map_err(|error| wrap("select container runtime", error))?;
        let home = config::decepticon_home();
        Ok(Self::with_files(
            join(&home, ["docker-compose.yml"]),
            join(&home, [".env"]),
            runtime,
        ))
    }

    /// A backend for explicit files and an already selected runtime.
    #[must_use]
    pub fn with_files(compose_file: PathBuf, env_file: PathBuf, runtime: Runtime) -> Self {
        Self {
            compose_file,
            env_file,
            extra_files: Vec::new(),
            wait_timeout_seconds: 180,
            runtime,
            probe_bhce_installation: None,
            run_bhce_query: None,
            free_memory,
            runs: Mutex::new(HashMap::new()),
        }
    }

    fn runs(&self) -> MutexGuard<'_, HashMap<String, WorkloadRun>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The shared prefix of every compose call. The project name comes from the
    /// same function the launcher uses, so either side can adopt containers the
    /// other created. The user's override merges over the base file; the daemon's
    /// overlays stay last so their values win.
    pub(super) fn base_args(&self) -> Vec<String> {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let mut args = self.runtime.compose_args.clone();
        args.extend([
            "-p".to_owned(),
            compose_project_name(),
            "-f".to_owned(),
            text(&self.compose_file),
            "--env-file".to_owned(),
            text(&self.env_file),
        ]);
        let user_override = user_compose_override_file(&self.compose_file);
        for file in user_override.iter().chain(&self.extra_files) {
            args.extend(["-f".to_owned(), text(file)]);
        }
        args
    }

    /// The environment every compose and engine call of this backend gets.
    fn environment(&self) -> Result<Vec<String>, Error> {
        Ok(self.runtime.apply(compose_command_env()?))
    }

    /// A compose command. With podman-compose this is the wrapper.
    pub(super) fn command(&self, args: &[String]) -> Result<Command, Error> {
        Ok(Command::new(&self.runtime.bin, args).env(self.environment()?))
    }

    /// A direct container command, always on the engine itself.
    pub(super) fn engine_command(&self, args: &[String]) -> Result<Command, Error> {
        Ok(Command::new(self.runtime.container_bin(), args).env(self.environment()?))
    }

    /// The services that only `workload`'s profile activates. Compose always
    /// selects services without a profile, so labelling the plain profile list
    /// would also claim the management plane.
    fn profile_exclusive_services(
        &self,
        ctx: &Context,
        workload: &str,
    ) -> Result<Vec<String>, Error> {
        let with_profile = self
            .list_services(ctx, workload)
            .map_err(|error| wrap(&format!("list services for profile {workload}"), error))?;
        let defaults = self
            .list_services(ctx, "")
            .map_err(|error| wrap("list default services", error))?;
        Ok(with_profile
            .into_iter()
            .filter(|service| !defaults.contains(service))
            .collect())
    }

    fn list_services(&self, ctx: &Context, profile: &str) -> Result<Vec<String>, Error> {
        let mut args = self.base_args();
        if !profile.is_empty() {
            args.extend(["--profile".to_owned(), profile.to_owned()]);
        }
        args.extend(["config".to_owned(), "--services".to_owned()]);
        let listed = self.command(&args)?.output(ctx);
        if let Err(error) = listed.result {
            // With an invalid user override this is the first compose call, and
            // compose's diagnostic names the file.
            let diagnostic = String::from_utf8_lossy(&listed.stderr);
            let detail = if listed.stderr.is_empty() {
                String::new()
            } else {
                format!(": {}", diagnostic.trim())
            };
            return Err(Error::new(format!(
                "compose config --services profile={}: {error}{detail}",
                quote(profile)
            )));
        }
        Ok(String::from_utf8_lossy(&listed.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Runs the checks a workload needs first and returns the variables its
    /// `up` gets on top of the shared environment.
    fn prepare(
        &self,
        ctx: &Context,
        workload: &str,
        engagement_id: &str,
    ) -> Result<Vec<String>, Error> {
        match workload {
            "ad" => {
                self.reject_persisted_bhce_recreate(ctx)?;
                let secret = self.prepare_bhce_admin_for_activation(ctx)?;
                Ok(vec![format!("BHCE_DEFAULT_ADMIN_PASSWORD={secret}")])
            }
            "reversing" => {
                let workspace = engagement_workspace(engagement_id)?;
                Ok(vec![format!(
                    "DECEPTICON_ENGAGEMENT_WORKSPACE={}",
                    workspace.display()
                )])
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Runs one engine command on the workload's containers.
    fn on_containers(
        &self,
        ctx: &Context,
        verb: &[&str],
        containers: &[String],
        what: &str,
    ) -> Result<(), Error> {
        let mut args: Vec<String> = verb.iter().map(|&word| word.to_owned()).collect();
        args.extend_from_slice(containers);
        check_output(&self.engine_command(&args)?.combined_output(ctx), what)
    }

    fn labeled_containers(
        &self,
        ctx: &Context,
        workload: &str,
        run: &WorkloadRun,
    ) -> Result<Vec<String>, Error> {
        let mut args = vec!["ps".to_owned(), "-aq".to_owned()];
        for (label, value) in [
            ("engagement", run.engagement.as_str()),
            ("run", &run.run_id),
            ("workload", workload),
        ] {
            args.push("--filter".to_owned());
            args.push(format!("label=decepticon.{label}={value}"));
        }
        let listed = self.engine_command(&args)?.output(ctx);
        listed
            .result
            .map_err(|error| wrap("list workload containers", error))?;
        Ok(String::from_utf8_lossy(&listed.stdout)
            .split_whitespace()
            .map(str::to_owned)
            .collect())
    }
}

impl Backend for DockerComposeBackend {
    fn name(&self) -> &str {
        "docker-compose"
    }

    /// Runs `docker compose --profile <workload> up -d --wait`.
    ///
    /// `--no-recreate` is load-bearing: adding a profile changes compose's
    /// per-service config hash, and without the flag compose would recreate
    /// every live container mid-engagement. A workload only ever adds services.
    fn start(&self, ctx: &Context, workload: &str, engagement_id: &str) -> Result<Handle, Error> {
        if engagement_id.is_empty() {
            return Err(Error::new(format!(
                "workload {workload} requires an engagement id"
            )));
        }
        let extra_env = self.prepare(ctx, workload, engagement_id)?;
        let services = self.profile_exclusive_services(ctx, workload)?;
        let run_id = new_run_id();
        let labels = labeled_compose_override(&services, workload, engagement_id, &run_id)?;
        let mut args = self.base_args();
        args.extend(["-f".to_owned(), labels.to_string_lossy().into_owned()]);
        args.extend(["--profile".to_owned(), workload.to_owned()]);
        args.extend(
            [
                "up",
                "-d",
                "--no-build",
                "--no-recreate",
                "--wait",
                "--wait-timeout",
            ]
            .map(str::to_owned),
        );
        args.push(self.wait_timeout_seconds.to_string());
        let mut env = self.environment()?;
        env.extend(extra_env);
        let up = Command::new(&self.runtime.bin, &args).env(env);
        check_output(
            &up.combined_output(ctx),
            &format!("compose up --profile {workload}"),
        )?;
        let run = WorkloadRun {
            engagement: engagement_id.to_owned(),
            run_id,
        };
        self.runs().insert(workload.to_owned(), run);
        Ok(Handle {
            workload: workload.to_owned(),
            state: WorkloadState::Running,
            engagement_id: engagement_id.to_owned(),
        })
    }

    /// Stops and removes only the containers this daemon labelled for the
    /// workload's run. The management plane is never a target, and named volumes
    /// survive, so BHCE data is kept across stop and start. `compose down` is not
    /// used because it acts on the whole project whatever the profile.
    fn stop(&self, ctx: &Context, workload: &str) -> Result<(), Error> {
        let Some(run) = self.runs().get(workload).cloned() else {
            return Err(Error::new(format!(
                "workload {workload} has no run label; refusing unscoped teardown"
            )));
        };
        let containers = self.labeled_containers(ctx, workload, &run)?;
        if !containers.is_empty() {
            self.on_containers(ctx, &["stop"], &containers, "stop workload containers")?;
            self.on_containers(
                ctx,
                &["rm", "-f"],
                &containers,
                "remove workload containers",
            )?;
        }
        self.runs().remove(workload);
        Ok(())
    }

    /// The daemon owns every state change, so its registry is the source of
    /// truth and no `compose ps` round trip is made.
    fn list(&self, _ctx: &Context) -> Result<Vec<WorkloadStatus>, Error> {
        Ok(Vec::new())
    }
}
