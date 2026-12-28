//! Requests, stream recovery and errors against loopback servers.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use axum::body::Body;
use common::{Server, broken_stream, reply, reply_json};
use decepticon_tui::api::{
    EventStream, GraphApi, JoinOptions, LangGraphClient, RecoverOptions, RunPayload, StreamPart,
    ThreadSearch, api_key, recover_stream,
};
use decepticon_tui::commands::assistant_graph::assistant_graph_registered;
use decepticon_tui::commands::role_purpose::role_purpose;
use decepticon_tui::env::Env;
use decepticon_tui::error::{Error, Result};
use decepticon_tui::host::Host;
use decepticon_tui::http::Http;
use decepticon_tui::signal::AbortSignal;
use futures::StreamExt;
use serde_json::{Value, json};

const SSE: &str = "text/event-stream";

fn client(url: &str) -> LangGraphClient {
    LangGraphClient::new(Http::new().expect("client"), url, None)
}

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/sdk_requests.json")).expect("golden file")
}

fn recording_reply(request: &common::Seen) -> axum::response::Response {
    if !request.url.contains("/stream") {
        return reply_json(200, &json!({}));
    }
    if request.method == "GET" {
        return reply(
            200,
            SSE,
            Body::from("id: 2\nevent: values\ndata: {\"b\":2}\n\n"),
        );
    }
    let mut response = reply(
        200,
        SSE,
        broken_stream("id: 1\nevent: metadata\ndata: {\"run_id\":\"r\"}\n\n"),
    );
    response.headers_mut().insert(
        "location",
        "/threads/t/runs/r/stream".parse().expect("header"),
    );
    response
}

/// `tests/golden/generate/sdk_requests.mjs` performs the same operations.
#[tokio::test]
async fn sends_the_same_requests_as_the_sdk() -> Result<()> {
    let server = Server::start(recording_reply).await;
    let env = Env::from_pairs([("DECEPTICON_QUANTUM_API_TOKEN", " secret-key ")]);
    let url = format!("{}/", server.url);
    let client = LangGraphClient::new(Http::new()?, &url, api_key(&env, &url));
    let metadata = json!({ "assistantId": "decepticon", "title": "né" });
    let none = AbortSignal::default;
    client.create_thread(metadata.clone()).await?;
    client.update_thread("t", metadata.clone()).await?;
    client.get_thread("t", none()).await?;
    client
        .search_threads(ThreadSearch {
            metadata,
            limit: 100,
            offset: 5,
        })
        .await?;
    client.get_state("t", none()).await?;
    client
        .cancel_run("t", "r", true, "rollback", none())
        .await?;
    client
        .cancel_run("t", "r", false, "interrupt", none())
        .await?;
    let payload = RunPayload {
        input: Some(json!({ "messages": [] })),
        config: Some(json!({ "configurable": { "a": 1 } })),
        ..RunPayload::default()
    };
    let options = JoinOptions {
        last_event_id: "9".into(),
        ..JoinOptions::default()
    };
    let mut events = collect(client.stream_run("t", "decepticon", payload)).await?;
    events.extend(collect(client.join_stream("t", "r", options)).await?);

    let requests: Vec<Value> = server
        .requests()
        .iter()
        .map(common::Seen::to_golden)
        .collect();
    let golden = golden();
    assert_eq!(Value::Array(requests), golden["requests"]);
    let events: Vec<Value> = events
        .iter()
        .map(|part| json!({ "id": part.id, "event": part.event, "data": part.data }))
        .collect();
    assert_eq!(Value::Array(events), golden["events"]);
    Ok(())
}

/// The key would go along with the request.
#[tokio::test]
async fn never_follows_the_api_to_another_server() {
    let destination = Server::start(|_| reply_json(200, &json!([]))).await;
    let location = destination.url.clone();
    let redirector = Server::start(move |_| {
        let mut response = reply_json(403, &json!({}));
        *response.status_mut() = axum::http::StatusCode::TEMPORARY_REDIRECT;
        let location = location.parse().expect("header");
        response.headers_mut().insert("location", location);
        response
    })
    .await;
    let env = Env::from_pairs([
        ("DECEPTICON_QUANTUM_API_TOKEN", "secret-key"),
        ("DECEPTICON_API_URL", redirector.url.as_str()),
    ]);
    let host = Host::new(env).expect("host");
    let registered = assistant_graph_registered(&host, "decepticon", &redirector.url).await;
    assert!(!registered.expect("answer"));
    role_purpose(&host, "decepticon", &redirector.url)
        .await
        .expect_err("redirect");
    for request in redirector.requests() {
        assert_eq!(request.to_golden()["headers"]["x-api-key"], "secret-key");
    }
    assert!(destination.requests().is_empty());
}

