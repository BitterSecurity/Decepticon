//! Soundwave's eight-document completion gate over a trusted engagement backend.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use jsonschema::Validator;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const DOCUMENTS: [&str; 8] = [
    "roe.json",
    "threat-profile.json",
    "conops.json",
    "deconfliction.json",
    "contact.json",
    "data-handling.json",
    "abort.json",
    "cleanup.json",
];
const READY: &str =
    "Planning draft ready. Review the documents in Plan mode; select Red explicitly when ready.";

static SCHEMAS: LazyLock<BTreeMap<&'static str, Validator>> = LazyLock::new(|| {
    let source: Value = serde_json::from_str(include_str!("schemas.json"))
        .expect("generated planning document schemas");
    DOCUMENTS
        .into_iter()
        .map(|name| {
            let schema = &source[name];
            (
                name,
                jsonschema::validator_for(schema).expect("valid planning schema"),
            )
        })
        .collect()
});

fn context_value<'a>(runtime: &'a ToolRuntime, key: &str) -> Option<&'a Value> {
    runtime.state.get(key).or_else(|| {
        runtime
            .ctx
            .context()
            .and_then(|context| context.pointer(&format!("/configurable/{key}")))
    })
}

/// Validate the same required fields, enum values and numeric bounds as the
/// Python planning models, then enforce the cross-document readiness rules.
pub fn validate_bundle(
    documents: &BTreeMap<String, Vec<u8>>,
    target_value: &str,
    authorization_confirmed: Option<bool>,
) -> Result<String, String> {
    if authorization_confirmed == Some(false) {
        return Err("Authorization is not confirmed; do not mark the draft ready.".into());
    }
    let mut failures = Vec::new();
    let mut parsed = BTreeMap::new();
    let mut digest = Sha256::new();
    for name in DOCUMENTS {
        let Some(content) = documents.get(name) else {
            failures.push(format!("Missing required planning document: plan/{name}."));
            continue;
        };
        let payload = match serde_json::from_slice::<Value>(content) {
            Ok(payload) => payload,
            Err(error) => {
                failures.push(format!("Invalid planning document plan/{name}: {error}"));
                continue;
            }
        };
        let schema_errors: Vec<_> = SCHEMAS[name]
            .iter_errors(&payload)
            .map(|error| format!("{}: {error}", error.instance_path()))
            .collect();
        if !schema_errors.is_empty() {
            failures.push(format!(
                "Invalid planning document plan/{name}: {}",
                schema_errors.join("; ")
            ));
            continue;
        }
        parsed.insert(name, payload);
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(content);
        digest.update([0]);
    }
    if !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    let names: BTreeSet<_> = parsed
        .values()
        .filter_map(|document| document["engagement_name"].as_str())
        .map(str::trim)
        .collect();
    if names.len() != 1 || names.contains("") {
        return Err("Planning documents must share one non-empty engagement_name.".into());
    }
    let roe = &parsed["roe.json"];
    if roe["authorization_reference"]
        .as_str()
        .is_none_or(|reference| reference.trim().is_empty())
    {
        return Err(
            "RoE must contain an explicit authorization_reference before the draft is ready."
                .into(),
        );
    }
    if !target_value.is_empty()
        && !roe["in_scope"]
            .as_array()
            .is_some_and(|scope| scope.iter().any(|entry| entry["target"] == target_value))
    {
        return Err("RoE in_scope must contain the exact launcher-declared target.".into());
    }
    Ok(format!("{:x}", digest.finalize()))
}

async fn read_documents(
    backend: &BackendRef,
    runtime: &ToolRuntime,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut documents = BTreeMap::new();
    let mut failures = Vec::new();
    let paths: Vec<_> = DOCUMENTS
        .iter()
        .map(|name| format!("/workspace/plan/{name}"))
        .collect();
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    let responses = backend.download_files(&mut cx, &paths).await;
    for (index, name) in DOCUMENTS.into_iter().enumerate() {
        match responses.get(index) {
            Some(response) if response.path == paths[index] && response.error.is_none() => {
                if let Some(content) = &response.content {
                    documents.insert(name.to_owned(), content.clone());
                } else {
                    failures.push(format!("Missing required planning document: plan/{name}."));
                }
            }
            _ => failures.push(format!("Missing required planning document: plan/{name}.")),
        }
    }
    if failures.is_empty() {
        Ok(documents)
    } else {
        Err(failures.join("\n"))
    }
}

