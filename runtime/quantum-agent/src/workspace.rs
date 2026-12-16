//! Virtual workspace paths used by Decepticon's engagement filesystem backend.

use quantum_agent_harness::backends::utils::validate_path;
use sha2::{Digest, Sha256};

pub const NO_WORKSPACE_ERROR: &str = "No engagement workspace is set. Filesystem tools are scoped to the active engagement and cannot access the shared /workspace root.";
/// One work owns one sandbox, so its graph sees the sandbox-private root.
pub const WORK_GRAPH_WORKSPACE: &str = "/workspace";
pub const PLAN_ONLY_ERROR: &str = "Plan filesystem access is limited to /workspace/plan.";
pub const LOCKED_ROE_ERROR: &str =
    "The operator-confirmed RoE is read-only. Change engagement rules outside Plan mode.";
pub const LOCKED_APPROVALS_ERROR: &str =
    "Approval records are operator-controlled and cannot be changed by agent file tools.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceScope {
    root: String,
    plan_only: bool,
}

impl WorkspaceScope {
    pub fn new(workspace_path: Option<&str>, plan_only: bool) -> Result<Self, &'static str> {
        let path = workspace_path.unwrap_or("").trim();
        if path.is_empty() {
            return Err(NO_WORKSPACE_ERROR);
        }
        if path == "/workspace" || path == "/workspace/" {
            return Ok(Self {
                root: "/workspace".into(),
                plan_only,
            });
        }
        let Some(rest) = path.strip_prefix("/workspace/") else {
            return Err(NO_WORKSPACE_ERROR);
        };
        let rest = rest.trim_end_matches('/');
        if rest.is_empty()
            || rest.split('/').any(|component| {
                component.is_empty()
                    || component == "."
                    || component == ".."
                    || component.len() > 128
                    || !component
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            })
        {
            return Err(NO_WORKSPACE_ERROR);
        }
        Ok(Self {
            root: format!("/workspace/{rest}"),
            plan_only,
        })
    }

    pub(crate) fn development_state(workspace_path: Option<&str>) -> Result<Self, &'static str> {
        let mut scope = Self::new(workspace_path, false)?;
        let identity = Sha256::digest(scope.root.as_bytes());
        scope.root = format!("/workspace/.decepticon-dev-state/{identity:x}");
        Ok(scope)
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn real(&self, path: Option<&str>) -> Result<String, String> {
        let virtual_path = validate_path(path.unwrap_or("/workspace"))?;
        if virtual_path == "/" || virtual_path == "/workspace" {
            return Ok(if self.plan_only {
                format!("{}/plan", self.root)
            } else {
                self.root.clone()
            });
        }
        let real =
            if virtual_path == self.root || virtual_path.starts_with(&format!("{}/", self.root)) {
                virtual_path
            } else {
                let relative = virtual_path
                    .strip_prefix("/workspace/")
                    .unwrap_or(&virtual_path)
                    .trim_start_matches('/');
                format!("{}/{relative}", self.root)
            };
        if self.plan_only
            && real != format!("{}/plan", self.root)
            && !real.starts_with(&format!("{}/plan/", self.root))
        {
            return Err(PLAN_ONLY_ERROR.into());
        }
        Ok(real)
    }

    pub fn virtual_path(&self, path: &str) -> Option<String> {
        let normalized = path.replace('\\', "/");
        let normalized = normalized.trim_end_matches('/');
        if normalized.is_empty() {
            return None;
        }
        let real = if normalized.starts_with('/') {
            normalized.to_string()
        } else {
            format!("{}/{}", self.root, normalized)
        };
        if self.plan_only
            && real != format!("{}/plan", self.root)
            && !real.starts_with(&format!("{}/plan/", self.root))
        {
            return None;
        }
        if real == self.root {
            return Some("/workspace".into());
        }
        real.strip_prefix(&format!("{}/", self.root))
            .map(|relative| format!("/workspace/{relative}"))
    }

    pub fn glob_pattern(&self, pattern: &str) -> Result<String, String> {
        if !pattern.starts_with('/') {
            if self.plan_only && pattern.split('/').any(|part| part == "." || part == "..") {
                return Err(PLAN_ONLY_ERROR.into());
            }
            return Ok(if self.plan_only {
                pattern.strip_prefix("plan/").unwrap_or(pattern).into()
            } else {
                pattern.into()
            });
        }
        let virtual_pattern = validate_path(pattern)?;
        if virtual_pattern == "/" || virtual_pattern == "/workspace" {
            return Ok("**/*".into());
        }
        if self.plan_only {
            for prefix in ["/workspace/plan".to_string(), format!("{}/plan", self.root)] {
                if virtual_pattern == prefix {
                    return Ok("**/*".into());
                }
                if let Some(relative) = virtual_pattern.strip_prefix(&format!("{prefix}/")) {
                    return Ok(relative.into());
                }
            }
            if let Some(relative) = virtual_pattern.strip_prefix("/workspace/**") {
                return Ok(format!("**{relative}"));
            }
            return Err(PLAN_ONLY_ERROR.into());
        }
        Ok(virtual_pattern
            .strip_prefix("/workspace/")
            .unwrap_or(&virtual_pattern)
            .trim_start_matches('/')
            .into())
    }

    pub fn roe_locked(&self, real_path: &str) -> bool {
        real_path.ends_with("/plan/roe.json")
    }

    pub fn approvals_locked(&self, real_path: &str) -> bool {
        real_path.starts_with(&format!("{}/approvals/", self.root))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_virtual_and_already_real_paths_without_double_prefix() {
        let scope = WorkspaceScope::new(Some("/workspace/test"), false).unwrap();
        assert_eq!(
            scope.real(Some("/workspace/plan/roe.json")).unwrap(),
            "/workspace/test/plan/roe.json"
        );
        assert_eq!(
            scope.real(Some("/workspace/test/plan/roe.json")).unwrap(),
            "/workspace/test/plan/roe.json"
        );
        assert_eq!(
            scope.virtual_path("/workspace/test/plan/roe.json"),
            Some("/workspace/plan/roe.json".into())
        );
    }

    #[test]
    fn validates_workspace_without_falling_back_to_shared_root() {
        for path in [
            None,
            Some("/workspace/../etc"),
            Some("/workspace/a//b"),
            Some("/workspace/a/./b"),
            Some("/tmp/workspace"),
        ] {
            assert_eq!(WorkspaceScope::new(path, false), Err(NO_WORKSPACE_ERROR));
        }
        assert_eq!(
            WorkspaceScope::new(Some("/workspace/org-1/eng-1/drafts/next"), false)
                .unwrap()
                .root(),
            "/workspace/org-1/eng-1/drafts/next"
        );
    }

    #[test]
    fn development_state_namespace_separates_parent_and_nested_workspaces() {
        let root = WorkspaceScope::development_state(Some("/workspace")).unwrap();
        let parent = WorkspaceScope::development_state(Some("/workspace/a")).unwrap();
        let child = WorkspaceScope::development_state(Some("/workspace/a/b")).unwrap();
        let normalized = WorkspaceScope::development_state(Some("/workspace/a/")).unwrap();

        assert_eq!(parent.root(), normalized.root());
        assert_ne!(root.root(), parent.root());
        assert_ne!(parent.root(), child.root());
        assert!(!child.root().starts_with(&format!("{}/", parent.root())));
        let real = parent.real(Some("/workspace/plan/note.txt")).unwrap();
        assert_eq!(real, format!("{}/plan/note.txt", parent.root()));
        assert_eq!(
            parent.virtual_path(&real).as_deref(),
            Some("/workspace/plan/note.txt")
        );
        assert!(WorkspaceScope::development_state(None).is_err());
    }

    #[test]
    fn plan_role_reads_roe_but_cannot_change_it_or_escape_plan() {
        let scope = WorkspaceScope::new(Some("/workspace/test"), true).unwrap();
        assert_eq!(
            scope.real(Some("/workspace")).unwrap(),
            "/workspace/test/plan"
        );
        assert_eq!(
            scope.real(Some("/workspace/plan/roe.json")).unwrap(),
            "/workspace/test/plan/roe.json"
        );
        assert!(scope.roe_locked("/workspace/test/plan/roe.json"));
        assert_eq!(
            scope.real(Some("/workspace/private/file.txt")),
            Err(PLAN_ONLY_ERROR.into())
        );
        assert!(scope.real(Some("/workspace/plan/../private")).is_err());
        assert_eq!(
            scope.virtual_path("/workspace/test/private/secret.json"),
            None
        );
        assert_eq!(
            scope.glob_pattern("/workspace/plan/**/*.json").unwrap(),
            "**/*.json"
        );
    }
}