/// The server names the path of a stream that broke, which must not lead away.
#[tokio::test]
async fn a_broken_stream_does_not_continue_elsewhere() {
    let server = Server::start(|_| {
        let body = broken_stream("id: 1\nevent: metadata\ndata: {}\n\n");
        let mut response = reply(200, SSE, body);
        let location = "@localhost:1/stream".parse().expect("header");
        response.headers_mut().insert("location", location);
        response
    })
    .await;
    let payload = RunPayload::default();
    let stream = client(&server.url).stream_run("t", "decepticon", payload);
    let error = collect(stream).await.expect_err("another origin");
    assert_eq!(error.message, "Quantum API request changed origin");
    assert_eq!(server.requests().len(), 1);
}

async fn collect(mut stream: EventStream) -> Result<Vec<StreamPart>> {
    let mut parts = Vec::new();
    while let Some(part) = stream.next().await {
        parts.push(part?);
    }
    Ok(parts)
}

#[tokio::test]
async fn failures_carry_the_status_and_body() {
    let server = Server::start(|_| reply_json(404, &json!({ "detail": "missing" }))).await;
    let error = client(&server.url)
        .get_thread("x", AbortSignal::default())
        .await
        .expect_err("not found");
    assert_eq!(error.message, r#"HTTP 404: {"detail":"missing"}"#);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn an_unreachable_server_is_a_connection_error() {
    let error = client("http://127.0.0.1:1")
        .create_thread(json!({}))
        .await
        .expect_err("refused");
    assert_eq!(error.name, "ConnectionError");
    assert_eq!(
        error.message,
        "Unable to connect to LangGraph server. Please ensure the server is running and accessible. Original error: fetch failed"
    );
}

#[tokio::test]
async fn a_run_stream_must_be_an_event_stream() {
    let server =
        Server::start(|_| reply(200, "text/html; charset=utf-8", Body::from("<html>"))).await;
    let stream = client(&server.url).stream_run("t", "decepticon", RunPayload::default());
    let error = collect(stream).await.expect_err("wrong type");
    assert_eq!(
        error.message,
        "Expected response header Content-Type to contain 'text/event-stream', got 'text/html'"
    );
}

#[derive(Default)]
struct Calls {
    reconnecting: Cell<u32>,
    recovered: Cell<u32>,
    cursors: RefCell<Vec<String>>,
}

fn options(
    calls: &Rc<Calls>,
    can: bool,
    stream: impl Fn(String) -> EventStream + 'static,
) -> RecoverOptions {
    let (reconnecting, recovered, cursors) = (calls.clone(), calls.clone(), calls.clone());
    RecoverOptions {
        can_reconnect: Box::new(move || can),
        reconnect: Box::new(move |cursor| {
            cursors.cursors.borrow_mut().push(cursor.clone());
            stream(cursor)
        }),
        on_reconnect: Box::new(move || {
            reconnecting
                .reconnecting
                .set(reconnecting.reconnecting.get() + 1)
        }),
        on_recovered: Box::new(move || recovered.recovered.set(recovered.recovered.get() + 1)),
    }
}

fn part(id: Option<&str>, data: Value) -> StreamPart {
    StreamPart {
        id: id.map(Into::into),
        event: "values".into(),
        data,
    }
}

fn stream(items: Vec<Result<StreamPart>>) -> EventStream {
    futures::stream::iter(items).boxed_local()
}

#[tokio::test]
async fn reattaches_to_the_same_live_run_once_with_its_exact_cursor() -> Result<()> {
    let server = Server::start(|request| {
        let body = if request.method == "POST" {
            "id: first\nevent: metadata\ndata: {\"run_id\":\"r\"}\n\n"
        } else {
            "id: second\nevent: values\ndata: {\"messages\":[{\"type\":\"ai\",\"content\":\"Recovered\"}]}\n\n"
        };
        reply(200, SSE, Body::from(body))
    })
    .await;
    let client = client(&server.url);
    let calls = Rc::new(Calls::default());
    let initial = client.stream_run("t", "decepticon", RunPayload::default());
    let reconnect = move |last_event_id| {
        client.join_stream(
            "t",
            "r",
            JoinOptions {
                last_event_id,
                ..JoinOptions::default()
            },
        )
    };
    let events = collect(recover_stream(initial, options(&calls, true, reconnect))).await?;
    let ids: Vec<_> = events
        .iter()
        .filter_map(|event| event.id.as_deref())
        .collect();
    assert_eq!(ids, ["first", "second"]);
    let requests = server.requests();
    let seen: Vec<_> = requests
        .iter()
        .map(|request| {
            (
                request.method.as_str(),
                request.url.as_str(),
                request.header("last-event-id"),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("POST", "/threads/t/runs/stream", None),
            (
                "GET",
                "/threads/t/runs/r/stream?cancel_on_disconnect=0",
                Some("first")
            ),
        ]
    );
    assert_eq!((calls.reconnecting.get(), calls.recovered.get()), (1, 1));
    Ok(())
}

#[tokio::test]
async fn preserves_an_interrupted_stream_failure() {
    for (scenario, id, can) in [
        ("canceled", Some("before"), false),
        ("missing cursor", None, true),
    ] {
        let interrupted = Error::type_error("synthetic stream interruption");
        let initial = stream(vec![
            Ok(part(id, json!({ "saved": true }))),
            Err(interrupted.clone()),
        ]);
        let calls = Rc::new(Calls::default());
        let mut events = recover_stream(initial, options(&calls, can, |_| stream(Vec::new())));
        assert_eq!(
            events.next().await,
            Some(Ok(part(id, json!({ "saved": true })))),
            "{scenario}"
        );
        assert_eq!(events.next().await, Some(Err(interrupted)), "{scenario}");
        assert_eq!(events.next().await, None, "{scenario}");
        assert_eq!(
            (calls.reconnecting.get(), calls.cursors.borrow().len()),
            (0, 0),
            "{scenario}"
        );
    }
}

#[tokio::test]
async fn recovers_an_interrupted_stream_once_from_its_last_cursor() -> Result<()> {
    let failure = Err(Error::type_error("synthetic stream interruption"));
    let initial = stream(vec![
        Ok(part(Some("before"), json!({ "saved": true }))),
        failure,
    ]);
    let calls = Rc::new(Calls::default());
    let after = |_| {
        stream(
            ["after", "last"]
                .map(|id| Ok(part(Some(id), json!({ "recovered": true }))))
                .into(),
        )
    };
    let events = collect(recover_stream(initial, options(&calls, true, after))).await?;
    let ids: Vec<_> = events
        .iter()
        .filter_map(|event| event.id.as_deref())
        .collect();
    assert_eq!(ids, ["before", "after", "last"]);
    assert_eq!(*calls.cursors.borrow(), ["before"]);
    assert_eq!((calls.reconnecting.get(), calls.recovered.get()), (1, 1));
    Ok(())
}

#[tokio::test]
async fn never_reattaches_when_finished_or_without_a_cursor() -> Result<()> {
    for (scenario, id, can) in [
        ("completed", Some("1"), false),
        ("paused", Some("1"), false),
        ("no cursor", None, true),
    ] {
        let calls = Rc::new(Calls::default());
        let initial = stream(vec![Ok(part(id, json!({})))]);
        collect(recover_stream(
            initial,
            options(&calls, can, |_| stream(Vec::new())),
        ))
        .await?;
        assert!(calls.cursors.borrow().is_empty(), "{scenario}");
    }
    Ok(())
}

#[tokio::test]
async fn other_errors_are_not_recovered() {
    let calls = Rc::new(Calls::default());
    let initial = stream(vec![
        Ok(part(Some("1"), json!({}))),
        Err(Error::new("HTTP 500: broken")),
    ]);
    let result = collect(recover_stream(
        initial,
        options(&calls, true, |_| stream(Vec::new())),
    ))
    .await;
    assert_eq!(result, Err(Error::new("HTTP 500: broken")));
    assert!(calls.cursors.borrow().is_empty());
}

/// The SDK reconnects through the `location` header after any read failure.
#[tokio::test]
async fn an_undecodable_event_reconnects_from_the_last_id() -> Result<()> {
    let server = Server::start(|request| {
        if request.method == "GET" {
            return reply(200, SSE, Body::from("id: 3\nevent: end\n\n"));
        }
        let mut response = reply(
            200,
            SSE,
            Body::from("id: 1\nevent: a\n\nid: 2\nevent: b\ndata: nope\n\n"),
        );
        response
            .headers_mut()
            .insert("location", "/again".parse().expect("header"));
        response
    })
    .await;
    let events = collect(client(&server.url).stream_run("t", "a", RunPayload::default())).await?;
    let names: Vec<_> = events.iter().map(|event| event.event.as_str()).collect();
    assert_eq!(names, ["a", "end"]);
    let retry = &server.requests()[1];
    assert_eq!(
        (retry.url.as_str(), retry.header("last-event-id")),
        ("/again", Some("1"))
    );
    Ok(())
}
