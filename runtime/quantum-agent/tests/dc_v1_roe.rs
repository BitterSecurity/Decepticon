//! RoE proposal and approval on `/dc/v1`.

use std::{path::Path, sync::Arc, time::Duration};

use decepticon_quantum_runtime::dc_v1::{
    self,
    roe::{APPROVAL_TOKEN_HEADER, RoeApprovals},
};
use quantum_agent_harness::quantum_agent::{
    checkpoint::value::CVal,
    constants::START,
    errors::Fail,
    graph::{CompileOpts, StateGraph, node_fn},
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const APPROVAL_TOKEN: &str = "operator-approval-token";
const ENGAGEMENT: &str = "local-review";

fn token_hash(token: &str) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(token))
}

/// Serve the real thread API with a graph that stays busy for a moment.
async fn serve(roe: RoeApprovals) -> String {
    let mut graph = StateGraph::messages_state();
    graph
        .add_node(
            "hold",
            node_fn(|_state, _ctx| async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                Ok::<_, Fail>(Vec::<(String, CVal)>::new())
            }),
        )
        .unwrap();
    graph.add_edge(START, "hold").unwrap();
    let graph = Arc::new(graph.compile(CompileOpts::default()).unwrap());
    let mut graphs = quantum_agent_api::GraphRegistry::new();
    graphs.register("decepticon", graph.clone());
    graphs.register("soundwave", graph);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = quantum_agent_api::app(quantum_agent_api::ServerConfig::in_memory(graphs))
        .await
        .merge(dc_v1::routes(base.clone(), roe));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

fn document(target: &str) -> Value {
    json!({
        "engagement_name": ENGAGEMENT,
        "client": "Example Client",
        "authorization_reference": "AUTH-1",
        "start_date": "2026-01-01",
        "end_date": "2026-01-31",
        "engagement_type": "external",
        "testing_window": "Weekdays",
        "in_scope": [{"target": target, "type": "target"}],
        "out_of_scope": [],
        "prohibited_actions": ["denial of service"],
        "machine_enforcement": {
            "in_scope": [target],
            "out_of_scope": [],
            "authorized_windows": [["2026-01-01T00:00:00Z", "2026-01-31T00:00:00Z"]],
        }
    })
}

struct Api {
    client: Client,
    base: String,
    workspace: String,
}

impl Api {
    fn new(base: String, workspace: &Path) -> Self {
        Self {
            client: Client::builder().no_proxy().build().unwrap(),
            base,
            workspace: workspace.to_str().unwrap().into(),
        }
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request
            .query(&[
                ("engagement", ENGAGEMENT),
                ("workspace", self.workspace.as_str()),
            ])
            .send()
            .await
            .unwrap();
        (response.status(), response.json().await.unwrap())
    }

