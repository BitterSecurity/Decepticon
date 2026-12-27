use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::prelude::{GenericFakeChatModel, ToolCall, ToolRef, tool_fn};

use super::*;
use crate::python_tool::parity::read_fixture;

fn fixture() -> Value {
    read_fixture(include_str!(
        "../../fixtures/parity-units/runtime_recording.json"
    ))
}

fn cases<'a>(fixture: &'a Value, name: &str) -> &'a [Value] {
    let cases = fixture[name].as_array().unwrap();
    assert!(!cases.is_empty(), "{name}");
    cases
}

#[test]
fn hashes_match_recorded_python_results() {
    for case in cases(&fixture(), "values") {
        assert_eq!(canonicalize(&case["value"]), case["canonical"]);
        assert_eq!(
            hash_request(&case["value"]),
            case["hash"],
            "{}",
            case["value"]
        );
    }
}

#[test]
fn serialized_calls_match_recorded_python_results() {
    let fixture = fixture();
    let history = &fixture["history"];
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(serialize_messages(messages), history["serialized"]);
    assert_eq!(serialize_messages(&[]), json!([]));
    for case in cases(&fixture, "ai_responses") {
        assert_eq!(serialize_ai_response(&case["message"]), case["serialized"]);
    }
    for case in cases(&fixture, "tool_responses") {
        assert_eq!(
            serialize_tool_response(&case["message"]),
            case["serialized"]
        );
    }
    for case in cases(&fixture, "tool_requests") {
        assert_eq!(
            tool_request(case["tool"].as_str(), &case["args"]),
            case["serialized"]
        );
    }
}

#[test]
fn a_model_request_without_a_system_message_has_an_empty_one() {
    let tools = ["bash".to_owned()];
    assert_eq!(
        model_request("deepseek-reasoner", None, &[], &tools),
        json!({"model": "deepseek-reasoner", "system": "", "messages": [], "tools": ["bash"]})
    );
}

