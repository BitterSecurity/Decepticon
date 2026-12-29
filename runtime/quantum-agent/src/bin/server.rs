use std::sync::Arc;

#[path = "server/graphs.rs"]
mod graphs;
#[path = "server/openshell.rs"]
mod openshell;

use decepticon_quantum_runtime::{engagement_backend::EngagementBackend, model_route, step_budget};
use quantum_agent_harness::prelude::BackendRef;

fn development_state_backend() -> BackendRef {
    Arc::new(EngagementBackend::development_state())
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("provenance") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|_| {
                eprintln!("model route runtime is unavailable");
                std::process::exit(1);
            });
        match runtime.block_on(decepticon_quantum_runtime::model_provenance::capture_line(
            &|key| std::env::var(key).ok(),
        )) {
            Ok(line) => {
                println!("{line}");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
    let healthcheck = std::env::args().nth(1).as_deref() == Some("healthcheck");
    let api_auth = if healthcheck {
        None
    } else {
        let token = match decepticon_quantum_runtime::api_auth::server_token() {
            Ok(token) => token,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        };
        let host = decepticon_quantum_runtime::api_auth::requested_host_from(
            &std::env::args().skip(1).collect::<Vec<_>>(),
            |key| std::env::var(key).ok(),
        );
        let allow_unauthenticated =
            decepticon_quantum_runtime::api_auth::allow_unauthenticated_from(|key| {
                std::env::var(key).ok()
            });
        if let Err(error) = decepticon_quantum_runtime::api_auth::enforce_bind_auth(
            &host,
            token.is_some(),
            allow_unauthenticated,
        ) {
            eprintln!("{error}");
            std::process::exit(2);
        }
        if let Err(error) =
            decepticon_quantum_runtime::api_auth::configure_http_defaults(token.is_some())
        {
            eprintln!("{error}");
            std::process::exit(2);
        }
        token.map(decepticon_quantum_runtime::api_auth::build_auth)
    };
    let step_limit =
        step_budget::configured_steps(std::env::var("DECEPTICON_RECURSION_LIMIT").ok().as_deref());
    // Quantum API reads this process default for runs without an explicit
    // recursion_limit. Set it before the server starts any worker threads.
    unsafe {
        std::env::set_var(
            "QUANTUM_AGENT_DEFAULT_RECURSION_LIMIT",
            step_budget::effective_recursion_limit(step_limit, None).to_string(),
        );
    }
    let route = (|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "model route runtime is unavailable".to_owned())?;
        runtime.block_on(model_route::resolve(
            &|key| std::env::var(key).ok(),
            healthcheck,
        ))
    })();
    quantum_agent_api::launch::main_with(move |setup| {
        graphs::configure(setup, api_auth, route, step_limit)
    });
}

