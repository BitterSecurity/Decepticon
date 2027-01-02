//! Local pre-approval planning storage for Soundwave.
//!
//! A graph's normal OpenShell backend requires an approved RoE. Soundwave
//! instead uses an operator-mounted workspace before approval, with the same
//! per-run virtual paths and a plan-only agent filesystem.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use quantum_agent_harness::prelude::{
    BackendRef, CompositeBackend, FilesystemBackend, StateBackend,
};

use crate::engagement_backend::{BackendResolver, EngagementBackend, workspace_from_run};
use crate::workspace::{NO_WORKSPACE_ERROR, WorkspaceScope};

fn run_directory(host_root: &Path, virtual_root: &str) -> Result<PathBuf, String> {
    let relative = virtual_root
        .strip_prefix("/workspace")
        .ok_or(NO_WORKSPACE_ERROR)?
        .trim_start_matches('/');
    let mut directory = host_root.to_path_buf();
    for component in Path::new(relative).components() {
        directory.push(component);
        if std::fs::symlink_metadata(&directory)
            .map_err(|_| NO_WORKSPACE_ERROR.to_owned())?
            .file_type()
            .is_symlink()
        {
            return Err(NO_WORKSPACE_ERROR.into());
        }
    }
    if !directory.is_dir() {
        return Err(NO_WORKSPACE_ERROR.into());
    }
    Ok(directory)
}

