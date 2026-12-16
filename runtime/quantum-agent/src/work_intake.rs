//! Tool-free, work-owned intake model execution.

use std::{sync::Arc, time::Duration};

use quantum_agent_harness::prelude::{Graph, OpenAiConfig, messages};
use serde::Deserialize;
use serde_json::json;

use crate::{
    agent::intake,
    model_override,
    role_models::RoleModelCatalog,
    work_store::{IntakeTurn, ScopeDraft, WorkId, WorkStore},
};

const MAX_SUGGESTION_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeSuggestion {
    client: Option<String>,
    authorization_reference: Option<String>,
    start_date: Option<String>,
    end_date: Option<String>,
    testing_window: Option<String>,
    engagement_type: Option<String>,
    in_scope: Option<Vec<String>>,
    out_of_scope: Option<Vec<String>>,
    authorized_windows: Option<Vec<[String; 2]>>,
    prohibited_actions: Option<Vec<String>>,
    permitted_actions: Option<Vec<String>>,
}

fn parse_scope_suggestion(text: &str) -> Option<ScopeDraft> {
    if text.len() > MAX_SUGGESTION_BYTES {
        return None;
    }
    let value: ScopeSuggestion = serde_json::from_str(text).ok()?;
    Some(ScopeDraft {
        client: value.client?,
        authorization_reference: value.authorization_reference?,
        start_date: value.start_date?,
        end_date: value.end_date?,
        testing_window: value.testing_window?,
        engagement_type: value.engagement_type?,
        in_scope: value.in_scope?,
        out_of_scope: value.out_of_scope?,
        authorized_windows: value.authorized_windows?,
        prohibited_actions: value.prohibited_actions?,
        permitted_actions: value.permitted_actions?,
    })
}

#[derive(Clone)]
pub struct IntakeEngine {
    store: WorkStore,
    graph: Option<Arc<Graph>>,
    extractor: Option<Arc<Graph>>,
    route: String,
}

impl IntakeEngine {
    #[cfg(test)]
    fn with_graph(store: WorkStore, graph: Graph, route: &str) -> Self {
        Self {
            store,
            graph: Some(Arc::new(graph)),
            extractor: None,
            route: route.into(),
        }
    }
    pub fn from_env(store: WorkStore) -> Self {
        let configured = (|| -> Result<(Arc<Graph>, Arc<Graph>, String), String> {
            let base = std::env::var("DECEPTICON_QUANTUM_MODEL_BASE_URL")
                .map_err(|_| "model base URL is not configured".to_owned())?;
            let key_file = std::env::var("DECEPTICON_QUANTUM_MODEL_KEY_FILE")
                .map_err(|_| "model key file is not configured".to_owned())?;
            if std::fs::read_to_string(&key_file)
                .ok()
                .is_none_or(|key| key.trim().is_empty())
            {
                return Err("model key file is missing or empty".into());
            }
            let assignments =
                RoleModelCatalog::builtin().resolve(&|key| std::env::var(key).ok())?;
            let assignment = assignments
                .get("decepticon")
                .ok_or("Decepticon model route missing")?;
            let mut config =
                OpenAiConfig::new(base, "unused-template-model").api_key_file(key_file);
            config.temperature = Some(assignment.temperature);
            let (model, info) = model_override::instantiate_openai(&config, &assignment.primary)
                .map_err(|error| error.to_string())?;
            let model = Arc::new(model);
            let graph = intake::build_intake_agent(model.clone(), info.clone())
                .map_err(|error| error.to_string())?;
            let extractor =
                intake::build_scope_extractor(model, info).map_err(|error| error.to_string())?;
            Ok((
                Arc::new(graph),
                Arc::new(extractor),
                assignment.primary.clone(),
            ))
        })();
        match configured {
            Ok((graph, extractor, route)) => Self {
                store,
                graph: Some(graph),
                extractor: Some(extractor),
                route,
            },
            Err(reason) => {
                eprintln!("Decepticon intake awaits model setup: {reason}");
                Self {
                    store,
                    graph: None,
                    extractor: None,
                    route: String::new(),
                }
            }
        }
    }

    pub fn configured(&self) -> bool {
        self.graph.is_some()
    }

    pub async fn resume_pending(&self) {
        if !self.configured() {
            return;
        }
        match self.store.pending_intake_works().await {
            Ok(works) => {
                for work in works {
                    self.dispatch(work);
                }
            }
            Err(error) => eprintln!("cannot resume pending intake: {error}"),
        }
    }

