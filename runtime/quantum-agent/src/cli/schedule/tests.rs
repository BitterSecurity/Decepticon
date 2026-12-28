//! Replays the commands recorded from Python, and runs them against the cron API
//! of the Quantum server that this repository carries.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use quantum_agent_api::registry::GraphRegistry;
use quantum_agent_api::{AppState, ServerConfig, api, crons};
use quantum_agent_harness::prelude::{
    CompileOpts, NodeCtx, NodeOut, Reducer, START, StateGraph, node_fn,
};
use serde_json::{Value, json};

use super::{retry_delay, run};
use crate::cli::Console;
use crate::loopback::{Reply, Seen, serve};
use crate::python_tool::parity::read_fixture;

const RECORDED: &str = include_str!("../../../fixtures/parity-units/cli_schedule.json");
const HEADERS: [&str; 5] = [
    "user-agent",
    "x-api-key",
    "content-type",
    "content-length",
    "accept",
];

async fn command(args: &[String], env: HashMap<String, String>) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env,
    };
    let code = run(args, &mut console).await.unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (code, text(out), text(err))
}

fn recorded_reply(reply: &Value) -> Option<Reply> {
    Some(Reply {
        status: u16::try_from(reply["status"].as_u64()?).ok()?,
        reason: reply["reason"].as_str()?.into(),
        body: reply["body"].as_str()?.into(),
        ..Reply::default()
    })
}

fn shown_request(seen: &Seen) -> Value {
    let headers = HEADERS.iter().filter_map(|name| {
        let value = seen.header(name)?;
        Some(((*name).to_owned(), Value::from(value)))
    });
    let headers: serde_json::Map<_, _> = headers.collect();
    json!({"method": seen.method, "path": seen.path, "headers": headers, "body": seen.body})
}

async fn replay(case: &Value) -> Value {
    let (replies, next) = (case["replies"].clone(), AtomicUsize::new(0));
    let (address, log) = serve("127.0.0.1", move |_| {
        recorded_reply(&replies[next.fetch_add(1, Ordering::Relaxed)])
    })
    .await;
    let url = format!("http://{address}");
    let mut env = HashMap::from([("DECEPTICON_API_URL".to_owned(), url.clone())]);
    for (name, value) in case["env"].as_object().unwrap() {
        env.insert(name.clone(), value.as_str().unwrap().into());
    }
    let args = case["args"].as_array().unwrap().iter();
    let args: Vec<_> = args
        .map(|arg| {
            let arg = arg.as_str().unwrap().replace("{url}", &url);
            arg.replace("{host}", &address.to_string())
        })
        .collect();
    let (code, out, mut err) = command(&args, env).await;
    if err.starts_with("JSONDecodeError: ") {
        err = "JSONDecodeError: <text>\n".into();
    }
    let requests: Vec<_> = log.lock().unwrap().iter().map(shown_request).collect();
    json!({"code": code, "out": out, "err": err, "requests": requests})
}

#[tokio::test]
async fn commands_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    let cases = recorded["cases"].as_array().unwrap();
    assert!(cases.len() > 60);
    for case in cases {
        let actual = replay(case).await;
        for name in ["code", "out", "err", "requests"] {
            assert_eq!(actual[name], case[name], "{name} of {}", case["name"]);
        }
    }
}

#[test]
fn retries_wait_longer_each_time() {
    let delays: Vec<_> = (0..5).map(|at| retry_delay(at).as_millis()).collect();
    assert_eq!(delays, [0, 500, 1000, 2000, 4000]);
}

/// The Quantum server with one graph, `recon`, whose runs answer at once.
async fn quantum_server() -> (quantum_agent_api::App, HashMap<String, String>) {
    let mut graph = StateGraph::new([("messages", Reducer::Last)]);
    let node = node_fn(|_, _: NodeCtx| async { Ok(NodeOut::Value(json!({}))) });
    graph.add_node("answer", node).unwrap();
    graph.add_edge(START, "answer").unwrap();
    let mut graphs = GraphRegistry::new();
    graphs.register(
        "recon",
        Arc::new(graph.compile(CompileOpts::default()).unwrap()),
    );
    let (app, custom) = AppState::build(ServerConfig::in_memory(graphs)).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = api::router(app.clone(), custom);
    tokio::spawn(async move { axum::serve(listener, router).await });
    (app, HashMap::from([("DECEPTICON_API_URL".to_owned(), url)]))
}

async fn quantum(line: &str, env: &HashMap<String, String>) -> Result<Value, String> {
    let args: Vec<_> = line.split('|').map(str::to_owned).collect();
    let (code, out, err) = command(&args, env.clone()).await;
    if code == 0 {
        Ok(serde_json::from_str(&out).unwrap())
    } else {
        Err(err)
    }
}

const CREATE: &str = "create|--assistant|recon|--prompt|weekly recon|--schedule|* * * * * *|\
                      --engagement|acme|--workspace|/workspace/acme";

#[tokio::test]
async fn the_quantum_server_accepts_every_call() {
    let (_, env) = quantum_server().await;
    let fresh = quantum(CREATE, &env).await.unwrap();
    assert_eq!(fresh["thread_id"], Value::Null);
    let line = format!("{CREATE}|--mode|campaign|--multitask|rollback");
    let campaign = quantum(&line, &env).await.unwrap();
    let thread = campaign["thread_id"].as_str().unwrap();
    let again = format!("{CREATE}|--mode|campaign|--thread|{thread}");
    let again = quantum(&again, &env).await.unwrap();
    assert_eq!(again["thread_id"], thread);

    let listed = quantum("list", &env).await.unwrap();
    let ids = |found: &Value| -> Vec<Value> {
        let crons = found.as_array().unwrap().iter();
        crons.map(|cron| cron["cron_id"].clone()).collect()
    };
    let mut expected = [&fresh, &campaign, &again].map(|made| made["cron_id"].clone());
    expected.reverse();
    assert_eq!(ids(&listed), expected);
    assert_eq!(listed[0]["mode"], "campaign");
    assert_eq!(listed[0]["engagement"], "acme");
    // The server gives the id of the assistant, not the name of the graph.
    assert_ne!(listed[0]["assistant_id"], "recon");

    let id = fresh["cron_id"].as_str().unwrap();
    quantum(&format!("delete|{id}"), &env).await.unwrap();
    assert_eq!(ids(&quantum("list", &env).await.unwrap()), expected[..2]);
}

#[tokio::test]
async fn the_quantum_server_refuses_other_ids_and_schedules() {
    let (_, env) = quantum_server().await;
    let cases = [
        ("delete|c-1".to_owned(), "UnprocessableEntityError"),
        (format!("delete|{}", uuid::Uuid::new_v4()), "NotFoundError"),
        (
            format!("{CREATE}|--mode|campaign|--thread|t-old"),
            "UnprocessableEntityError",
        ),
        (
            CREATE.replace("* * * * * *", "often"),
            "UnprocessableEntityError",
        ),
    ];
    for (line, kind) in cases {
        let error = quantum(&line, &env).await.unwrap_err();
        assert!(error.starts_with(kind), "{line}: {error}");
    }
}

#[tokio::test]
async fn the_quantum_server_runs_a_due_schedule() {
    let (app, env) = quantum_server().await;
    let line = format!("{CREATE}|--mode|campaign");
    let made = quantum(&line, &env).await.unwrap();
    let thread = made["thread_id"].as_str().unwrap();
    for _ in 0..50 {
        crons::tick(&app).await.unwrap();
        if !app.meta.run_list(thread).await.unwrap().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the schedule never ran");
}
