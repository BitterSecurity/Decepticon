//! The cases of `../test/schema.test.ts`.

use decepticon_telemetry_gateway::json;
use decepticon_telemetry_gateway::schema::Batch;
use decepticon_telemetry_gateway::tierc;
use serde_json::{Value, json};

fn valid() -> Value {
    json!({
        "schema_version": "1.0",
        "tier": "A",
        "install_id": "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
        "client": {"decepticon_version": "1.1.13", "os": "linux", "arch": "x86_64", "py": "3.13"},
        "events": [
            {"type": "tool.call", "ts": 1718880000, "tool": "nmap", "status": "ok", "duration_ms": 1200},
            {"type": "agent.turn", "ts": 1718880001, "agent": "recon", "mitre_techniques": ["T1046"]},
            {"type": "finding.created", "ts": 1718880002, "category": "sqli", "cwe": ["CWE-89"]},
            {"type": "llm.call", "ts": 1718880003, "model": "claude-opus-4-8", "msgs_bucket": "10-50"},
            {"type": "tool.result", "ts": 1718880004, "tool": "bash", "status": "ok", "output_bucket": "1k-10k"},
        ],
    })
}

fn read(batch: &Value) -> Option<Batch> {
    Batch::check(json::parse(&batch.to_string()).unwrap()).ok()
}

/// Whether the valid batch is still accepted with `value` under `name`.
fn accepts(name: &str, value: Value) -> bool {
    let mut batch = valid();
    batch[name] = value;
    read(&batch).is_some()
}

fn accepts_event(event: Value) -> bool {
    accepts("events", json!([event]))
}

fn accepts_model(model: &str) -> bool {
    accepts_event(json!({"type": "llm.call", "ts": 1, "model": model}))
}

#[test]
fn a_complete_batch_is_accepted() {
    assert!(read(&valid()).is_some());
}

#[test]
fn unknown_fields_are_refused() {
    assert!(!accepts("raw_prompt", json!("list shares on 10.0.0.5")));
    assert!(!accepts_event(
        json!({"type": "tool.call", "ts": 1, "command": "nmap -sV 10.0.0.5"})
    ));
}

#[test]
fn malformed_values_are_refused() {
    assert!(!accepts("install_id", json!("device-42")));
    assert!(!accepts("events", json!([])));
    for event in [
        json!({"type": "agent.turn", "ts": 1, "mitre_techniques": ["nmap-scan"]}),
        json!({"type": "tool.result", "ts": 1, "output_bucket": "huge"}),
        json!({"type": "hitl.decision", "ts": 1, "decision": "deny"}),
        json!({"type": "hitl.decision", "ts": 1}),
        json!({"type": "trajectory.step", "ts": 1, "text": "x".repeat(16001)}),
    ] {
        assert!(!accepts_event(event.clone()), "{event}");
    }
}

#[test]
fn findings_objectives_and_masked_steps_are_accepted() {
    assert!(accepts(
        "events",
        json!([
            {
                "type": "finding.created", "ts": 1, "agent": "exploit", "severity": "high",
                "confidence": "verified", "detected": "no", "phase": "initial-access",
                "cwe": ["CWE-89"], "mitre_techniques": ["T1190"],
            },
            {"type": "opplan.update", "ts": 2, "phase": "recon", "status_objective": "pending"},
        ])
    ));
    assert!(accepts_event(json!({
        "type": "trajectory.step", "ts": 1, "role": "agent", "step": 7, "agent": "exploit",
        "session_id": "s-abc",
        "text": "The login at <DOMAIN_1> on <HOST_1> looks injectable; try UNION-based SQLi.",
        "args_text": "sqlmap -u <URL_1> --batch",
    })));
}

#[test]
fn a_model_may_have_one_tag_or_version() {
    let longest = format!("openai_compat-{}", "m".repeat(114));
    for model in [
        "ollama_chat-qwen3-coder:30b",
        "vertex_ai-claude-sonnet-4-5@20250929",
        "other",
        "unknown",
        &longest,
    ] {
        assert!(accepts_model(model), "{model}");
    }
    let too_long = format!("{longest}m");
    for model in [
        &too_long,
        "http:--10.0.0.1:8000-v1",
        "a:b:c",
        "qwen:",
        "my local model",
    ] {
        assert!(!accepts_model(model), "{model}");
    }
    assert!(!accepts_event(
        json!({"type": "tool.call", "ts": 1, "tool": "nmap:7"})
    ));
}

#[test]
fn a_model_that_looks_like_an_address_is_found_by_the_scan() {
    let mut batch = valid();
    batch["events"] = json!([{"type": "llm.call", "ts": 1, "model": "qwen@alice.example.com"}]);
    let batch = read(&batch).unwrap();
    assert_eq!(tierc::scan(&batch.events).unwrap().class, "email");
}

#[test]
fn drop_tallies_carry_only_a_class_and_a_count() {
    let tally = json!({"type": "telemetry.drop", "ts": 1.0, "category": "email", "count": 1});
    let with = |fields: &[(&str, &str)]| {
        let mut tally = tally.clone();
        for (name, value) in fields {
            tally[*name] = json!(value);
        }
        accepts_event(tally)
    };
    assert!(with(&[]));
    assert!(with(&[("source", "event"), ("event_type", "tool.call")]));
    assert!(with(&[("source", "trajectory")]));
    assert!(!with(&[("value", "10.0.0.5")]));
    assert!(!with(&[("source", "https://example.com")]));
    assert!(!with(&[
        ("source", "event"),
        ("event_type", "ops@example.com")
    ]));
    assert!(!with(&[("event_type", "telemetry.drop")]));
}

#[test]
fn older_install_identifiers_are_accepted() {
    let id = "11111111-1111-1111-1111-111111111111";
    assert!(accepts("install_id", json!(id)));
    assert!(!accepts("install_id", json!("not-an-id")));
}

#[test]
fn text_limits_count_utf16_units() {
    let step = |text: usize, session: usize| {
        accepts_event(json!({
            "type": "trajectory.step", "ts": 1, "role": "agent",
            "text": "🙂".repeat(text), "session_id": "🙂".repeat(session),
        }))
    };
    assert!(step(8000, 32));
    assert!(!step(8001, 32));
    assert!(!step(8000, 33));
}

#[test]
fn counts_are_whole_and_not_negative() {
    let tokens = |tokens: &str| {
        let event = format!("{{\"type\": \"llm.call\", \"ts\": 1, \"tokens\": {tokens}}}");
        let mut batch = valid();
        batch["events"] = json!("EVENTS");
        let batch = batch
            .to_string()
            .replace("\"EVENTS\"", &format!("[{event}]"));
        Batch::check(json::parse(&batch).unwrap()).is_ok()
    };
    assert!(tokens("9007199254740992"));
    assert!(!tokens("1.5"));
    assert!(!tokens("-1"));
    assert!(!tokens("1e400"));
}