    /// The stdio caller receives its saved turn immediately; model work runs in
    /// the trusted child and never blocks the Tauri request timeout.
    pub fn dispatch(&self, work_id: WorkId) {
        let Some(graph) = self.graph.clone() else {
            return;
        };
        let store = self.store.clone();
        let extractor = self.extractor.clone();
        let route = self.route.clone();
        tokio::spawn(async move {
            loop {
                let turn = match store.claim_intake_turn(&work_id, &route).await {
                    Ok(Some(turn)) => turn,
                    Ok(None) => break,
                    Err(error) => {
                        eprintln!("intake claim failed: {error}");
                        break;
                    }
                };
                let context = match store.intake_context(&turn).await {
                    Ok(context) => context,
                    Err(error) => {
                        eprintln!("intake context blocked: {error}");
                        let _ = store.block_intake_turn(&turn).await;
                        break;
                    }
                };
                let outcome = async {
                    let input_count = context.len();
                    let input = context
                        .into_iter()
                        .map(|(role, content)| json!({"role": role, "content": content}))
                        .collect::<Vec<_>>();
                    let result = tokio::time::timeout(
                        Duration::from_secs(120),
                        graph.invoke(json!({"messages": input})),
                    )
                    .await
                    .map_err(|_| "intake model timed out".to_owned())?
                    .map_err(|error| error.to_string())?;
                    let output = result.value["messages"]
                        .as_array()
                        .ok_or("intake returned no messages")?;
                    if output.len() <= input_count {
                        return Err("intake returned no new message".into());
                    }
                    let final_message = output.last().ok_or("intake returned no message")?;
                    if !messages::is_ai(final_message)
                        || final_message
                            .get("tool_calls")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|calls| !calls.is_empty())
                    {
                        return Err("intake returned an invalid assistant message".into());
                    }
                    let reply = messages::content_text(final_message);
                    if reply.trim().is_empty() {
                        return Err("intake returned empty text".into());
                    }
                    store
                        .complete_intake_turn(&turn, &reply)
                        .await
                        .map_err(|error| error.to_string())
                }
                .await;
                if let Err(error) = outcome {
                    eprintln!("intake turn uncertain: {error}");
                    let _ = store.fail_intake_turn(&turn).await;
                    break;
                }
                if let Some(extractor) = extractor.clone() {
                    let store = store.clone();
                    let turn = turn.clone();
                    tokio::spawn(async move {
                        if let Err(error) = suggest_scope(store, extractor, turn).await {
                            eprintln!("scope suggestion skipped: {error}");
                        }
                    });
                }
            }
        });
    }
}

