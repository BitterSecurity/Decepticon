//! Names and paths derived from a session name and a workspace.

use sha1::{Digest, Sha1};

use crate::python_tool::strip;

/// The only tree a workspace may be in.
pub(crate) const WORKSPACE_ROOT: &str = "/workspace";
pub(super) const SOCKET_PREFIX: &str = "dcptn_";
const MAX_COMPONENT: usize = 128;

fn name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')
}

/// Whether `part` is a plain directory name that cannot leave its parent.
fn plain_component(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= MAX_COMPONENT
        && part != "."
        && part != ".."
        && part.chars().all(name_char)
}

/// `path` when it is a clean path below `root`, and otherwise `root`.
pub(super) fn normalize(root: &str, path: &str) -> String {
    let path = strip(path);
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(|rest| rest.trim_end_matches('/'))
        .filter(|rest| rest.split('/').all(plain_component))
        .map_or_else(|| root.into(), |rest| format!("{root}/{rest}"))
}

/// Replaces each run of other characters by one `-` and trims those off.
fn slug(text: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut replaced = false;
    for ch in text.chars() {
        if name_char(ch) {
            out.push(ch);
        } else if !replaced {
            out.push('-');
        }
        replaced = !name_char(ch);
    }
    match out.trim_matches('-') {
        "" => fallback.into(),
        slug => slug.into(),
    }
}

pub(super) fn safe_session_name(session: &str) -> String {
    slug(session, "main")
}

/// Last directory name plus a digest of the whole path.
fn workspace_slug(workspace: &str) -> String {
    let digest = Sha1::digest(workspace.as_bytes());
    let digest: String = digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = workspace.rsplit('/').next().unwrap_or_default();
    format!("{}-{digest}", slug(name, "workspace"))
}

/// Key of a session's manager, job and log offset. `workspace` is normalized.
pub(super) fn manager_key(root: &str, session: &str, workspace: &str) -> String {
    if workspace == root {
        session.into()
    } else {
        format!("{}:{session}", workspace_slug(workspace))
    }
}

/// Name of the tmux session and of its socket. `workspace` is normalized.
pub(super) fn tmux_name(root: &str, session: &str, workspace: &str) -> String {
    let session = safe_session_name(session);
    if workspace == root {
        session
    } else {
        format!("{SOCKET_PREFIX}{}_{session}", workspace_slug(workspace))
    }
}