/// The read backend is plan-scoped; the marker backend is the operator-owned
/// local engagement backend that can write the completion marker outside plan/.
pub fn tool(read_backend: BackendRef, marker_backend: BackendRef) -> ToolRef {
    tool_fn(
        "complete_engagement_planning",
        "Validate all eight planning documents, then announce an operator-reviewable draft.",
        json!({"type":"object","properties":{},"additionalProperties":false}),
        move |_args, runtime: ToolRuntime| {
            let read_backend = read_backend.clone();
            let marker_backend = marker_backend.clone();
            async move {
                let target = context_value(&runtime, "target_value")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let confirmed = context_value(&runtime, "authorization_confirmed")
                    .and_then(Value::as_bool);
                if confirmed == Some(false) {
                    return Ok::<_, Fail>(json!("Planning draft blocked: Authorization is not confirmed; do not mark the draft ready."));
                }
                let documents = match read_documents(&read_backend, &runtime).await {
                    Ok(documents) => documents,
                    Err(error) => return Ok::<_, Fail>(json!(format!("Planning draft blocked: {error}"))),
                };
                let digest = match validate_bundle(&documents, target, confirmed) {
                    Ok(digest) => digest,
                    Err(error) => return Ok(json!(format!("Planning draft blocked: {error}"))),
                };
                let second = match read_documents(&read_backend, &runtime).await {
                    Ok(documents) => documents,
                    Err(_) => return Ok(json!("Planning documents changed during validation; review and validate again.")),
                };
                if second != documents {
                    return Ok(json!("Planning documents changed during validation; review and validate again."));
                }
                let mut cx = BackendCx::new(
                    &runtime.state,
                    runtime.store(),
                    runtime.ctx.context().cloned(),
                );
                let saved = marker_backend
                    .write(&mut cx, "/workspace/.planning-draft-ready", &digest)
                    .await;
                if let Some(error) = saved.error {
                    return Ok(json!(format!("Planning draft could not be saved: {error}")));
                }
                let marker = marker_backend
                    .download_files(&mut cx, &["/workspace/.planning-draft-ready".into()])
                    .await;
                if marker.len() != 1
                    || marker[0].path != "/workspace/.planning-draft-ready"
                    || marker[0].error.is_some()
                    || marker[0].content.as_deref() != Some(digest.as_bytes())
                {
                    return Ok(json!(
                        "Planning draft could not be saved: completion marker was not persisted."
                    ));
                }
                runtime.ctx.write(json!({"type":"planning_draft_ready","agent":"soundwave","id":runtime.tool_call_id}));
                Ok(json!(READY))
            }
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{FilesystemBackend, GenericFakeChatModel, messages};

    use crate::engagement_backend::EngagementBackend;

    fn recorded_bundle() -> (BTreeMap<String, Vec<u8>>, String) {
        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/planning_bundle.json"))
                .expect("Python planning fixture");
        let documents = fixture["documents"]
            .as_object()
            .expect("document map")
            .iter()
            .map(|(name, content)| {
                (
                    name.clone(),
                    content.as_str().expect("document text").as_bytes().to_vec(),
                )
            })
            .collect();
        (documents, fixture["digest"].as_str().unwrap().to_owned())
    }

    #[test]
    fn python_bundle_accepts_and_digest_matches() {
        let (documents, digest) = recorded_bundle();
        assert_eq!(
            validate_bundle(&documents, "https://target.example", Some(true)).unwrap(),
            digest
        );
    }

    #[test]
    fn planning_gate_rejects_scope_authority_and_inconsistent_names() {
        let (mut documents, _) = recorded_bundle();
        assert_eq!(
            validate_bundle(&documents, "", Some(false)).unwrap_err(),
            "Authorization is not confirmed; do not mark the draft ready."
        );
        assert_eq!(
            validate_bundle(&documents, "https://outside.example", Some(true)).unwrap_err(),
            "RoE in_scope must contain the exact launcher-declared target."
        );
        let mut contact: Value = serde_json::from_slice(&documents["contact.json"]).unwrap();
        contact["engagement_name"] = json!("different");
        documents.insert("contact.json".into(), serde_json::to_vec(&contact).unwrap());
        assert_eq!(
            validate_bundle(&documents, "", Some(true)).unwrap_err(),
            "Planning documents must share one non-empty engagement_name."
        );

        contact["engagement_name"] = json!("autohunt-demo");
        documents.insert("contact.json".into(), serde_json::to_vec(&contact).unwrap());
        let mut roe: Value = serde_json::from_slice(&documents["roe.json"]).unwrap();
        roe["authorization_reference"] = json!("  ");
        documents.insert("roe.json".into(), serde_json::to_vec(&roe).unwrap());
        assert_eq!(
            validate_bundle(&documents, "", Some(true)).unwrap_err(),
            "RoE must contain an explicit authorization_reference before the draft is ready."
        );
    }

    #[test]
    fn planning_gate_collects_missing_and_nested_schema_failures() {
        let (mut documents, _) = recorded_bundle();
        documents.remove("threat-profile.json");
        documents.insert("conops.json".into(), b"{".to_vec());
        documents.insert(
            "abort.json".into(),
            br#"{"engagement_name":"autohunt-demo","hallucination_threshold":0}"#.to_vec(),
        );
        documents.insert(
            "cleanup.json".into(),
            br#"{"engagement_name":"autohunt-demo","artifacts":[{}]}"#.to_vec(),
        );
        let failure = validate_bundle(&documents, "", Some(true)).unwrap_err();
        for name in [
            "threat-profile.json",
            "conops.json",
            "abort.json",
            "cleanup.json",
        ] {
            assert!(failure.contains(&format!("plan/{name}")), "{failure}");
        }
        assert!(failure.contains("hallucination_threshold"), "{failure}");
    }

    #[tokio::test]
    async fn local_tool_marks_only_a_valid_authorized_draft() {
        let root = tempfile::tempdir().unwrap();
        let plan = root.path().join("workspace/eng/plan");
        std::fs::create_dir_all(&plan).unwrap();
        let (documents, digest) = recorded_bundle();
        for (name, content) in documents {
            std::fs::write(plan.join(name), content).unwrap();
        }
        let storage: BackendRef = Arc::new(FilesystemBackend::new(root.path(), true));
        let planning: BackendRef = Arc::new(EngagementBackend::new(storage.clone(), true));
        let marker: BackendRef = Arc::new(EngagementBackend::new(storage, false));
        let run = |confirmed| {
            let planning = planning.clone();
            let marker = marker.clone();
            async move {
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
                    json!("Done."),
                ]));
                let graph = Arc::new(
                    create_quantum_agent(
                        model,
                        AgentOpts {
                            tools: vec![tool(planning, marker)],
                            middleware: vec![Arc::new(
                                crate::engagement::EngagementContextMiddleware,
                            )],
                            ..Default::default()
                        },
                    )
                    .unwrap(),
                );
                graph
                    .invoke(json!({
                        "messages":[{"role":"user","content":"Complete the draft"}],
                        "workspace_path":"/workspace/eng",
                        "target_value":"https://target.example",
                        "authorization_confirmed":confirmed
                    }))
                    .await
                    .unwrap()
                    .value
            }
        };
        let blocked = run(false).await;
        assert!(
            blocked["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    messages::is_tool(message)
                        && messages::content_text(message)
                            .contains("Authorization is not confirmed")
                })
        );
        let marker_path = root.path().join("workspace/eng/.planning-draft-ready");
        assert!(!marker_path.exists());
        let ready = run(true).await;
        assert!(ready["messages"].as_array().unwrap().iter().any(|message| {
            messages::is_tool(message)
                && messages::content_text(message).contains("Planning draft ready")
        }));
        assert_eq!(std::fs::read_to_string(&marker_path).unwrap(), digest);

        let roe_path = plan.join("roe.json");
        let mut roe = std::fs::read(&roe_path).unwrap();
        roe.extend_from_slice(b"\r\n");
        std::fs::write(&roe_path, roe).unwrap();
        let _ = run(true).await;
        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/planning_bundle.json")).unwrap();
        assert_eq!(
            std::fs::read_to_string(marker_path).unwrap(),
            fixture["crlf_digest"].as_str().unwrap()
        );
    }
}