    async fn state(&self) -> Value {
        let url = format!("{}/dc/v1/engagements/{ENGAGEMENT}", self.base);
        let (status, body) = self.send(self.client.get(url)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn propose(&self, target: &str, replaces: i32) -> (StatusCode, Value) {
        let url = format!("{}/dc/v1/engagements/{ENGAGEMENT}/roe", self.base);
        let body = json!({"document": document(target), "replaces": replaces});
        self.send(self.client.post(url).json(&body)).await
    }

    async fn approve(
        &self,
        proposed: &Value,
        action: &str,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let url = format!(
            "{}/dc/v1/engagements/{ENGAGEMENT}/roe/{}/approval",
            self.base, proposed["version"]
        );
        let mut request = self.client.post(url).json(&json!({
            "document_sha256": proposed["document_sha256"],
            "policy_sha256": proposed["policy_sha256"],
            "action_id": action,
        }));
        if let Some(token) = token {
            request = request.header(APPROVAL_TOKEN_HEADER, token);
        }
        self.send(request).await
    }

    async fn session(&self, role: &str) -> String {
        let (status, body) = self
            .send(
                self.client
                    .post(format!("{}/dc/v1/engagements", self.base))
                    .json(&json!({
                        "engagement": ENGAGEMENT, "workspace": self.workspace, "role": role
                    })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["session"].as_str().unwrap().into()
    }

    async fn message(&self, session: &str) -> (StatusCode, Value) {
        let url = format!("{}/dc/v1/sessions/{session}/messages", self.base);
        self.send(self.client.post(url).json(&json!({"message": "go"})))
            .await
    }

    async fn cancel(&self, session: &str) {
        let url = format!("{}/dc/v1/sessions/{session}/cancel", self.base);
        let (status, body) = self.send(self.client.post(url)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

fn publish(workspace: &Path, document: &Value) {
    std::fs::create_dir_all(workspace.join("plan")).unwrap();
    std::fs::write(
        workspace.join("plan/roe.json"),
        document.as_str().unwrap().as_bytes(),
    )
    .unwrap();
}

#[test]
fn approval_token_must_be_a_digest_that_agents_do_not_hold() {
    let new = |hash: &str| RoeApprovals::new(None, Some(hash.into()), Some("shared-api-token"));
    assert!(new(&token_hash(APPROVAL_TOKEN)).is_ok());
    assert!(new(APPROVAL_TOKEN).is_err());
    assert!(new(&token_hash("shared-api-token")).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_is_refused_without_a_token_or_a_database() {
    let workspace = tempfile::tempdir().unwrap();
    let proposed = json!({"version": 1, "document_sha256": "0", "policy_sha256": "0"});
    let action = uuid::Uuid::new_v4().to_string();

    let unconfigured = Api::new(serve(Default::default()).await, workspace.path());
    let (status, _) = unconfigured
        .approve(&proposed, &action, Some(APPROVAL_TOKEN))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Without RoE storage, starting keeps its existing behavior.
    let session = unconfigured.session("decepticon").await;
    assert_eq!(unconfigured.message(&session).await.0, StatusCode::OK);

    let roe = RoeApprovals::new(None, Some(token_hash(APPROVAL_TOKEN)), None).unwrap();
    let configured = Api::new(serve(roe).await, workspace.path());
    for token in [None, Some("wrong")] {
        let (status, _) = configured.approve(&proposed, &action, token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token:?}");
    }
    let (status, _) = configured
        .approve(&proposed, &action, Some(APPROVAL_TOKEN))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires explicit loopback DECEPTICON_TEST_ROE_POSTGRES_URL to dc_roe_test* database"]
async fn only_an_approved_and_published_roe_can_run() {
    let uri = std::env::var("DECEPTICON_TEST_ROE_POSTGRES_URL").expect("synthetic database URL");
    let mut scoped = url::Url::parse(&uri).unwrap();
    assert!(matches!(scoped.host_str(), Some("127.0.0.1" | "localhost")));
    assert!(scoped.path().starts_with("/dc_roe_test"));
    let (admin, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let schema = format!("roe_{}", uuid::Uuid::new_v4().simple());
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    scoped
        .query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let approvals = || {
        RoeApprovals::new(
            Some(scoped.to_string()),
            Some(token_hash(APPROVAL_TOKEN)),
            None,
        )
        .unwrap()
    };
    let workspace = tempfile::tempdir().unwrap();
    let api = Api::new(serve(approvals()).await, workspace.path());
    let action = || uuid::Uuid::new_v4().to_string();

    // An engagement without a proposal is a draft and still starts as before.
    assert_eq!(api.state().await["state"], "draft");
    let session = api.session("decepticon").await;
    assert_eq!(api.message(&session).await.0, StatusCode::OK);
    api.cancel(&session).await;

    // Proposing creates version 1. A stale or invalid proposal does not.
    let (status, first) = api.propose("example.com", 0).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["network_policy"][0]["host"], "example.com");
    assert_eq!(
        first["guidance"]["prohibited_actions"][0],
        "denial of service"
    );
    assert_eq!(
        token_hash(first["document"].as_str().unwrap()),
        first["document_sha256"]
    );
    assert_eq!(api.propose("example.org", 0).await.0, StatusCode::CONFLICT);
    assert_eq!(
        api.propose("agency.gov", 1).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(api.state().await["state"], "review");

    // Publishing without approval does not allow execution. Planning may go on.
    publish(workspace.path(), &first["document"]);
    assert_eq!(api.message(&session).await.0, StatusCode::CONFLICT);
    let planning = api.session("soundwave").await;
    assert_eq!(api.message(&planning).await.0, StatusCode::OK);
    api.cancel(&planning).await;

    // The API token alone, or different content, cannot approve.
    let approval = action();
    assert_eq!(
        api.approve(&first, &approval, None).await.0,
        StatusCode::FORBIDDEN
    );
    let mut altered = first.clone();
    altered["document_sha256"] = json!(token_hash("something else"));
    assert_eq!(
        api.approve(&altered, &approval, Some(APPROVAL_TOKEN))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(api.state().await["state"], "review");

    // Repeating one action is harmless. A second action is not accepted.
    for _ in 0..2 {
        let (status, body) = api.approve(&first, &approval, Some(APPROVAL_TOKEN)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["approval"]["action_id"], json!(approval));
    }
    assert_eq!(
        api.approve(&first, &action(), Some(APPROVAL_TOKEN)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(api.state().await["state"], "approved");

    // Only the exact approved document can run.
    std::fs::write(
        workspace.path().join("plan/roe.json"),
        document("example.net").to_string(),
    )
    .unwrap();
    assert_eq!(api.message(&session).await.0, StatusCode::CONFLICT);
    std::fs::remove_file(workspace.path().join("plan/roe.json")).unwrap();
    assert_eq!(api.message(&session).await.0, StatusCode::CONFLICT);
    publish(workspace.path(), &first["document"]);
    let (status, body) = api.message(&session).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.state().await["state"], "running");

    // A new scope can be proposed during a run but not approved until it stops.
    let (status, second) = api.propose("example.org", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    let expansion = action();
    assert_eq!(
        api.approve(&second, &expansion, Some(APPROVAL_TOKEN))
            .await
            .0,
        StatusCode::CONFLICT
    );
    api.cancel(&session).await;
    // The same action ID cannot approve a different version.
    assert_eq!(
        api.approve(&second, &approval, Some(APPROVAL_TOKEN))
            .await
            .0,
        StatusCode::CONFLICT
    );
    // While version 2 waits, approved version 1 remains in force.
    let (status, body) = api.message(&session).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    api.cancel(&session).await;
    let (status, body) = api.approve(&second, &expansion, Some(APPROVAL_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.message(&session).await.0, StatusCode::CONFLICT);

    // A restarted server reads the same versions, and history is unchanged.
    let restarted = Api::new(serve(approvals()).await, workspace.path());
    let state = restarted.state().await;
    assert_eq!(state["approved"]["version"], 2, "{state}");
    let url = format!("{}/dc/v1/engagements/{ENGAGEMENT}/roe/1", restarted.base);
    let (_, history) = restarted.send(restarted.client.get(url)).await;
    assert_eq!(history["document"], first["document"]);

    // Two operators proposing at once cannot both create version 3.
    let (left, right) = tokio::join!(
        restarted.propose("a.example.com", 2),
        restarted.propose("b.example.com", 2)
    );
    let mut statuses = [left.0.as_u16(), right.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409]);

    // Altered storage is refused rather than trusted.
    admin
        .batch_execute(&format!(
            "UPDATE {schema}.decepticon_roe_versions SET document = '{{}}' WHERE version = 2"
        ))
        .await
        .unwrap();
    assert_eq!(
        restarted.message(&session).await.0,
        StatusCode::NOT_FOUND,
        "the in-memory session belongs to the first server"
    );
    assert_eq!(
        api.message(&session).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
