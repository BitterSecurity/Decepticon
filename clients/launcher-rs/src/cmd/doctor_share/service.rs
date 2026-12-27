use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;

use super::{SERVICES, UNKNOWN, known, share_version};
use crate::internal::compose::container_name;
use crate::internal::infracontrol::compose_project_name;
use crate::internal::platform::go::{self, Command, Context, Stream};
use crate::internal::platform::gojson::{GoValue, go_struct, unmarshal};
use crate::internal::runtime::Runtime;

const INSPECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_OUTPUT: usize = 32 * 1024;

/// Selects the fields to read, so that names, paths and environment variables
/// of the container never reach this process.
pub(super) const CONTAINER_FORMAT: &str = concat!(
    r#"{"project":{{json (index .Config.Labels "com.docker.compose.project")}},"#,
    r#""podman_project":{{json (index .Config.Labels "io.podman.compose.project")}},"#,
    r#""image":{{json .Image}},"image_ref":{{json .Config.Image}},"#,
    r#""workspace_mount":{{$mounted := false}}{{range .Mounts}}{{if eq .Destination "/workspace"}}{{$mounted = true}}{{end}}{{end}}{{json $mounted}},"#,
    r#""memory":{{json .HostConfig.Memory}},"state":{{json .State}}}"#
);
const IMAGE_FORMAT: &str =
    r#"{"architecture":{{json .Architecture}},"digests":{{json .RepoDigests}}}"#;

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ShareService {
    pub service: &'static str,
    pub state: &'static str,
    pub health: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image_release: String,
    /// Whether the image belongs to the release of this launcher.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub image_release_match: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image_digest: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub architecture: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub workspace_mount: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oom_killed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_limit_bytes: Option<i64>,
}

go_struct! {
    struct Container {
        project: String = "Project", "project";
        podman_project: String = "PodmanProject", "podman_project";
        image: String = "Image", "image";
        image_ref: String = "ImageRef", "image_ref";
        workspace_mount: Option<bool> = "WorkspaceMount", "workspace_mount";
        memory: Option<i64> = "Memory", "memory";
        state: ContainerState = "State", "state";
    }
}

go_struct! {
    struct ContainerState {
        status: String = "Status", "Status";
        oom_killed: Option<bool> = "OOMKilled", "OOMKilled";
        exit_code: Option<i64> = "ExitCode", "ExitCode";
        health: ContainerHealth = "Health", "Health";
    }
}

go_struct! {
    struct ContainerHealth {
        status: String = "Status", "Status";
    }
}

go_struct! {
    struct Image {
        architecture: String = "Architecture", "architecture";
        digests: Vec<String> = "Digests", "digests";
    }
}

pub fn inspect_all(ctx: &Context, runtime: Option<&Runtime>, version: &str) -> Vec<ShareService> {
    let ctx = ctx.with_timeout(INSPECT_TIMEOUT);
    SERVICES
        .iter()
        .map(|service| {
            runtime.map_or_else(
                || unknown(service),
                |runtime| inspect_service(&ctx, runtime, service, version),
            )
        })
        .collect()
}

fn unknown(service: &'static str) -> ShareService {
    ShareService {
        service,
        state: UNKNOWN,
        health: UNKNOWN,
        ..ShareService::default()
    }
}

/// Everything stays unknown unless the container belongs to the selected stack.
pub fn inspect_service(
    ctx: &Context,
    runtime: &Runtime,
    service: &'static str,
    version: &str,
) -> ShareService {
    let mut result = unknown(service);
    let name = container_name(service);
    let Some(found) = inspect::<Container>(ctx, runtime, "container", CONTAINER_FORMAT, &name)
    else {
        return result;
    };
    let project = match found.project.as_str() {
        "" if runtime.name == "podman" => &found.podman_project,
        project => project,
    };
    if project.is_empty() || project != compose_project_name() {
        return result;
    }
    describe_state(&mut result, &found.state);
    describe_image(&mut result, ctx, runtime, &found, version);
    if service == "sandbox" {
        result.workspace_mount = match found.workspace_mount {
            None => "",
            Some(true) => "present_owner_not_tested",
            Some(false) => "missing",
        };
    }
    result.oom_killed = found.state.oom_killed;
    result.memory_limit_bytes = found.memory.filter(|memory| *memory >= 0);
    result
}