#[cfg(test)]
mod tests {
    use super::development_state_backend;
    use decepticon_quantum_runtime::execution_graph::{
        KgToolKind, has_kg_slot, kg_prompt_notice, kg_tool_manifest, optional_kg,
    };
    use quantum_agent_harness::backends::BackendCx;
    use quantum_agent_harness::prelude::{BackendRef, StateBackend};
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn development_state_files_are_scoped_to_each_work() {
        let backend = development_state_backend();
        let mut first = BackendCx::new(&json!({"workspace_path": "/workspace/run-a"}), None, None);
        let written = backend
            .write(&mut first, "/workspace/plan/note.txt", "first")
            .await;
        assert!(written.error.is_none());
        assert_eq!(written.path.as_deref(), Some("/workspace/plan/note.txt"));
        let first_key = first
            .pending
            .keys()
            .find(|key| key.ends_with("/plan/note.txt"))
            .expect("first work file key")
            .clone();
        assert!(first_key.starts_with("/workspace/.decepticon-dev-state/"));
        assert!(!first.pending.contains_key("/workspace/plan/note.txt"));

        let mut second = BackendCx::new(
            &json!({"workspace_path": "/workspace/run-b", "files": first.pending}),
            None,
            None,
        );
        let other = backend
            .read(&mut second, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("second work read");
        assert!(other.content.is_none());
        assert!(other.error.is_some());
        assert!(
            backend
                .write(&mut second, "/workspace/plan/note.txt", "second")
                .await
                .error
                .is_none()
        );
        let second_key = second
            .pending
            .keys()
            .find(|key| key.ends_with("/plan/note.txt"))
            .expect("second work file key")
            .clone();
        assert!(second_key.starts_with("/workspace/.decepticon-dev-state/"));
        assert_ne!(first_key, second_key);
        let own = backend
            .read(&mut second, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("own read");
        assert_eq!(own.content.as_deref(), Some("second"));
        assert!(second.files.contains_key(&first_key));
        assert!(second.files.contains_key(&second_key));
        let mut resumed_first = BackendCx::new(
            &json!({"workspace_path": "/workspace/run-a", "files": second.files}),
            None,
            None,
        );
        let original = backend
            .read(&mut resumed_first, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("resumed first read");
        assert_eq!(original.content.as_deref(), Some("first"));
        let listing = backend
            .ls(&mut resumed_first, "/workspace/plan")
            .await
            .expect("first listing");
        assert!(listing.error.is_none());
        let entries = listing.entries.expect("first plan entries");
        assert!(
            entries
                .iter()
                .any(|entry| entry.path == "/workspace/plan/note.txt")
        );
        assert!(entries.iter().all(|entry| {
            entry.path.starts_with("/workspace/plan/") && !entry.path.contains("/workspace/run-b/")
        }));
    }

    #[tokio::test]
    async fn development_state_does_not_claim_legacy_unscoped_files() {
        let backend = development_state_backend();
        let raw: BackendRef = Arc::new(StateBackend);
        let mut old = BackendCx::new(&json!({"workspace_path": "/workspace/run-a"}), None, None);
        let written = raw
            .write(&mut old, "/workspace/plan/old.txt", "legacy")
            .await;
        assert!(written.error.is_none());
        assert!(old.pending.contains_key("/workspace/plan/old.txt"));
        let mut cx = BackendCx::new(
            &json!({"workspace_path": "/workspace/run-a", "files": old.pending}),
            None,
            None,
        );
        let read = backend
            .read(&mut cx, "/workspace/plan/old.txt", 0, 2000)
            .await
            .expect("legacy read");
        assert!(read.content.is_none());
        assert!(read.error.is_some());
    }

    #[tokio::test]
    async fn development_state_parent_work_cannot_read_nested_work() {
        let backend = development_state_backend();
        let mut child = BackendCx::new(&json!({"workspace_path": "/workspace/a/b"}), None, None);
        assert!(
            backend
                .write(&mut child, "/workspace/plan/secret.txt", "child")
                .await
                .error
                .is_none()
        );
        let mut parent = BackendCx::new(
            &json!({"workspace_path": "/workspace/a", "files": child.pending}),
            None,
            None,
        );
        let read = backend
            .read(&mut parent, "/workspace/b/plan/secret.txt", 0, 2000)
            .await
            .expect("parent read");
        assert!(
            read.content.is_none(),
            "parent read a nested work's content"
        );
        assert!(read.error.is_some());
        let child_key = child
            .files
            .keys()
            .find(|key| key.ends_with("/plan/secret.txt"))
            .expect("child storage key")
            .clone();
        let direct_probe = backend
            .read(&mut parent, &child_key, 0, 2000)
            .await
            .expect("direct storage key probe");
        assert!(direct_probe.content.is_none());
        assert!(direct_probe.error.is_some());
    }

    #[tokio::test]
    async fn development_state_shared_root_cannot_read_nested_work() {
        let backend = development_state_backend();
        let mut child = BackendCx::new(&json!({"workspace_path": "/workspace/a"}), None, None);
        assert!(
            backend
                .write(&mut child, "/workspace/plan/secret.txt", "child")
                .await
                .error
                .is_none()
        );
        let mut root = BackendCx::new(
            &json!({"workspace_path": "/workspace", "files": child.pending}),
            None,
            None,
        );
        let read = backend
            .read(&mut root, "/workspace/a/plan/secret.txt", 0, 2000)
            .await
            .expect("root read");
        assert!(read.content.is_none(), "root read a nested work's content");
        assert!(read.error.is_some());
    }

    #[tokio::test]
    async fn development_state_rejects_missing_work_identity() {
        let backend = development_state_backend();
        let mut cx = BackendCx::new(&json!({}), None, None);
        let written = backend
            .write(&mut cx, "/workspace/plan/note.txt", "unbound")
            .await;
        assert!(
            written
                .error
                .as_deref()
                .unwrap()
                .contains("No engagement workspace")
        );
        assert!(cx.pending.is_empty());
        let read = backend
            .read(&mut cx, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("unbound read");
        assert!(read.content.is_none());
        assert!(
            read.error
                .as_deref()
                .unwrap()
                .contains("No engagement workspace")
        );
    }

    #[test]
    fn only_standard_kg_roles_receive_the_slot() {
        for role in ["analyst", "contract_auditor", "ad_operator"] {
            assert!(has_kg_slot(role), "missing KG slot for {role}");
        }
        for role in [
            "decepticon",
            "recon",
            "soundwave",
            "scanner",
            "vulnresearch",
        ] {
            assert!(!has_kg_slot(role), "unexpected KG slot for {role}");
        }
    }

    #[test]
    fn admitted_backend_and_neo4j_select_both_kg_tools_for_slot_roles() {
        for role in ["analyst", "contract_auditor", "ad_operator"] {
            assert_eq!(
                kg_tool_manifest(role, true, true),
                &[KgToolKind::Record, KgToolKind::Ingest],
                "KG tool selection for {role}",
            );
            assert!(kg_prompt_notice(role, true, true).is_none());
            assert_eq!(kg_tool_manifest(role, true, false), &[KgToolKind::Record]);
            assert!(
                kg_prompt_notice(role, true, false)
                    .unwrap()
                    .contains("kg_ingest is unavailable"),
            );
            assert!(kg_tool_manifest(role, false, true).is_empty());
            assert!(
                kg_prompt_notice(role, false, true)
                    .unwrap()
                    .contains("kg_record, and kg_ingest are unavailable"),
            );
        }
        for role in [
            "decepticon",
            "recon",
            "scanner",
            "vulnresearch",
            "soundwave",
        ] {
            assert!(kg_tool_manifest(role, true, true).is_empty());
            assert!(kg_prompt_notice(role, true, true).is_none());
        }
    }

    #[test]
    fn unavailable_neo4j_omits_kg_tools_and_context_for_slot_roles() {
        let kg = optional_kg::<()>(Err("missing required DECEPTICON_NEO4J_USER".into()));
        assert!(kg.is_none());
        for role in ["analyst", "contract_auditor", "ad_operator"] {
            assert!(kg_tool_manifest(role, kg.is_some(), true).is_empty());
            assert!(
                kg_prompt_notice(role, kg.is_some(), true)
                    .unwrap()
                    .contains("Neo4j is unavailable")
            );
        }
    }
}
