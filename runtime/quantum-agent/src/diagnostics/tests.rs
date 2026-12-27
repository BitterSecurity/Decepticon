//! Replays the reports recorded from Python.

use std::collections::HashMap;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::{ReadScope, run_with};
use crate::cli::Console;
use crate::loopback::{Reply, closed_address, serve};
use crate::python_tool::parity::read_fixture;
use crate::research::kg_compat::ConnectConfig;

const RECORDED: &str = include_str!("../../fixtures/parity-units/diagnostics.json");
const HOST: &str = "127.0.0.1";

type Scope = BoxFuture<'static, Result<(i64, f64), String>>;

fn no_graph(_: ConnectConfig, _: String) -> Scope {
    Box::pin(async { Err("nothing was recorded".into()) })
}

fn graph_is_down(_: ConnectConfig, _: String) -> Scope {
    Box::pin(async { Err("Couldn't connect".into()) })
}

/// The recorded numbers of the graph: nodes and last change.
fn graph_of<const NODES: i64, const TENTHS: i64>(_: ConnectConfig, _: String) -> Scope {
    Box::pin(async { Ok((NODES, TENTHS as f64 / 10.0)) })
}

fn reader(graph: &Value) -> ReadScope {
    match graph.to_string().as_str() {
        "null" => no_graph,
        "[3,42.9]" => graph_of::<3, 429>,
        "[3,42]" => graph_of::<3, 420>,
        "[0,0]" => graph_of::<0, 0>,
        "[1,1]" => graph_of::<1, 10>,
        "\"Couldn't connect\"" => graph_is_down,
        other => panic!("no reader for {other}"),
    }
}

fn recorded_reply(reply: &Value) -> Option<Reply> {
    let headers = reply.get(2)?.as_object()?.iter();
    Some(Reply {
        status: u16::try_from(reply[0].as_u64()?).ok()?,
        reason: reply[1].as_str()?.into(),
        headers: headers
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().into()))
            .collect(),
        body: reply[3].as_str()?.into(),
        ..Reply::default()
    })
}

/// The output as the fixture has it.
fn shown_output(out: &str, matrices: &[Value]) -> Value {
    if !out.starts_with('{') {
        return out.into();
    }
    let mut report: Value = serde_json::from_str(out).unwrap();
    assert_eq!(out, format!("{}\n", crate::python_json::pretty(&report)));
    for role in report["slot_matrix"].as_object_mut().unwrap().values_mut() {
        let slots = role["resolved"].as_array_mut().unwrap();
        slots.sort_by_key(|slot| slot.as_str().unwrap().to_owned());
    }
    let found = matrices
        .iter()
        .position(|matrix| *matrix == report["slot_matrix"]);
    report["slot_matrix"] = found.map_or(report["slot_matrix"].clone(), Value::from);
    report
}

async fn replay(case: &Value, recorded: &Value) -> Value {
    let mut replies = recorded["healthy"].clone();
    for (path, reply) in case["replies"].as_object().unwrap() {
        replies[path] = reply.clone();
    }
    let (server, log) = serve(HOST, move |seen| recorded_reply(&replies[&seen.path])).await;
    let (server, closed) = (
        format!("http://{server}"),
        closed_address(HOST).await.to_string(),
    );
    let env = case["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| {
            let value = value.as_str().unwrap().replace("<server>", &server);
            (name.clone(), value.replace("<closed>", &closed))
        });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env: env.collect::<HashMap<_, _>>(),
    };
    let args = case["args"].as_array().unwrap().iter();
    let args: Vec<_> = args.map(|arg| arg.as_str().unwrap().to_owned()).collect();
    let code = run_with(&args, &mut console, reader(&case["graph"])).await;
    let out = String::from_utf8(out).unwrap();
    let out = out
        .replace(&server, "<server>")
        .replace(&closed, "<closed>");
    let requests: Vec<_> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    json!({
        "code": code.unwrap(),
        "out": shown_output(&out, recorded["matrices"].as_array().unwrap()),
        "err": String::from_utf8(err).unwrap(),
        "requests": requests,
    })
}

#[tokio::test]
async fn reports_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    let cases = recorded["cases"].as_array().unwrap();
    assert!(cases.len() > 45);
    for case in cases {
        let actual = replay(case, &recorded).await;
        for name in ["code", "out", "err", "requests"] {
            // As text, because the order of the fields counts.
            let (actual, expected) = (actual[name].to_string(), case[name].to_string());
            assert_eq!(actual, expected, "{name} of {}", case["name"]);
        }
    }
}

/// Python assumes every provider when none is configured. This runtime refuses.
#[test]
fn no_credentials_means_no_models() {
    let report = super::fallback_status(&super::Env::new());
    let detail = report["detail"].as_str().unwrap();
    assert_eq!(report["ok"], false);
    assert!(
        detail.starts_with("model router unavailable: no configured model for role"),
        "{detail}"
    );
}
