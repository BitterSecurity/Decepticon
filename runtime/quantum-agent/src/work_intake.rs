use std::{sync::Arc, time::Duration};

use quantum_agent_harness::prelude::{Graph, OpenAiConfig, messages};
use serde_json::json;

use crate::{
    agent::intake,
    model_override,
    role_models::RoleModelCatalog,
    work_store::{WorkId, WorkStore},
};

#[derive(Clone)]
pub struct IntakeEngine {
    store: WorkStore,
    graph: Option<Arc<Graph>>,
    route: String,
}

impl IntakeEngine {
    #[cfg(test)]
    fn with_graph(store: WorkStore, graph: Graph, route: &str) -> Self {
        Self {
            store,
            graph: Some(Arc::new(graph)),
            route: route.into(),
        }
    }

    /// Resolve the configured Decepticon role without exposing the model key
    /// to the renderer or a model-callable tool.
    pub fn from_env(store: WorkStore) -> Self {
        let configured = (|| -> Result<(Arc<Graph>, String), String> {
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
            let graph = intake::build_intake_agent(Arc::new(model), info)
                .map_err(|error| error.to_string())?;
            Ok((Arc::new(graph), assignment.primary.clone()))
        })();
        match configured {
            Ok((graph, route)) => Self {
                store,
                graph: Some(graph),
                route,
            },
            Err(reason) => {
                eprintln!("Decepticon intake awaits model setup: {reason}");
                Self {
                    store,
                    graph: None,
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

    /// Return to the private caller after the turn is saved; model work is
    /// claimed and executed only in the trusted service process.
    pub fn dispatch(&self, work_id: WorkId) {
        if self.graph.is_none() {
            return;
        }
        let engine = self.clone();
        tokio::spawn(async move { engine.run_pending(work_id).await });
    }

    async fn run_pending(&self, work_id: WorkId) {
        let Some(graph) = self.graph.clone() else {
            return;
        };
        let store = self.store.clone();
        let route = self.route.clone();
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::{
        prelude::{ChatModel, Fail, ModelInfo},
        quantum_agent::checkpoint::value::BoxFut,
        quantum_agent_llm::chat_model::ModelRequest,
    };
    use std::sync::Mutex;

    use reqwest::Client;
    use serde_json::Value;

    struct QuestionModel(Arc<Mutex<Vec<Vec<serde_json::Value>>>>);

    impl ChatModel for QuestionModel {
        fn invoke(&self, request: ModelRequest) -> BoxFut<Result<serde_json::Value, Fail>> {
            assert!(request.tools.is_empty());
            let mut calls = self.0.lock().expect("model calls");
            calls.push(request.messages);
            let reply = if calls.len() == 1 {
                "Which systems are excluded?"
            } else {
                "What is the authorized time window?"
            };
            Box::pin(async move { Ok(messages::ai(reply, None, &[])) })
        }
    }

    #[tokio::test]
    async fn tool_free_questions_follow_saved_work_history() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("first", "Assess example.com")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let graph = intake::build_intake_agent(
            Arc::new(QuestionModel(captured.clone())),
            ModelInfo::default(),
        )
        .unwrap();
        assert!(!graph.nodes.contains_key("tools"));
        let engine = IntakeEngine::with_graph(store.clone(), graph, "local-test-model");
        engine.run_pending(work.id.clone()).await;
        let first = store
            .intake_timeline(&work.id, 0, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first[0].state, "completed");
        assert_eq!(
            first[0].assistant_content.as_deref(),
            Some("Which systems are excluded?")
        );
        store
            .submit_intake_turn(&work.id, "second", "Exclude staging")
            .await
            .unwrap();
        engine.run_pending(work.id.clone()).await;
        let second = store
            .intake_timeline(&work.id, first[0].sequence, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second[0].state, "completed");
        assert_eq!(
            second[0].assistant_content.as_deref(),
            Some("What is the authorized time window?")
        );
        {
            let calls = captured.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert!(calls[1]
                .iter()
                .any(|message| messages::content_text(message) == "Which systems are excluded?"));
        }
        drop(engine);
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        assert_eq!(
            reopened
                .intake_timeline(&work.id, first[0].sequence, 1)
                .await
                .unwrap(),
            Some(second)
        );
    }

    #[tokio::test]
    async fn missing_model_leaves_first_turn_pending() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("first", "Assess example.com")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let engine = IntakeEngine {
            store: store.clone(),
            graph: None,
            route: String::new(),
        };
        engine.run_pending(work.id.clone()).await;
        let timeline = store
            .intake_timeline(&work.id, 0, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(timeline[0].state, "pending");
        assert!(
            store
                .pending_intake_works()
                .await
                .unwrap()
                .contains(&work.id)
        );
    }

    #[tokio::test]
    async fn private_service_provisions_then_answers_saved_chat_turns() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let graph = intake::build_intake_agent(
            Arc::new(QuestionModel(captured.clone())),
            ModelInfo::default(),
        )
        .unwrap();
        let engine = IntakeEngine::with_graph(store.clone(), graph, "local-test-model");
        let secret = [0x42; 32];
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                crate::work_service::router_with_intake(store, secret, engine),
            )
            .await
            .unwrap();
        });
        let client = Client::builder()
            .default_headers({
                let mut headers = reqwest::header::HeaderMap::new();
                headers.insert(
                    "x-decepticon-work-auth",
                    data_encoding::HEXLOWER.encode(&secret).parse().unwrap(),
                );
                headers
            })
            .build()
            .unwrap();
        let work: Value = client
            .post(format!("{url}/v1/works"))
            .json(&json!({"request_id":"first", "first_message":"Assess example.com"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = work["id"].as_str().unwrap();
        client
            .post(format!("{url}/v1/works/{id}/provision"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let turns_url = format!("{url}/v1/works/{id}/intake-turns");
        let first = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let turns: Vec<Value> = client
                    .get(&turns_url)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if turns[0]["state"] == "completed" {
                    break turns[0].clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(first["assistant_content"], "Which systems are excluded?");
        let second: Value = client
            .post(&turns_url)
            .json(&json!({"request_id":"second", "content":"Exclude staging"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let retry: Value = client
            .post(&turns_url)
            .json(&json!({"request_id":"second", "content":"Exclude staging"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(retry["id"], second["id"]);
        let after = first["sequence"].as_i64().unwrap();
        let second_done = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let turns: Vec<Value> = client
                    .get(format!("{turns_url}?after_sequence={after}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if turns[0]["state"] == "completed" {
                    break turns[0].clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(second_done["id"], second["id"]);
        assert_eq!(
            second_done["assistant_content"],
            "What is the authorized time window?"
        );
        assert_eq!(captured.lock().unwrap().len(), 2);
        server.abort();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn local_socket_provisions_and_persists_tool_free_reply() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let graph = intake::build_intake_agent(
            Arc::new(QuestionModel(Arc::new(Mutex::new(Vec::new())))),
            ModelInfo::default(),
        )
        .unwrap();
        let engine = IntakeEngine::with_graph(store.clone(), graph, "local-test-model");
        let listener = crate::local_attach::LocalListener::bind(home.path())
            .await
            .unwrap();
        let socket = crate::local_attach::linux_endpoint(home.path()).unwrap();
        let server = tokio::spawn(async move {
            crate::local_attach::serve_local(listener, store, Some(engine))
                .await
                .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .unix_socket(socket)
            .build()
            .unwrap();
        let work: Value = client
            .post("http://localhost/v1/works")
            .json(&json!({"request_id":"first", "first_message":"Assess example.com"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = work["id"].as_str().unwrap();
        client
            .post(format!("http://localhost/v1/works/{id}/provision"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let turns_url = format!("http://localhost/v1/works/{id}/intake-turns");
        let reply = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let turns: Vec<Value> = client
                    .get(&turns_url)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if turns[0]["state"] == "completed" {
                    break turns[0]["assistant_content"].clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(reply, "Which systems are excluded?");
        server.abort();
    }
}
