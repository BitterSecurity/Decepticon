//! Ownership of the sandbox terminal. The request comes from the desktop app on
//! the host, never from an agent or a browser.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::desktop_overlay;
use crate::internal::platform::go::{self, Command, Context, Error, Result, getenv};
use crate::internal::platform::gojson::{go_struct, marshal, unmarshal};
use crate::internal::runtime;

#[cfg(test)]
mod tests;

const DOCKER_TIMEOUT: Duration = Duration::from_secs(10);
const CAPABILITY: &str = "owned-terminal-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopTerminalOwner {
    pub workspace: String,
    pub engagement: String,
    pub run: String,
    pub nonce: String,
}

/// Tells the desktop app which terminal it may attach to.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopTerminalReceipt {
    pub protocol: &'static str,
    pub run: String,
    pub container: String,
    pub session: &'static str,
    pub status_rows: u16,
}

go_struct! {
    struct ContainerRecord {
        id: String = "ID", "Id";
        config: ContainerConfig = "Config", "Config";
        state: ContainerState = "State", "State";
    }
}

go_struct! {
    struct ContainerConfig {
        labels: BTreeMap<String, String> = "Labels", "Labels";
    }
}

go_struct! {
    struct ContainerState {
        running: bool = "Running", "Running";
    }
}

pub fn desktop_terminal_request() -> Result<Option<DesktopTerminalOwner>> {
    let run = getenv("DECEPTICON_DESKTOP_RUN_ID");
    let nonce = getenv("DECEPTICON_DESKTOP_TERMINAL_NONCE");
    if run.is_empty() && nonce.is_empty() {
        return Ok(None);
    }
    let owner = DesktopTerminalOwner {
        workspace: getenv("DECEPTICON_DESKTOP_WORKSPACE_ID"),
        engagement: getenv("DECEPTICON_DESKTOP_ENGAGEMENT_ID"),
        run,
        nonce,
    };
    let valid = is_hex(&owner.workspace, 32)
        && is_hex(&owner.engagement, 32)
        && is_hex(&owner.run, 32)
        && is_hex(&owner.nonce, 64);
    if !valid {
        return Err("invalid host terminal ownership".into());
    }
    Ok(Some(owner))
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl DesktopTerminalOwner {
    fn labels(&self) -> [(&'static str, &str); 5] {
        self.labels_for(CAPABILITY)
    }

    fn labels_for<'a>(&'a self, capability: &'a str) -> [(&'static str, &'a str); 5] {
        [
            ("workspace", &self.workspace),
            ("engagement", &self.engagement),
            ("run", &self.run),
            ("nonce", &self.nonce),
            ("capability", capability),
        ]
    }

    fn label_lines(&self, capability: &str) -> Result<String> {
        let mut lines = String::from("    labels:\n");
        for (key, value) in self.labels_for(capability) {
            let value = marshal(&value)?;
            lines.push_str(&format!("      io.decepticon.desktop.{key}: {value}\n"));
        }
        Ok(lines)
    }

    /// Finds the sandbox of this owner and the terminal session in it.
    pub fn receipt(&self) -> Result<DesktopTerminalReceipt> {
        let stack = getenv("DECEPTICON_STACK_NAME");
        let name = match stack.trim() {
            "" => "decepticon-sandbox".to_owned(),
            stack => format!("decepticon-{stack}-sandbox"),
        };
        let data = terminal_docker(&["inspect", "--type", "container", &name])?;
        let records = unmarshal::<Vec<ContainerRecord>>(&data).unwrap_or_default();
        let record = match records.as_slice() {
            [record] if record.state.running => record,
            _ => return Err("owned sandbox unavailable".into()),
        };
        for (key, value) in self.labels() {
            let label = format!("io.decepticon.desktop.{key}");
            if record.config.labels.get(&label).map(String::as_str) != Some(value) {
                return Err("owned sandbox identity mismatch".into());
            }
        }
        if !is_hex(&record.id, 64) {
            return Err("invalid sandbox identity".into());
        }
        Ok(DesktopTerminalReceipt {
            protocol: CAPABILITY,
            run: self.run.clone(),
            container: record.id.clone(),
            session: "main",
            status_rows: prepare_session(&record.id)?,
        })
    }
}

/// Creates the default session if the agent has none, and returns the height of
/// its status line. An existing shell of the agent stays.
fn prepare_session(container: &str) -> Result<u16> {
    let tmux = |args: &[&str]| terminal_docker(&[&["exec", container, "tmux"], args].concat());
    if tmux(&["has-session", "-t", "=main"]).is_err() {
        tmux(&["new-session", "-d", "-s", "main", "-c", "/workspace"])?;
    }
    let status = tmux(&["show-options", "-A", "-t", "=main:", "-v", "status"])?;
    terminal_status_rows(String::from_utf8_lossy(&status).trim())
}

/// Adds the owner's labels to the sandbox and the model proxy.
pub fn write_desktop_terminal_overlay(
    home: &Path,
    existing: Option<&Path>,
    owner: &DesktopTerminalOwner,
) -> Result<PathBuf> {
    const PROXY: &str = "  litellm:\n";
    let mut content = desktop_overlay::base_text(existing, "services:\n")?;
    content.push_str("  sandbox:\n");
    content.push_str(&owner.label_lines(CAPABILITY)?);
    let proxy = format!("{PROXY}{}", owner.label_lines("owned-model-relay-v1")?);
    if content.contains(PROXY) {
        content = content.replacen(PROXY, &proxy, 1);
    } else {
        content.push_str(&proxy);
    }
    let file = desktop_overlay::create(home, ".desktop-terminal-*.yml")?;
    desktop_overlay::finish(file, &content)
}

fn terminal_docker(args: &[&str]) -> Result<Vec<u8>> {
    let runtime = runtime::detect().map_err(|err| err.wrap("owned terminal setup"))?;
    let ctx = Context::background().with_timeout(DOCKER_TIMEOUT);
    let output = Command::new(runtime.container_bin(), args)
        .env(runtime.apply(go::environ()))
        .combined_output(&ctx);
    let failed = |err: Error| err.wrap("owned terminal setup failed");
    output.result.map_err(failed)?;
    Ok(output.stdout)
}

fn terminal_status_rows(value: &str) -> Result<u16> {
    let digits = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    match value {
        "off" => Ok(0),
        "on" => Ok(1),
        _ => value
            .parse()
            .ok()
            .filter(|rows| digits && *rows <= 5)
            .ok_or_else(|| "unsupported tmux status height".into()),
    }
}