#[test]
fn replay_files_match_recorded_python_results() {
    for case in cases(&fixture(), "replay_files") {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("in.jsonl");
        let text = case["text"].as_str().unwrap();
        fs::write(&path, text).unwrap();
        match open_replay(path.to_str().unwrap()) {
            Ok(replay) => {
                let stats = replay.stats();
                let found = json!({
                    "stats": {"model_calls": stats.model_calls, "tool_calls": stats.tool_calls},
                    "model": replay.lookup_model("H1"),
                    "tool": replay.lookup_tool("H2"),
                });
                assert_eq!(found, case["result"], "{text}");
            }
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, case["raises"], "{text}");
                assert_eq!(message, case["message"], "{text}");
            }
            Err(other) => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_missing_replay_file_is_an_error() {
    let error = open_replay("/nowhere/./missing.jsonl").unwrap_err();
    let Fail::Py(kind, message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(kind, "FileNotFoundError");
    assert_eq!(message, "replay file not found: /nowhere/missing.jsonl");
}

#[test]
fn replayed_messages_match_recorded_python_results() {
    let without_defaults = |message: Value, expected: &Value| {
        for (key, expected) in expected.as_object().unwrap() {
            let found = message.get(key).cloned();
            let default = match key.as_str() {
                "tool_calls" => json!([]),
                _ => Value::Null,
            };
            assert_eq!(found.unwrap_or(default), *expected, "{key}");
        }
    };
    for case in cases(&fixture(), "replies") {
        without_defaults(model_response(&case["entry"]), &case["model"]);
        without_defaults(tool_response(&case["entry"]), &case["tool"]);
    }
}

#[test]
fn a_written_record_matches_the_python_file() {
    let fixture = fixture();
    let written = &fixture["written"];
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("new/dir/out.jsonl");
    for _ in 0..2 {
        let sink = open_record(path.to_str().unwrap()).unwrap();
        for entry in written["entries"].as_array().unwrap() {
            sink.write(entry.clone()).unwrap();
        }
        sink.close();
        assert!(sink.write(json!({})).is_err());
    }
    assert_eq!(fs::read_to_string(path).unwrap(), written["text"]);
}

#[test]
fn mismatch_texts_match_python() {
    for case in cases(&fixture(), "mismatches") {
        let count = case[2].as_u64().unwrap() as usize;
        let error = replay_mismatch(case[0].as_str().unwrap(), case[1].as_str().unwrap(), count);
        let Fail::Py(kind, message) = error else {
            panic!("{error:?}");
        };
        assert_eq!(kind, "ReplayMismatchError");
        assert_eq!(message, case[3]);
    }
}

fn lookup() -> ToolRef {
    let schema = json!({
        "type": "object",
        "properties": {"host": {"type": "string"}, "depth": {"type": "integer", "default": 1}},
        "required": ["host"],
    });
    tool_fn("lookup", "Look a host up.", schema, |args, _| async move {
        let depth = args.get("depth").and_then(Value::as_i64).unwrap_or(1);
        let host = args["host"].as_str().unwrap();
        Ok::<_, Fail>(json!(format!("{host} is up ✓ ({depth})")))
    })
    .into_ref()
}

fn answers() -> [Value; 2] {
    let calls = [
        ToolCall::new("lookup", json!({"host": "10.0.0.1"}), "call-1"),
        ToolCall::new("lookup", json!({"host": "10.0.0.2", "depth": 2}), "call-2"),
    ];
    [
        messages::ai("", None, &calls),
        messages::ai("Both are up.", None, &[]),
    ]
}

/// The type and content of every message of a run.
async fn run_agent(middleware: Arc<dyn Middleware>, answers: Vec<Value>) -> Result<Value, String> {
    let options = AgentOpts {
        system: Some(messages::system("Look hosts up.")),
        tools: vec![lookup()],
        middleware: vec![middleware],
        ..AgentOpts::default()
    };
    let agent =
        create_quantum_agent(Arc::new(GenericFakeChatModel::new(answers)), options).unwrap();
    let input = json!({"messages": [messages::human("Check both hosts", None)]});
    let output = Arc::new(agent)
        .invoke(input)
        .await
        .map_err(|error| format!("{error:?}"))?;
    Ok(output.value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| json!([message["type"], message["content"]]))
        .collect())
}

#[tokio::test]
async fn an_agent_run_is_recorded_as_in_python() {
    let recorded = fixture()["agent"].clone();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("rec.jsonl");
    let recorder = Arc::new(RecordingMiddleware::new(path.to_str()).unwrap());
    let found = run_agent(recorder.clone(), answers().to_vec()).await;
    recorder.close();
    assert_eq!(found.unwrap(), recorded["messages"]);

    let text = fs::read_to_string(path).unwrap();
    let mut lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let numbers: Vec<_> = lines.iter().map(|line| line["seq"].clone()).collect();
    assert_eq!(json!(numbers), json!([0, 1, 2, 3]));
    for line in &mut lines {
        line.as_object_mut().unwrap().remove("seq");
    }
    lines.sort_by_key(|line| (line["kind"].to_string(), line["req_hash"].to_string()));
    assert_eq!(json!(lines), recorded["lines"]);
}

#[tokio::test]
async fn an_agent_run_is_replayed_as_in_python() {
    let recorded = fixture()["agent"].clone();
    let root = tempfile::tempdir().unwrap();
    let replayer = |name: &str, strict: bool| {
        let path = root.path().join(name);
        fs::write(&path, recorded[name].as_str().unwrap()).unwrap();
        Arc::new(ReplayMiddleware::new(path.to_str(), strict).unwrap())
    };
    let replayed = run_agent(replayer("replay", true), vec![]).await;
    assert_eq!(replayed.unwrap(), recorded["replayed"]);
    let partial = run_agent(replayer("partial", false), answers().to_vec()).await;
    assert_eq!(partial.unwrap(), recorded["partly_replayed"]);

    let mismatch = run_agent(replayer("partial", true), answers().to_vec()).await;
    let error = mismatch.unwrap_err();
    let expected = recorded["mismatch"]["message"].as_str().unwrap();
    assert!(error.contains("ReplayMismatchError"), "{error}");
    assert!(error.contains(expected), "{error}");
}

#[tokio::test]
async fn an_unrecorded_tool_call_fails_a_strict_replay() {
    let recorded = fixture()["agent"].clone();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("models.jsonl");
    let models: Vec<_> = recorded["replay"]
        .as_str()
        .unwrap()
        .lines()
        .filter(|line| line.contains("\"kind\": \"model_call\""))
        .collect();
    fs::write(&path, models.join("\n")).unwrap();
    let replayer = Arc::new(ReplayMiddleware::new(path.to_str(), true).unwrap());
    let error = run_agent(replayer, vec![]).await.unwrap_err();
    assert!(error.contains("replay miss: kind=tool_call"), "{error}");
    assert!(error.contains("(0 hashes recorded)"), "{error}");
}

#[tokio::test]
async fn without_a_path_calls_pass_through() {
    let expected = fixture()["agent"]["messages"].clone();
    for middleware in [
        Arc::new(RecordingMiddleware { sink: None }) as Arc<dyn Middleware>,
        Arc::new(ReplayMiddleware {
            replay: None,
            strict: true,
        }),
    ] {
        assert!(middleware.tool_wrapper().is_none());
        let found = run_agent(middleware, answers().to_vec()).await;
        assert_eq!(found.unwrap(), expected);
    }
}
