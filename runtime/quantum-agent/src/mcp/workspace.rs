use std::path::Path;

use decepticon_quantum_runtime::cli::python::str_repr;

const RUNTIME_ROOT: &str = "/workspace";
pub(crate) const BOUND_ENV: &str = "DECEPTICON_RUNTIME_ENGAGEMENT";

pub(crate) fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub(crate) fn resolve_workspace_path_at(
    engagement_name: &str,
    runtime_root: &Path,
) -> Result<String, String> {
    let bound = std::env::var(BOUND_ENV).unwrap_or_default();
    resolve_bound_workspace_path(engagement_name, runtime_root, &bound)
}

/// The workspace of an engagement in a stack that may be `bound` to one.
pub(crate) fn resolve_bound_workspace_path(
    engagement_name: &str,
    runtime_root: &Path,
    bound: &str,
) -> Result<String, String> {
    if !valid_label(engagement_name) {
        return Err(format!(
            "invalid engagement name {}; must match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}} (no path separators or '..')",
            str_repr(engagement_name)
        ));
    }
    if !bound.is_empty() {
        if !valid_label(bound) {
            return Err("Invalid launcher runtime engagement".into());
        }
        if engagement_name != bound {
            return Err(format!(
                "this stack is bound to engagement {}; it cannot create or read {}. Start the other engagement with `decepticon start`, or use a stack that is not bound to a single engagement.",
                str_repr(bound),
                str_repr(engagement_name)
            ));
        }
    }
    if !runtime_root.is_dir() {
        return Err(format!(
            "{} is not available in this process. Create engagements from inside the Decepticon runtime (`decepticon mcp serve`, the cli container), where the workspace mount is the one the run reads.",
            runtime_root.display()
        ));
    }
    if bound.is_empty() {
        Ok(format!("{}/{engagement_name}", runtime_root.display()))
    } else {
        Ok(runtime_root.display().to_string())
    }
}

pub(crate) fn is_workspace_of(engagement_name: &str, workspace_path: &str) -> bool {
    workspace_path == RUNTIME_ROOT || workspace_path == format!("{RUNTIME_ROOT}/{engagement_name}")
}

pub(crate) fn selected_engagement() -> String {
    std::env::var("DECEPTICON_ENGAGEMENT").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_stack_places_engagement_under_runtime_root() {
        let root = tempfile::tempdir().unwrap();
        let path = resolve_workspace_path_at("eng-a", root.path()).unwrap();
        assert_eq!(path, format!("{}/eng-a", root.path().display()));
    }

    #[test]
    fn rejects_invalid_label() {
        let root = tempfile::tempdir().unwrap();
        assert!(resolve_workspace_path_at("../x", root.path()).is_err());
    }
}
