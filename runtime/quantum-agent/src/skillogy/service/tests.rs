//! Replays runs that were recorded from the Python service by
//! `packages/decepticon/tests/unit/skillogy/test_rust_skillogy_parity.py`.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use quantum_agent_harness::agents::Fut;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::database::{Access, Database, Record, Records, Statement, Transaction};
use super::*;
use crate::python_call::recorded;
use crate::skillogy::middleware::load;
use crate::skillogy::{SkillScope, SkillogyClient, find, walk};

type Log = Arc<Mutex<Vec<Value>>>;

fn cases(text: &str) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(text).unwrap();
    fixture["cases"].as_array().unwrap().clone()
}

/// A graph that answers with scripted rows and records each statement.
#[derive(Clone, Default)]
pub(super) struct FakeGraph {
    script: Arc<Mutex<VecDeque<Value>>>,
    log: Log,
}

impl FakeGraph {
    fn new(script: &Value) -> Self {
        let script = script.as_array().cloned().unwrap_or_default();
        Self {
            script: Arc::new(Mutex::new(script.into())),
            log: Log::default(),
        }
    }

    fn answer(&self, access: &str, timeout: Value, statement: Statement) -> Records {
        self.log.lock().unwrap().push(json!({
            "cypher": statement.cypher,
            "params": statement.params,
            "access": access,
            "timeout": timeout,
        }));
        let reply = self.script.lock().unwrap().pop_front();
        match reply.expect("a scripted reply") {
            Value::Array(rows) => {
                let rows = rows.iter().map(|row| {
                    let columns = statement.columns.iter();
                    let record = columns.map(|name| ((*name).to_owned(), row[*name].clone()));
                    record.collect::<Record>()
                });
                Ok(rows.collect())
            }
            error => {
                let message = error["message"].as_str().unwrap();
                let kind = match error["error"].as_str().unwrap() {
                    "driver" => "DriverError",
                    _ => "Neo4jError",
                };
                Err(python_error(kind, message))
            }
        }
    }
}

impl Database for FakeGraph {
    fn run(&self, access: Access, statement: Statement) -> Fut<'_, Records> {
        let answer = match access {
            Access::Runtime => {
                let seconds = database::RUNTIME_TIMEOUT.as_secs_f64();
                self.answer("READ", json!(seconds), statement)
            }
            Access::Read => self.answer("READ", Value::Null, statement),
            Access::Write => self.answer("WRITE", Value::Null, statement),
        };
        Box::pin(async move { answer })
    }

    fn begin(&self, limit: Duration) -> Fut<'_, Result<Box<dyn Transaction>, Fail>> {
        let begin = json!({"begin": limit.as_secs()});
        self.log.lock().unwrap().push(begin);
        let transaction = Box::new(FakeTransaction(self.clone())) as Box<dyn Transaction>;
        Box::pin(async move { Ok(transaction) })
    }
}

struct FakeTransaction(FakeGraph);

impl FakeTransaction {
    fn end(&self, how: &str) -> Fut<'static, Result<(), Fail>> {
        self.0.log.lock().unwrap().push(json!(how));
        Box::pin(async { Ok(()) })
    }
}

impl Transaction for FakeTransaction {
    fn run(&mut self, statement: Statement) -> Fut<'_, Records> {
        let answer = self.0.answer("TRANSACTION", Value::Null, statement);
        Box::pin(async move { answer })
    }

    fn commit(self: Box<Self>) -> Fut<'static, Result<(), Fail>> {
        self.end("commit")
    }

    fn rollback(self: Box<Self>) -> Fut<'static, Result<(), Fail>> {
        self.end("rollback")
    }
}

/// The loopback embedding proxy of one case, and what it and the pauses saw.
struct Proxy {
    url: String,
    seen: Log,
    pauses: Log,
}

