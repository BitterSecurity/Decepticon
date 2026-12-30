use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use quantum_agent_harness::prelude::{Graph, OpenAiConfig, messages};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::intake,
    model_override, model_route,
    work_store::{
        WorkId, WorkStore,
        intake_model::{self, IntakeModel},
    },
};

const MAX_KEY_BYTES: usize = 8192;
const MAX_MODEL_ID_BYTES: usize = 256;

#[derive(Clone)]
struct ActiveModel {
    graph: Arc<Graph>,
    route: String,
}

/// The model saved by the operator, reloaded when its revision changes so a
/// running service follows new settings without a restart.
struct SavedModel {
    home: PathBuf,
    loaded: Mutex<Option<(Uuid, Option<ActiveModel>)>>,
}

#[derive(Clone)]
pub struct IntakeEngine {
    store: WorkStore,
    inherited: Option<ActiveModel>,
    saved: Option<Arc<SavedModel>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveModelRequest {
    base_url: String,
    model: String,
    api_key: Option<String>,
}

fn connect(config: &OpenAiConfig, model: &str) -> Result<ActiveModel, String> {
    let (client, info) =
        model_override::instantiate_openai(config, model).map_err(|error| error.to_string())?;
    let graph = intake::build_intake_agent(crate::llm_timeout::share_openai_model(client), info)
        .map_err(|error| error.to_string())?;
    Ok(ActiveModel {
        graph: Arc::new(graph),
        route: model.to_owned(),
    })
}

fn connect_saved(home: &Path, saved: &IntakeModel) -> Result<ActiveModel, String> {
    let mut config = OpenAiConfig::new(saved.base_url.clone(), "unused-template-model");
    if let Some(key_file) = saved.key_file(home) {
        config = config.api_key_file(key_file);
    }
    connect(&config, &saved.model)
}

async fn ask(graph: &Arc<Graph>, input: Vec<Value>, limit: Duration) -> Result<String, String> {
    let input_count = input.len();
    let result = tokio::time::timeout(limit, graph.invoke(json!({"messages": input})))
        .await
        .map_err(|_| "the model did not answer in time".to_owned())?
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
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
    {
        return Err("intake returned an invalid assistant message".into());
    }
    let reply = messages::content_text(final_message);
    if reply.trim().is_empty() {
        return Err("intake returned empty text".into());
    }
    Ok(reply)
}

/// Save a model connection only after it answers one short request through the
/// same client that intake uses. A rejected connection leaves the previous
/// settings in place.
pub async fn save_model(home: &Path, request: SaveModelRequest) -> Result<IntakeModel, String> {
    let (base_url, loopback) = model_route::direct_base_url(&request.base_url)?;
    let model = request.model.trim();
    if model.is_empty() || model.len() > MAX_MODEL_ID_BYTES || model.chars().any(char::is_control) {
        return Err("Enter a model ID of up to 256 characters.".into());
    }
    let entered = request
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let key = match entered {
        Some(key) if key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) => {
            return Err("Enter an API key of up to 8 KiB on one line.".into());
        }
        Some(key) => Some(key.to_owned()),
        // A saved key is reused only for the server it was entered for.
        None => match intake_model::load(home)
            .ok()
            .flatten()
            .filter(|saved| saved.base_url == base_url)
            .and_then(|saved| saved.key_file(home))
        {
            Some(path) => Some(
                std::fs::read_to_string(path)
                    .map_err(|_| "The saved API key cannot be read. Enter it again.")?,
            ),
            None if loopback => None,
            None => return Err("Enter the API key for this server.".into()),
        },
    };
    let staged = intake_model::stage(home, base_url, model.to_owned(), key.as_deref())
        .map_err(|error| error.to_string())?;
    let outcome = async {
        let active = connect_saved(home, &staged)?;
        let probe = vec![json!({"role": "user", "content": "Reply with the word ready."})];
        ask(&active.graph, probe, Duration::from_secs(60)).await?;
        intake_model::publish(home, &staged).map_err(|error| error.to_string())
    }
    .await;
    if let Err(error) = outcome {
        intake_model::discard(home, &staged);
        let error = match &key {
            Some(key) => error.replace(key.as_str(), "[API key]"),
            None => error,
        };
        let detail: String = error
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(400)
            .collect();
        return Err(format!("The model did not answer: {detail}"));
    }
    Ok(staged)
}