/// Return the agent-visible plan backend and the completion tool's private
/// marker backend. The caller supplies a trusted, mounted local workspace root.
pub fn local_backends(
    host_workspace_root: impl AsRef<Path>,
) -> Result<(BackendRef, BackendRef), String> {
    let host_root = host_workspace_root
        .as_ref()
        .canonicalize()
        .map_err(|error| format!("planning workspace root is unavailable: {error}"))?;
    if !host_root.is_dir() {
        return Err("planning workspace root must be a directory".into());
    }
    let resolver: BackendResolver = Arc::new(move |cx| {
        let virtual_root = workspace_from_run(cx)
            .and_then(|workspace| WorkspaceScope::new(Some(workspace), true).ok())
            .map(|scope| scope.root().to_owned());
        let host_root = host_root.clone();
        Box::pin(async move {
            let virtual_root = virtual_root.ok_or(NO_WORKSPACE_ERROR.to_owned())?;
            let directory = run_directory(&host_root, &virtual_root)?;
            let filesystem: BackendRef = Arc::new(FilesystemBackend::new(directory, true));
            let routed: BackendRef = Arc::new(CompositeBackend::new(
                Arc::new(StateBackend),
                vec![(virtual_root, filesystem)],
            ));
            Ok(routed)
        })
    });
    Ok((
        Arc::new(EngagementBackend::with_resolver(
            resolver.clone(),
            true,
            false,
        )),
        Arc::new(EngagementBackend::with_resolver(resolver, false, false)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentBuild, build_agent, build_autohunt_agent, planning};
    use quantum_agent_harness::backends::BackendCx;
    use quantum_agent_harness::prelude::{GenericFakeChatModel, ModelInfo, messages};
    use serde_json::json;

    #[tokio::test]
    async fn planning_backend_is_scoped_per_run_and_keeps_roe_read_only() {
        let root = tempfile::tempdir().unwrap();
        for (name, content) in [("first", &b"first\r\n"[..]), ("second", &b"second\n"[..])] {
            let plan = root.path().join(name).join("plan");
            std::fs::create_dir_all(&plan).unwrap();
            std::fs::write(plan.join("roe.json"), content).unwrap();
        }
        let (planning, marker) = local_backends(root.path()).unwrap();
        let state = json!({"workspace_path":"/workspace/first"});
        let mut cx = BackendCx::new(&state, None, None);
        let read = planning
            .download_files(&mut cx, &["/workspace/plan/roe.json".into()])
            .await;
        assert_eq!(read[0].content.as_deref(), Some(&b"first\r\n"[..]));
        assert!(
            planning
                .write(&mut cx, "/workspace/plan/roe.json", "changed")
                .await
                .error
                .unwrap()
                .contains("read-only")
        );
        assert!(
            planning
                .write(&mut cx, "/workspace/outside.txt", "escape")
                .await
                .error
                .is_some()
        );
        assert!(
            planning
                .write(&mut cx, "/workspace/.planning-draft-ready", "forged")
                .await
                .error
                .is_some()
        );
        assert!(
            marker
                .write(&mut cx, "/workspace/.planning-draft-ready", "digest")
                .await
                .error
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("first/.planning-draft-ready")).unwrap(),
            "digest"
        );
        assert!(!root.path().join("second/.planning-draft-ready").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn planning_backend_rejects_symlinked_run_roots_and_plan_escapes() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("owned/plan")).unwrap();
        std::fs::create_dir_all(root.path().join("other/plan")).unwrap();
        std::fs::write(root.path().join("other/plan/roe.json"), b"other").unwrap();
        symlink(root.path().join("other"), root.path().join("alias")).unwrap();
        symlink(
            root.path().join("other/plan/roe.json"),
            root.path().join("owned/plan/roe.json"),
        )
        .unwrap();
        let (planning, _) = local_backends(root.path()).unwrap();

        let alias = json!({"workspace_path":"/workspace/alias"});
        let mut alias_cx = BackendCx::new(&alias, None, None);
        let alias_read = planning
            .download_files(&mut alias_cx, &["/workspace/plan/roe.json".into()])
            .await;
        assert!(alias_read[0].error.is_some());

        let owned = json!({"workspace_path":"/workspace/owned"});
        let mut owned_cx = BackendCx::new(&owned, None, None);
        let escaped = planning
            .download_files(&mut owned_cx, &["/workspace/plan/roe.json".into()])
            .await;
        assert!(escaped[0].error.is_some());
        assert!(escaped[0].content.is_none());
    }

    #[tokio::test]
    async fn soundwave_graph_completes_a_local_draft() {
        complete_local_draft("soundwave").await;
    }

    #[tokio::test]
    async fn autohunt_graph_completes_a_local_draft_without_interview_workflow() {
        complete_local_draft("autohunt").await;
    }

    async fn complete_local_draft(graph_name: &str) {
        let root = tempfile::tempdir().unwrap();
        let plan = root.path().join("run-a/plan");
        std::fs::create_dir_all(&plan).unwrap();
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/planning_bundle.json")).unwrap();
        for (name, content) in fixture["documents"].as_object().unwrap() {
            std::fs::write(plan.join(name), content.as_str().unwrap()).unwrap();
        }
        let (planning_backend, marker_backend) = local_backends(root.path()).unwrap();
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "complete_engagement_planning",
                    json!({}),
                    "complete-1",
                )],
            ),
            json!("Ready for review."),
        ]));
        let options = AgentBuild {
            model,
            role: "soundwave".into(),
            system_prompt: crate::agent::prompt::build_at(graph_name, false, chrono::Utc::now())
                .unwrap(),
            backend: planning_backend.clone(),
            subagents: vec![],
            tools: vec![
                planning::ask_user::tool(),
                planning::complete::tool(planning_backend, marker_backend),
            ],
            model_info: ModelInfo::default(),
            step_budget: Some(200),
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        };
        let graph = Arc::new(if graph_name == "autohunt" {
            build_autohunt_agent(options).unwrap()
        } else {
            build_agent(options).unwrap()
        });
        let result = graph
            .invoke(json!({
                "messages":[{"role":"user","content":"Complete the draft"}],
                "workspace_path":"/workspace/run-a",
                "target_value":"https://target.example",
                "authorization_confirmed":true
            }))
            .await
            .unwrap()
            .value;
        assert!(
            result["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    messages::is_tool(message)
                        && messages::content_text(message).contains("Planning draft ready")
                })
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("run-a/.planning-draft-ready")).unwrap(),
            fixture["digest"].as_str().unwrap()
        );
        assert_eq!(
            result.get("planning_workflow_snapshot").is_some(),
            graph_name == "soundwave"
        );
    }
}