async fn suggest_scope(
    store: WorkStore,
    graph: Arc<Graph>,
    turn: IntakeTurn,
) -> Result<(), String> {
    let existing = store
        .latest_roe_candidate(&turn.work_id)
        .await
        .map_err(|e| e.to_string())?;
    if existing
        .as_ref()
        .is_some_and(|value| value.source_turn_id.is_none())
    {
        return Ok(());
    }
    let context = store
        .intake_context(&turn)
        .await
        .map_err(|e| e.to_string())?;
    let transcript = context
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect::<Vec<_>>();
    let input = json!({"messages": [{"role": "user", "content": serde_json::to_string(&transcript).map_err(|e| e.to_string())?}]});
    let result = tokio::time::timeout(Duration::from_secs(120), graph.invoke(input))
        .await
        .map_err(|_| "scope extractor timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    let output = result.value["messages"]
        .as_array()
        .ok_or("scope extractor returned no messages")?;
    let response = output.last().ok_or("scope extractor returned no message")?;
    if !messages::is_ai(response)
        || response
            .get("tool_calls")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
    {
        return Err("scope extractor returned an invalid message".into());
    }
    let text = messages::content_text(response);
    let Some(draft) = parse_scope_suggestion(&text) else {
        return Ok(());
    };
    store
        .propose_roe_suggestion(
            &turn.work_id,
            &turn.id,
            existing.as_ref().map(|value| value.id.as_str()),
            &draft,
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::{
        prelude::{ChatModel, Fail, ModelInfo},
        quantum_agent::checkpoint::value::BoxFut,
        quantum_agent_llm::chat_model::ModelRequest,
    };
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn suggestion_requires_explicit_complete_fields_and_rejects_extra_keys() {
        let valid = json!({
            "client":"Client", "authorization_reference":"Reference", "start_date":"2026-12-15", "end_date":"2026-12-15",
            "testing_window":"09:00 to 17:00 PST", "engagement_type":"external", "in_scope":["example.test"],
            "out_of_scope":[], "authorized_windows":[["2026-12-15T09:00:00-08:00","2026-12-15T17:00:00-08:00"]],
            "prohibited_actions":[], "permitted_actions":[]
        });
        assert!(parse_scope_suggestion(&valid.to_string()).is_some());
        let mut unknown = valid.clone();
        unknown["authorization_reference"] = serde_json::Value::Null;
        assert!(parse_scope_suggestion(&unknown.to_string()).is_none());
        let mut injected = valid;
        injected["approve_now"] = json!(true);
        assert!(parse_scope_suggestion(&injected.to_string()).is_none());
        assert!(parse_scope_suggestion(&"x".repeat(MAX_SUGGESTION_BYTES + 1)).is_none());
    }

    struct CountingModel {
        calls: Arc<AtomicUsize>,
        histories: Arc<Mutex<Vec<Vec<serde_json::Value>>>>,
    }

    struct SuggestionModel(String);

    impl ChatModel for SuggestionModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<serde_json::Value, Fail>> {
            let response = self.0.clone();
            Box::pin(async move { Ok(messages::ai(response, None, &[])) })
        }
    }

    #[tokio::test]
    async fn completed_transcript_yields_unapproved_provenance_bound_candidate() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("extract", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "I can draft the reviewed scope.")
            .await
            .unwrap();
        let response = json!({
            "client":"Synthetic client", "authorization_reference":"Synthetic reference", "start_date":"2026-12-15", "end_date":"2026-12-15",
            "testing_window":"PST daytime", "engagement_type":"external", "in_scope":["example.test"], "out_of_scope":[],
            "authorized_windows":[["2026-12-15T09:00:00-08:00","2026-12-15T17:00:00-08:00"]],
            "prohibited_actions":[], "permitted_actions":[]
        }).to_string();
        let graph = intake::build_scope_extractor(
            Arc::new(SuggestionModel(response)),
            ModelInfo::default(),
        )
        .unwrap();
        suggest_scope(store.clone(), Arc::new(graph), turn.clone())
            .await
            .unwrap();
        let candidate = store.latest_roe_candidate(&work.id).await.unwrap().unwrap();
        assert_eq!(candidate.source_turn_id.as_deref(), Some(turn.id.as_str()));
        assert_eq!(
            candidate.source_workflow_revision.as_deref(),
            Some("intake-v1")
        );
        assert!(
            std::fs::metadata(
                home.path()
                    .join("workspace")
                    .join(work.id.as_str())
                    .join("plan/roe.json")
            )
            .is_err()
        );
    }

    impl ChatModel for CountingModel {
        fn invoke(&self, request: ModelRequest) -> BoxFut<Result<serde_json::Value, Fail>> {
            self.histories.lock().unwrap().push(request.messages);
            let number = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(
                async move { Ok(messages::ai(format!("Scope question {number}?"), None, &[])) },
            )
        }
    }

    async fn wait_completed(
        store: &WorkStore,
        work: &WorkId,
        after: i64,
    ) -> crate::work_store::IntakeTurn {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(turn) = store
                    .intake_timeline(work, after, 1)
                    .await
                    .unwrap()
                    .unwrap()
                    .into_iter()
                    .next()
                    && turn.state == "completed"
                {
                    return turn;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("model response persisted")
    }

    #[tokio::test]
    async fn tool_free_graph_answers_first_and_followup_turn_once() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("first", "Assess example.com")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let histories = Arc::new(Mutex::new(Vec::new()));
        let graph = intake::build_intake_agent(
            Arc::new(CountingModel {
                calls: calls.clone(),
                histories: histories.clone(),
            }),
            ModelInfo::default(),
        )
        .unwrap();
        let engine = IntakeEngine::with_graph(store.clone(), graph, "test-model");
        engine.dispatch(work.id.clone());
        let first = wait_completed(&store, &work.id, 0).await;
        assert_eq!(
            first.assistant_content.as_deref(),
            Some("Scope question 1?")
        );
        let next = store
            .submit_intake_turn(&work.id, "second", "Exclude staging")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .submit_intake_turn(&work.id, "second", "Exclude staging")
                .await
                .unwrap()
                .unwrap()
                .id,
            next.id
        );
        let graph_after_route_change = intake::build_intake_agent(
            Arc::new(CountingModel {
                calls: calls.clone(),
                histories: histories.clone(),
            }),
            ModelInfo::default(),
        )
        .unwrap();
        IntakeEngine::with_graph(store.clone(), graph_after_route_change, "test-model-v2")
            .dispatch(work.id.clone());
        let second = wait_completed(&store, &work.id, first.sequence).await;
        assert_eq!(
            second.assistant_content.as_deref(),
            Some("Scope question 2?")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let histories = histories.lock().unwrap();
        let followup = &histories[1];
        assert!(
            followup
                .iter()
                .any(|message| messages::content_text(message) == "Assess example.com")
        );
        assert!(
            followup
                .iter()
                .any(|message| messages::content_text(message) == "Scope question 1?")
        );
        assert!(
            followup
                .iter()
                .any(|message| messages::content_text(message) == "Exclude staging")
        );
    }

    #[tokio::test]
    async fn interrupted_claim_is_uncertain_and_never_auto_claimed() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("first", "Assess example.com")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let (one, two) = tokio::join!(
            store.claim_intake_turn(&work.id, "test-model"),
            store.claim_intake_turn(&work.id, "test-model"),
        );
        assert_eq!(
            usize::from(one.unwrap().is_some()) + usize::from(two.unwrap().is_some()),
            1
        );
        store.mark_interrupted_intake().await.unwrap();
        assert_eq!(
            store
                .intake_timeline(&work.id, 0, 1)
                .await
                .unwrap()
                .unwrap()[0]
                .state,
            "uncertain"
        );
        assert!(
            store
                .claim_intake_turn(&work.id, "test-model")
                .await
                .unwrap()
                .is_none()
        );
    }
}