impl IntakeEngine {
    #[cfg(test)]
    fn with_graph(store: WorkStore, graph: Graph, route: &str) -> Self {
        Self {
            store,
            inherited: Some(ActiveModel {
                graph: Arc::new(graph),
                route: route.into(),
            }),
            saved: None,
        }
    }

    /// Prefer the model the operator saved for this home, then the model route
    /// in the service environment. Neither exposes the key to the renderer or
    /// a model-callable tool.
    pub async fn open(store: WorkStore, home: &Path) -> Self {
        let inherited = async {
            let env = |key: &str| std::env::var(key).ok();
            let resolved = model_route::resolve(&env, false).await?;
            let assignment = resolved
                .assignment("decepticon")
                .cloned()
                .ok_or("Decepticon model route missing")?;
            let mut config = OpenAiConfig::new(resolved.base_url, "unused-template-model")
                .api_key_file(resolved.key_file);
            config.temperature = Some(assignment.temperature);
            connect(&config, &assignment.primary)
        }
        .await;
        let engine = Self {
            store,
            inherited: inherited.as_ref().ok().cloned(),
            saved: Some(Arc::new(SavedModel {
                home: home.to_owned(),
                loaded: Mutex::new(None),
            })),
        };
        // Startup is not an operator retry, so uncertain turns stay as they are.
        if engine.refresh().0.is_none()
            && let Err(reason) = inherited
        {
            eprintln!("Decepticon intake awaits model setup: {reason}");
        }
        engine
    }

    /// Return the model to use now and whether the operator just replaced it.
    fn refresh(&self) -> (Option<ActiveModel>, bool) {
        let Some(saved) = &self.saved else {
            return (self.inherited.clone(), false);
        };
        let model = match intake_model::load(&saved.home) {
            Ok(Some(model)) => model,
            Ok(None) => return (self.inherited.clone(), false),
            Err(error) => {
                eprintln!("cannot load the saved intake model: {error}");
                return (None, false);
            }
        };
        let mut loaded = saved.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((revision, active)) = &*loaded
            && *revision == model.revision
        {
            return (active.clone(), false);
        }
        let active = connect_saved(&saved.home, &model)
            .inspect_err(|error| eprintln!("cannot use the saved intake model: {error}"))
            .ok();
        *loaded = Some((model.revision, active.clone()));
        let replaced = active.is_some();
        (active, replaced)
    }

    fn active(&self) -> Option<ActiveModel> {
        let (active, replaced) = self.refresh();
        if replaced {
            let engine = self.clone();
            tokio::spawn(async move {
                if let Err(error) = engine.store.retry_uncertain_intake().await {
                    eprintln!("cannot retry failed intake: {error}");
                }
                engine.resume_pending().await;
            });
        }
        active
    }

    pub fn configured(&self) -> bool {
        self.active().is_some()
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
        if !self.configured() {
            return;
        }
        let engine = self.clone();
        tokio::spawn(async move { engine.run_pending(work_id).await });
    }

    async fn run_pending(&self, work_id: WorkId) {
        let store = self.store.clone();
        while let Some(model) = self.active() {
            let turn = match store.claim_intake_turn(&work_id, &model.route).await {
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
                let input = context
                    .into_iter()
                    .map(|(role, content)| json!({"role": role, "content": content}))
                    .collect();
                let reply = ask(&model.graph, input, Duration::from_secs(120)).await?;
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

    use reqwest::Client;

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
            inherited: None,
            saved: None,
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
        let status: crate::work_service::IntakeStatusView = client
            .get(format!("{url}/v1/intake-status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(status.configured);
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

    #[cfg(unix)]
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
        let socket = crate::local_attach::unix_endpoint(home.path()).unwrap();
        let server = tokio::spawn(async move {
            crate::local_attach::serve_local(listener, store, Some(engine), None)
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
