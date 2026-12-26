use serde_json::{Value, json};

use super::*;
use crate::python_tool::parity;

#[test]
fn offline_web_tools_match_recorded_python_calls() {
    parity::assert_matches(
        include_str!("../../../fixtures/parity/web.json"),
        &offline_tools(),
        call,
    );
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
        let actual = match call(tool, None, case["args"].as_object().unwrap()) {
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
