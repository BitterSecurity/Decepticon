//! Keeps one engagement from opening a stack whose `/workspace` belongs to
//! another.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::logs::langgraph_base_url;
use crate::internal::config::Env;
use crate::internal::engagement::{default_logs_client, find_busy_thread};
use crate::internal::platform::go::{self, Command, Context, Error, Result, clean, join};
use crate::internal::platform::gojson::{go_struct, unmarshal};
use crate::internal::platform::goos;
use crate::internal::runtime::{self, Runtime};
use crate::internal::ui;

#[cfg(test)]
mod tests;

const RUN_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

go_struct! {
    struct DockerMount = "cmd.dockerMount" {
        source: String = "Source", "Source";
        destination: String = "Destination", "Destination";
    }
}

struct WorkspaceContainer {
    running: bool,
    /// The host directory at `/workspace`, or empty without such a mount.
    workspace: String,
}

fn is_workspace(source: &str, expected: &Path) -> bool {
    is_workspace_on(goos(), source, &expected.to_string_lossy())
}

fn is_workspace_on(goos: &str, source: &str, expected: &str) -> bool {
    if goos != "windows" {
        return clean(Path::new(source)) == clean(Path::new(expected));
    }
    windows_path(source) == windows_path(expected)
}

/// One spelling for the ways in which the engine names a Windows path.
fn windows_path(value: &str) -> PathBuf {
    let mut value = value.to_lowercase().replace('\\', "/");
    for prefix in ["/run/desktop/mnt/host", "/host_mnt"] {
        if let Some(rest) = value.strip_prefix(prefix)
            && rest.starts_with('/')
        {
            value = rest.to_owned();
        }
    }
    if value.as_bytes().get(1) == Some(&b':') {
        value = format!("/{}", value.replacen(':', "", 1));
    }
    clean(Path::new(&value))
}

fn workspace_mount_source(mounts: &str) -> Result<String> {
    let mounts: Vec<DockerMount> =
        unmarshal(mounts.as_bytes()).map_err(|err| err.wrap("read existing sandbox mounts"))?;
    let workspace = mounts
        .into_iter()
        .find(|mount| mount.destination == "/workspace");
    Ok(workspace.map(|mount| mount.source).unwrap_or_default())
}

/// `None` when the container does not exist.
fn inspect_container(runtime: &Runtime, name: &str) -> Result<Option<WorkspaceContainer>> {
    const FORMAT: &str = "{{.State.Running}} {{json .Mounts}}";
    let args = ["inspect", "--type", "container", "--format", FORMAT, name];
    let output = Command::new(runtime.container_bin(), &args)
        .env(runtime.apply(go::environ()))
        .combined_output(&Context::background());
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    if output.result.is_err() {
        if text.contains("No such object") || text.contains("No such container") {
            return Ok(None);
        }
        return Err(Error::new(format!("inspect {name}: {text}")));
    }
    let (running, mounts) = text.split_once(' ').unwrap_or((text, ""));
    Ok(Some(WorkspaceContainer {
        running: running == "true",
        workspace: workspace_mount_source(mounts)?,
    }))
}

/// The engagement that is about to use the stack.
struct Attach<'a> {
    engagement: &'a str,
    expected: &'a Path,
    shared: PathBuf,
}

/// A sandbox on the shared workspace was started outside the launcher, such as
/// with `docker compose up -d sandbox`. While no run is active, Compose may
/// recreate it with the workspace of the engagement.
pub fn check_desktop_sandbox_mount(
    env: &Env,
    stack: &str,
    home: &Path,
    engagement: &str,
    expected: &Path,
) -> Result<()> {
    let prefix = match stack {
        "" => "decepticon-".to_owned(),
        stack => format!("decepticon-{stack}-"),
    };
    let runtime = runtime::detect().map_err(|err| err.wrap("inspect existing sandbox"))?;
    let Some(sandbox) = inspect_container(&runtime, &format!("{prefix}sandbox"))? else {
        return Ok(());
    };
    let workspace = &sandbox.workspace;
    if workspace.is_empty() {
        return Err(
            "workspace_mount_missing: the existing OSS sandbox has no /workspace mount".into(),
        );
    }
    if is_workspace(workspace, expected) {
        return Ok(());
    }
    let attach = Attach {
        engagement,
        expected,
        shared: join(&[home, Path::new("workspace")]),
    };
    if !is_workspace(workspace, &attach.shared) {
        return Err(attach.isolated("sandbox", workspace));
    }
    let outside = format!(
        "the running sandbox mounts the shared workspace {workspace} because it was started outside the launcher, but engagement {engagement} needs {}",
        expected.display()
    );
    if let Some(langgraph) = inspect_container(&runtime, &format!("{prefix}langgraph"))? {
        attach.check_langgraph(env, &langgraph, &outside)?;
    }
    ui::warning(&format!(
        "Recreating the sandbox for engagement {engagement}: {outside}."
    ));
    Ok(())
}

impl Attach<'_> {
    fn retry(&self) -> String {
        format!("decepticon attach {}", self.engagement)
    }

    fn isolated(&self, service: &str, source: &str) -> Error {
        Error::new(format!(
            "workspace_mount_mismatch: the running {service} mounts {source} at /workspace, but engagement {} needs {}. \
             That workspace belongs to another engagement and stays isolated, so it is not replaced automatically; \
             run 'decepticon stop', then '{}'",
            self.engagement,
            self.expected.display(),
            self.retry()
        ))
    }

    fn check_langgraph(
        &self,
        env: &Env,
        langgraph: &WorkspaceContainer,
        outside: &str,
    ) -> Result<()> {
        let workspace = &langgraph.workspace;
        if !workspace.is_empty()
            && !is_workspace(workspace, &self.shared)
            && !is_workspace(workspace, self.expected)
        {
            return Err(self.isolated("langgraph", workspace));
        }
        if !langgraph.running {
            return Ok(());
        }
        let ctx = Context::background().with_timeout(RUN_CHECK_TIMEOUT);
        let retry = self.retry();
        let busy = find_busy_thread(&ctx, &default_logs_client(), &langgraph_base_url(env));
        match busy {
            Err(err) => Err(Error::new(format!(
                "workspace_mount_mismatch: {outside}. Recreating it could interrupt a run, and LangGraph could not confirm that none is active ({err}); run 'decepticon stop', then '{retry}'"
            ))),
            Ok(thread) if !thread.is_empty() => Err(Error::new(format!(
                "workspace_mount_mismatch: {outside}. Recreating it now would interrupt the active run on thread {thread}; let it finish or run 'decepticon cancel {thread}', then '{retry}'"
            ))),
            Ok(_) => Ok(()),
        }
    }
}
