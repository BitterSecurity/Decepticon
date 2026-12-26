use serde_json::{Value, json};

use super::*;
use crate::python_tool::parity;
use crate::web::http::Session;

#[test]
fn offline_web_tools_match_recorded_python_calls() {
    parity::assert_matches(
        include_str!("../../../fixtures/parity/web.json"),
        &offline_tools(),
        call,
    );
}

/// The recorded `jwt_parse` replies cover every field of a parsed token.
fn describe_token(token: &str) -> Result<String, Fail> {
    let token = jwt_token::parse_token(token)?;
    Ok(pretty(&dict([
        ("header", Py::Dict(token.header)),
        ("claims", Py::Dict(token.claims)),
        ("findings", token.findings.into()),
        ("expired", token.expired.into()),
    ])))
}

/// The parsed comparison above ignores key order and number spelling; this one
/// compares the reply byte for byte, and the text of every exception.
#[test]
fn offline_web_tools_print_the_recorded_text() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../../fixtures/parity-units/web_text.json")).unwrap();
    let mut wrong = Vec::new();
    for case in cases {
        let tool = case["tool"].as_str().unwrap();
        let args = case["args"].as_object().unwrap();
        let reply = match tool {
            "jwt_parse" => describe_token(text_arg(args, "token", "")),
            _ => call(tool, None, args),
        };
        let actual = match reply {
            Ok(text) => json!({"text": text}),
            Err(Fail::Py(kind, message)) => json!({"raises": [kind, message]}),
            Err(other) => panic!("{other:?}"),
        };
        if ["text", "raises"]
            .iter()
            .any(|key| actual.get(key) != case.get(key))
        {
            wrong.push(format!(
                "{tool}: {}: {actual}\n    not {} {}",
                case["name"], case["text"], case["raises"]
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn http_tools_match_the_recorded_exchanges() {
    let fixture = include_str!("../../../fixtures/parity-units/web_http.json");
    crate::httpx::tests::replay(fixture, |case| async move {
        let session = match Session::with_env(case.env()) {
            Ok(session) => SharedSession::with(session),
            Err(failure) => {
                let reply = Ok(error(error_line(&failure)));
                return vec![case.reply(reply)];
            }
        };
        let mut replies = Vec::new();
        for (tool, args) in case.steps() {
            replies.push(case.reply(match tool.as_str() {
                "http_request" => http_request(&session, &args).await,
                _ => http_history(&session, &args),
            }));
        }
        replies
    })
    .await;
}

#[test]
fn http_tool_specs_match_python() {
    let recorded: Value =
        serde_json::from_str(include_str!("../../../fixtures/parity-units/web_http.json")).unwrap();
    let names = ["http_request", "http_history"];
    let http: Vec<_> = tools()
        .into_iter()
        .filter(|tool| names.contains(&tool.name()))
        .collect();
    assert_eq!(http.len(), 2);
    parity::assert_specs_match(&recorded, &http);
}

#[tokio::test]
async fn graph_call_returns_the_forged_token() {
    let reply = parity::invoke_in_graph(
        tools(),
        "jwt_forge",
        json!({"claims_json": "{\"sub\": \"admin\"}"}),
        None,
    )
    .await;
    assert!(
        reply.contains("\"token\": \"eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJzdWIiOiJhZG1pbiJ9.\""),
        "{reply}"
    );
}