fn describe_state(result: &mut ShareService, state: &ContainerState) {
    const ALIVE: [&str; 8] = [
        "created",
        "configured",
        "initialized",
        "running",
        "paused",
        "restarting",
        "removing",
        "stopping",
    ];
    const ENDED: [&str; 3] = ["exited", "stopped", "dead"];
    if let Some(status) = known(&state.status, &ALIVE) {
        result.state = status;
    } else if let Some(status) = known(&state.status, &ENDED) {
        result.state = status;
        result.exit_code = state.exit_code.filter(|code| (0..=255).contains(code));
    }
    if let Some(status) = known(&state.health.status, &["starting", "healthy", "unhealthy"]) {
        result.health = status;
    }
}

fn describe_image(
    result: &mut ShareService,
    ctx: &Context,
    runtime: &Runtime,
    found: &Container,
    version: &str,
) {
    let image = match result.service {
        "time-window-resumer" => "langgraph",
        service => service,
    };
    let repository = format!("ghcr.io/bittersecurity/decepticon-{image}");
    let tag = found
        .image_ref
        .strip_prefix(&repository)
        .and_then(|rest| rest.strip_prefix(':'))
        .filter(|tag| share_version(tag) != UNKNOWN);
    if let Some(tag) = tag {
        tag.clone_into(&mut result.image_release);
        let number = |version: &str| version.strip_prefix('v').unwrap_or(version).to_owned();
        result.image_release_match = match share_version(version) {
            UNKNOWN => "",
            installed if number(installed) == number(tag) => "match",
            _ => "mismatch",
        };
    }
    let image = &found.image;
    let id = image.strip_prefix("sha256:").unwrap_or(image);
    if is_digest(id) {
        result.image_id = format!("sha256:{id}");
        let id = result.image_id.clone();
        if let Some(image) = inspect::<Image>(ctx, runtime, "image", IMAGE_FORMAT, &id) {
            result.architecture =
                known(&image.architecture, &["amd64", "arm64"]).unwrap_or_default();
            result.image_digest = registry_digest(&image.digests, &repository);
        }
    }
}

fn is_digest(value: &str) -> bool {
    let hex = |c: u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
    value.len() == 64 && value.bytes().all(hex)
}

/// The digest of the official image. Other registries can name private hosts.
fn registry_digest(references: &[String], repository: &str) -> String {
    let prefix = format!("{repository}@sha256:");
    let digests = references
        .iter()
        .filter_map(|reference| reference.strip_prefix(&prefix));
    let digest = digests.into_iter().find(|digest| is_digest(digest));
    digest.map_or_else(String::new, |digest| format!("sha256:{digest}"))
}

/// Reads the selected fields of one object. What the engine writes to standard
/// error is neither kept nor shown.
fn inspect<T: GoValue>(
    ctx: &Context,
    runtime: &Runtime,
    kind: &str,
    format: &str,
    name: &str,
) -> Option<T> {
    let engine = runtime.container_bin();
    if engine.is_empty() || ctx.err().is_some() {
        return None;
    }
    let output = Capped::default();
    Command::new(
        engine,
        &["inspect", "--type", kind, "--format", format, name],
    )
    .env(runtime.apply(go::environ()))
    .stdout(Stream::Writer(Box::new(output.clone())))
    .wait_delay(Duration::from_secs(1))
    .run(ctx)
    .ok()?;
    let data = std::mem::take(&mut *output.0.lock().unwrap_or_else(PoisonError::into_inner));
    unmarshal(&data).ok()
}

/// Fails the command when it prints more than any real answer.
#[derive(Clone, Default)]
struct Capped(Arc<Mutex<Vec<u8>>>);

impl Write for Capped {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if data.len() > MAX_OUTPUT - kept.len() {
            return Err(std::io::Error::other(
                "container inspection exceeded its output limit",
            ));
        }
        kept.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
