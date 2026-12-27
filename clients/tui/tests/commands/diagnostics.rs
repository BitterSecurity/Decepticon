//! The session diagnostics; ported from `sessionDoctor.test.ts`.

use decepticon_tui::commands::doctor::{PluginResolution, read_session_doctor};
use serde_json::json;

use crate::common::{Server, reply_json};
use crate::host;

const ROE: &str = r#"{"machine_enforcement":{"mode":"enforce","in_scope":["example.com"]}}"#;

async fn langgraph(scenario: &'static str, workspace: String) -> Server {
    Server::start(move |request| match request.url.as_str() {
        _ if scenario == "unavailable" => reply_json(403, &json!({})),
        "/_decepticon/bundles" => reply_json(
            200,
            &json!({
                "bundles": [{ "name": "standard", "enabled": true }, { "name": "plugins", "enabled": false }],
                "resolution": { "source": "env", "value": "standard", "enabled": ["standard"] },
            }),
        ),
        "/threads/t" => {
            let engagement = if scenario == "foreign" { "other" } else { "test" };
            reply_json(
                200,
                &json!({ "thread_id": "t", "updated_at": "2026-10-24", "metadata": {
                    "assistantId": "decepticon", "engagement_name": engagement, "workspace_path": workspace,
                } }),
            )
        }
        "/threads/t/state" => {
            let workflow = json!({
                "id": "pentest", "version": "1.0", "sha256": "a".repeat(64), "source": "private workflow content",
            });
            reply_json(
                200,
                &json!({
                    "values": {
                        "engagement_name": "test", "workspace_path": workspace, "plan_revision": 7,
                        "workflow_snapshot": workflow.to_string(), "messages": [{ "content": "secret transcript" }],
                    },
                    "checkpoint": { "checkpoint_id": "checkpoint-1" },
                    "next": ["tools"],
                    "tasks": [{ "id": "task-1" }],
                }),
            )
        }
        _ => reply_json(404, &json!({})),
    })
    .await
}

#[tokio::test]
async fn reads_diagnostics_without_mutation_or_transcript_disclosure() {
    for scenario in ["scoped", "foreign", "unavailable"] {
        let root = tempfile::tempdir().expect("directory");
        let scope = root.path().join("plan/roe.json");
        std::fs::create_dir(root.path().join("plan")).expect("plan");
        std::fs::write(&scope, ROE).expect("scope");
        let workspace = root.path().to_string_lossy().into_owned();
        let server = langgraph(scenario, workspace.clone()).await;
        let host = host(&[
            ("DECEPTICON_API_URL", &server.url),
            ("DECEPTICON_ENGAGEMENT", "test"),
            ("DECEPTICON_WORKSPACE_PATH", &workspace),
        ]);
        let result = read_session_doctor(&host, Some("t")).await;
        assert!(result.scope.contains("machine scope ready"));
        let requests = server.requests();
        if scenario == "scoped" {
            assert_eq!(result.checkpoint, "checkpoint-1");
            assert_eq!(result.opplan_revision, "7");
            assert_eq!(
                result.workflow_pins,
                [format!("pentest@1.0 sha256:{}", "a".repeat(64))]
            );
            assert_eq!(result.pending, "1 task(s); next tools");
            assert_eq!(result.bundles, "standard: enabled, plugins: disabled");
            let resolution = PluginResolution {
                source: "env".into(),
                value: Some("standard".into()),
                enabled: vec!["standard".into()],
            };
            assert_eq!(result.plugin_resolution, Some(resolution));
        } else {
            assert!(result.checkpoint.contains("unavailable"));
            assert!(
                requests
                    .iter()
                    .all(|request| request.url != "/threads/t/state")
            );
        }
        let shown = format!("{result:?}");
        assert!(
            !shown.contains("secret transcript") && !shown.contains("private workflow content")
        );
        assert!(requests.iter().all(|request| request.method == "GET"));
        assert_eq!(std::fs::read_to_string(&scope).expect("scope"), ROE);
    }
}
