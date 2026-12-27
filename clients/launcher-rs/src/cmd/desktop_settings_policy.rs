//! Mounts the directory in which the desktop app keeps its policy. The agent
//! reads it and must not be able to write it.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::internal::infracontrol::gofs::eval_symlinks;
use crate::internal::platform::go::{self, Error, Result, getenv};
use crate::internal::platform::gojson::{go_struct, marshal, unmarshal};

#[cfg(test)]
mod tests;

const MAX_POLICY: u64 = 256 * 1024;

/// The parts that a policy adds to the agent service; empty without a policy.
#[derive(Debug, Default)]
pub struct PolicyOverlay {
    pub environment: String,
    pub mount: String,
}

impl fmt::Display for PolicyOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.environment, self.mount)
    }
}

go_struct! {
    struct Policy {
        protocol: u32 = "Protocol", "protocol_version";
        workspace: String = "Workspace", "workspace_id";
        engagement: String = "Engagement", "engagement_id";
        revision: u64 = "Revision", "revision";
    }
}

pub fn desktop_policy_overlay() -> Result<PolicyOverlay> {
    let directory = getenv("DECEPTICON_DESKTOP_POLICY_DIR");
    let workspace = getenv("DECEPTICON_DESKTOP_WORKSPACE_ID");
    let engagement = getenv("DECEPTICON_DESKTOP_ENGAGEMENT_ID");
    if directory.is_empty() && workspace.is_empty() && engagement.is_empty() {
        return Ok(PolicyOverlay::default());
    }
    if !is_owner(&workspace) || !is_owner(&engagement) {
        return Err("Desktop policy requires host workspace and engagement identities".into());
    }
    let custody = custody_directory(&directory)?;
    let writable = custody_directory(&getenv("DECEPTICON_DESKTOP_WORKSPACE"))
        .map_err(|err| err.wrap("Desktop policy workspace"))?;
    if is_within(&writable, &custody) {
        return Err("Desktop policy custody must be outside the writable workspace".into());
    }
    let revision = policy_revision(&custody.join("settings.json"), &workspace, &engagement)?;
    let source = custody.to_string_lossy();
    let source = if cfg!(windows) {
        source.replace('\\', "/")
    } else {
        source.into_owned()
    };
    let source = marshal(&source.replace('$', "$$"))
        .map_err(|err| err.wrap("encode Desktop policy directory"))?;
    Ok(PolicyOverlay {
        environment: format!(
            "      DECEPTICON_DESKTOP_POLICY_DIR: /run/decepticon-desktop-policy\n      \
             DECEPTICON_DESKTOP_WORKSPACE_ID: \"{workspace}\"\n      \
             DECEPTICON_DESKTOP_ENGAGEMENT_ID: \"{engagement}\"\n      \
             DECEPTICON_DESKTOP_POLICY_REVISION: \"{revision}\"\n"
        ),
        mount: format!(
            "    volumes:\n      - type: bind\n        source: {source}\n        \
             target: /run/decepticon-desktop-policy\n        read_only: true\n        \
             bind:\n          create_host_path: false\n"
        ),
    })
}

/// The revision of a policy that belongs to this workspace and engagement.
fn policy_revision(path: &Path, workspace: &str, engagement: &str) -> Result<u64> {
    let unavailable = || Error::new("Desktop policy file is unavailable");
    let info = std::fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if !info.is_file() || info.len() > MAX_POLICY {
        return Err(unavailable());
    }
    let data = go::read_file(path).map_err(|_| unavailable())?;
    if data.len() as u64 > MAX_POLICY {
        return Err(unavailable());
    }
    match unmarshal::<Policy>(&data) {
        Ok(policy)
            if policy.protocol == 1
                && policy.workspace == workspace
                && policy.engagement == engagement
                && policy.revision != 0 =>
        {
            Ok(policy.revision)
        }
        _ => Err("Desktop policy does not match its native owner".into()),
    }
}

fn custody_directory(path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err("Desktop policy requires an absolute existing directory".into());
    }
    let resolved =
        eval_symlinks(path).map_err(|err| err.wrap("resolve Desktop policy directory"))?;
    let info = std::fs::metadata(&resolved).map_err(|err| {
        Error::file("stat", &resolved, &err).wrap("inspect Desktop policy directory")
    })?;
    if !info.is_dir() {
        return Err("Desktop policy requires a directory mount".into());
    }
    Ok(resolved)
}

/// Whether `path` is `base` or below it. Windows ignores case in both.
fn is_within(base: &Path, path: &Path) -> bool {
    if cfg!(windows) {
        let fold = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        return fold(path).starts_with(fold(base));
    }
    path.starts_with(base)
}

fn is_owner(value: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c);
    (1..=128).contains(&value.len()) && value.chars().all(allowed)
}