impl Proxy {
    async fn start(case: &Value) -> Self {
        let replies: VecDeque<Value> = case["proxy"].as_array().cloned().unwrap_or_default().into();
        let (replies, seen) = (Arc::new(Mutex::new(replies)), Log::default());
        let log = seen.clone();
        let app = Router::new().fallback(move |request: Request| {
            let (replies, log) = (replies.clone(), log.clone());
            async move {
                let authorization = request.headers()[header::AUTHORIZATION].to_str().unwrap();
                let mut entry = json!({
                    "path": request.uri().path(),
                    "authorization": authorization,
                });
                let body = to_bytes(request.into_body(), 1 << 20).await.unwrap();
                entry["body"] = serde_json::from_slice(&body).unwrap();
                log.lock().unwrap().push(entry);
                let reply = replies.lock().unwrap().pop_front().unwrap();
                proxy_reply(&reply)
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url,
            seen,
            pauses: Log::default(),
        }
    }

    fn lookup(&self, case: &Value, root: &Path, name: &str) -> Option<String> {
        if let Some(value) = case["env"][name].as_str() {
            return Some(value.replace("<proxy>", &self.url));
        }
        let cache = root.join("cache").to_str().unwrap().to_owned();
        (name == "DECEPTICON_SKILLOGY_EMBED_CACHE").then_some(cache)
    }

    fn embedder(&self, case: &Value, root: &Path) -> Embedder {
        let mut embedder = Embedder::from_lookup(&|name| self.lookup(case, root, name));
        let pauses = self.pauses.clone();
        embedder.pause = Arc::new(move |delay| {
            pauses.lock().unwrap().push(json!(delay.as_secs_f64()));
            Box::pin(async {})
        });
        embedder
    }

    /// The parts of the expected result that every embedding case has.
    fn result(&self, root: &Path) -> Value {
        let cache = root.join("cache");
        let cache = if cache.exists() {
            recorded::files_after(&cache)
        } else {
            json!({})
        };
        json!({
            "proxy_requests": *self.seen.lock().unwrap(),
            "pauses": *self.pauses.lock().unwrap(),
            "cache": cache,
        })
    }
}

fn proxy_reply(reply: &Value) -> Response {
    let status = StatusCode::from_u16(reply["status"].as_u64().unwrap() as u16).unwrap();
    let mut response = Response::builder().status(status);
    if let Some(wait) = reply["retry_after"].as_str() {
        response = response.header("Retry-After", wait);
    }
    let body = reply["body"].as_str().unwrap().to_owned();
    response.body(Body::from(body)).unwrap()
}

fn backend(case: &Value, embedder: Embedder) -> (Backend, FakeGraph) {
    let graph = FakeGraph::new(&case["graph"]);
    let analyzer = case["env"]["DECEPTICON_SKILLOGY_FULLTEXT_ANALYZER"].as_str();
    let database = Arc::new(graph.clone());
    let backend = Backend::new(database, embedder, analyzer.unwrap_or("").into());
    let ready = case["fulltext_ready"] == json!(true);
    backend.fulltext_ready.store(ready, Ordering::SeqCst);
    backend.mark_vector_ready(case["vector_ready_dim"].as_i64().unwrap_or(0));
    (backend, graph)
}

fn merged(mut left: Value, right: Value) -> Value {
    let (Value::Object(all), Value::Object(right)) = (&mut left, right) else {
        panic!("two objects")
    };
    all.extend(right);
    left
}

fn request(case: &Value) -> Request {
    let spec = &case["request"];
    let mut request = Request::builder()
        .method(spec["method"].as_str().unwrap())
        .uri(spec["path"].as_str().unwrap());
    let json_type = json!({"Content-Type": "application/json"});
    let headers = spec.get("headers").unwrap_or(&json_type);
    for (name, value) in headers.as_object().unwrap() {
        request = request.header(name, value.as_str().unwrap());
    }
    let body = spec["body"].as_str().unwrap_or("");
    let body = match spec["encoding"].as_str() {
        Some("latin-1") => body.chars().map(|ch| ch as u8).collect(),
        _ => body.as_bytes().to_vec(),
    };
    request.body(Body::from(body)).unwrap()
}

#[tokio::test]
async fn replies_match_recorded_python_replies() {
    for case in cases(include_str!(
        "../../../fixtures/parity-units/skillogy_service.json"
    )) {
        let root = tempfile::tempdir().unwrap();
        let proxy = Proxy::start(&case).await;
        let (backend, graph) = backend(&case, proxy.embedder(&case, root.path()));
        let key = case["api_key"].as_str().map(str::to_owned);
        let app = app::router(Arc::new(backend), key);
        let response = app.oneshot(request(&case)).await.unwrap();
        let header = |name| {
            let value = response.headers().get(name);
            value.map(|value| value.to_str().unwrap().to_owned())
        };
        let (kind, allow) = (header(header::CONTENT_TYPE), header(header::ALLOW));
        let status = response.status().as_u16();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let actual = json!({
            "status": status,
            "content_type": kind,
            "allow": allow,
            "body": std::str::from_utf8(&body).unwrap(),
            "statements": *graph.log.lock().unwrap(),
        });
        let actual = merged(proxy.result(root.path()), actual);
        assert_eq!(actual, case["expected"], "{}", case["name"]);
    }
}

async fn operate(backend: &Backend, case: &Value) -> Result<Value, Fail> {
    let done = |()| Value::Null;
    match case["operation"].as_str().unwrap() {
        "ensure_vector_index" => {
            let dim = case["dim"].as_i64().unwrap();
            backend.ensure_vector_index(dim).await.map(done)
        }
        "ensure_fulltext_index" => backend.ensure_fulltext_index().await.map(done),
        "ingest" => embed_ingest::ingest(backend).await.map(|stats| {
            json!({
                "embedded": stats.embedded,
                "skipped": stats.skipped,
                "failed": stats.failed,
            })
        }),
        "reconcile" => {
            let release = CatalogRelease::from_cypher(case["text"].as_str().unwrap())?;
            let published = catalog_sync::reconcile(backend.database(), &release).await?;
            Ok(json!(published))
        }
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn graph_updates_match_recorded_python_updates() {
    for case in cases(include_str!(
        "../../../fixtures/parity-units/skillogy_backend.json"
    )) {
        let root = tempfile::tempdir().unwrap();
        let proxy = Proxy::start(&case).await;
        let (backend, graph) = backend(&case, proxy.embedder(&case, root.path()));
        let result = match operate(&backend, &case).await {
            Ok(result) => json!({"result": result}),
            Err(Fail::Py(_, message)) => json!({"error": message}),
            Err(other) => panic!("{other:?}"),
        };
        let state = json!({
            "statements": *graph.log.lock().unwrap(),
            "fulltext_ready": backend.fulltext_ready.load(Ordering::SeqCst),
            "vector_ready_dim": backend.vector_ready_dim.load(Ordering::SeqCst),
        });
        let actual = merged(merged(proxy.result(root.path()), result), state);
        assert_eq!(actual, case["expected"], "{}", case["name"]);
    }
}

#[tokio::test]
async fn embeddings_match_recorded_python_embeddings() {
    for case in cases(include_str!(
        "../../../fixtures/parity-units/skillogy_embeddings.json"
    )) {
        let root = tempfile::tempdir().unwrap();
        if case.get("files").is_some() {
            recorded::write_files(root.path(), &case["files"]);
        }
        let proxy = Proxy::start(&case).await;
        let embedder = proxy.embedder(&case, root.path());
        let texts = case["texts"].as_array().unwrap().iter();
        let texts: Vec<_> = texts.map(|text| text.as_str().unwrap()).collect();
        let mut vectors = Vec::new();
        if case["operation"] == "query" {
            for text in &texts {
                vectors.push(embedder.embed_query(text).await);
            }
        } else {
            vectors = embedder.embed_batch(&texts).await;
        }
        let mut expected = case["expected"].clone();
        let recorded: Vec<Option<embeddings::Vector>> =
            serde_json::from_value(expected["vectors"].take()).unwrap();
        assert_eq!(vectors, recorded, "{}", case["name"]);
        let state = json!({
            "available": embedder.available(),
            "dimension": embedder.dimension(),
            "vectors": null,
        });
        let actual = merged(proxy.result(root.path()), state);
        assert_eq!(actual, expected, "{}", case["name"]);
    }
}

/// The agent tools of this crate against the service of this crate.
#[tokio::test]
async fn the_rust_client_works_with_the_service() {
    let path = "/skills/standard/recon/web-recon/SKILL.md";
    let tag = json!({"labels": ["Tag"], "key": "web", "hop_depth": 1, "edge_chain": ["TAGGED"]});
    let case = json!({"graph": [
        [{"name": "web-recon", "path": path}],
        [{"props": {"name": "web-recon", "path": path, "body": "# Web"}}],
        [tag],
        [{"props": {"name": "web-recon", "path": "/skills/standard/cloud/x/SKILL.md"}}],
    ]});
    let (backend, graph) = backend(&case, Embedder::from_lookup(&|_| None));
    let app = app::router(Arc::new(backend), Some("synthetic-key".into()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client = |key: &str| SkillogyClient::new(&url, Some(key.into())).unwrap();
    let scope = SkillScope::new(vec!["/skills/standard/recon/".into()], "recon").unwrap();
    let args = |value: Value| value.as_object().unwrap().clone();
    let good = client("synthetic-key");

    let by_tag = args(json!({"tag": "web"}));
    let found = find(&good, &scope, &by_tag).await.unwrap();
    assert!(found.contains(r#""count": 1"#), "{found}");
    let by_path = args(json!({"name_or_path": path}));
    let loaded = load(&good, &scope, &by_path).await.unwrap();
    assert!(loaded.ends_with("\n\n# Web\n"), "{loaded}");
    let seed = args(json!({"from_path": path}));
    let walked = walk(&good, &scope, &seed).await.unwrap();
    assert!(walked.contains(r#""key": "web""#), "{walked}");
    let hidden = load(&good, &scope, &by_path).await.unwrap();
    assert!(hidden.contains("no Skill at path"), "{hidden}");
    let statements = graph.log.lock().unwrap().len();
    assert_eq!(statements, 4);

    let empty = find(&good, &scope, &args(json!({}))).await.unwrap();
    assert!(empty.contains("HTTP 400"), "{empty}");
    let refused = find(&client("other-key"), &scope, &by_tag).await.unwrap();
    assert!(refused.contains("HTTP 401"), "{refused}");
    assert_eq!(graph.log.lock().unwrap().len(), statements);
}

#[tokio::test]
async fn a_failed_background_step_does_not_stop_the_next_one() {
    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("skills.cypher");
    std::fs::write(&dump, "MERGE (n:Skill {name: 'a'});\n").unwrap();
    let down = json!({"error": "driver", "message": "down"});
    let case = json!({"graph": [down, down]});
    let (backend, graph) = backend(&case, Embedder::from_lookup(&|_| None));
    ingest(&backend, &dump).await;
    let log = graph.log.lock().unwrap().clone();
    assert!(log[0]["cypher"].as_str().unwrap().contains("Analyzers"));
    assert!(
        log[1]["cypher"]
            .as_str()
            .unwrap()
            .contains("SkillogyCatalog")
    );
    let missing = reconcile_catalog(&backend, &root.path().join("none")).await;
    assert!(matches!(missing, Err(Fail::Py("FileNotFoundError", _))));
}

#[test]
fn settings_have_the_python_names_and_defaults() {
    let default = Settings::from_lookup(&|_| None).unwrap();
    assert_eq!(default.address().to_string(), "0.0.0.0:9100");
    assert_eq!(default.neo4j.uri, "bolt://neo4j:7687");
    assert_eq!(default.neo4j.user, "neo4j");
    assert_eq!(default.neo4j.password, "decepticon-graph");
    assert_eq!(default.neo4j.database, "neo4j");
    assert_eq!(default.cypher_path, Path::new("/app/skills.cypher"));
    assert_eq!(default.api_key, None);
    let set = Settings::from_lookup(&|name| match name {
        "SKILLOGY_REST_PORT" => Some("19100".into()),
        "DECEPTICON_SKILLOGY_FULLTEXT_ANALYZER" => Some("cjk".into()),
        _ => Some(name.to_lowercase()),
    });
    let set = set.unwrap();
    assert_eq!((set.port, set.analyzer.as_str()), (19100, "cjk"));
    assert_eq!(set.neo4j.uri, "skillogy_neo4j_uri");
    assert_eq!(set.neo4j.password, "skillogy_neo4j_password");
    assert_eq!(set.api_key.as_deref(), Some("skillogy_api_key"));
    assert!(Settings::from_lookup(&|_| Some("x".into())).is_err());
}

#[test]
fn json_errors_match_recorded_python_errors() {
    for case in cases(include_str!(
        "../../../fixtures/parity-units/skillogy_json.json"
    )) {
        let error = crate::reporting::export::parse_json(case["text"].as_str().unwrap());
        let error = error.expect_err("invalid JSON");
        assert_eq!(error, case["expected"]["error"], "{}", case["name"]);
    }
}
