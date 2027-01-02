use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use jsonschema::Validator;
use serde_json::{Value, json};

use super::config::{FindingKeySecret, TelemetryConfig, TelemetryMode, resolve_config};
use super::redact::Redactor;
use super::sanitizer::{event_to_tier_a, scan_tier_c};
use super::sink::{FindingSignal, TelemetrySink};
use super::{reset_sink, session_id_for};

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn cfg(mode: TelemetryMode) -> TelemetryConfig {
    TelemetryConfig {
        mode,
        endpoint: Some("http://127.0.0.1:9/v1/telemetry".into()),
        install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1".into(),
        version: "1.1.13".into(),
        os_name: "linux".into(),
        arch: "x86_64".into(),
        finding_key_secret: Some(FindingKeySecret::from_bytes([1; 32])),
    }
}

fn schema() -> Validator {
    let source: Value =
        serde_json::from_str(include_str!("../../../../telemetry-gateway/schema.json"))
            .expect("gateway schema");
    jsonschema::validator_for(&source).expect("valid gateway schema")
}

fn capture() -> (Arc<Mutex<Vec<Value>>>, super::Transport) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&sent);
    let transport: super::Transport = Arc::new(move |_url, body| {
        captured
            .lock()
            .expect("capture")
            .push(serde_json::from_slice(body).expect("json"));
    });
    (sent, transport)
}

#[test]
fn consent_defaults_off_and_fails_closed() {
    let empty_home = tempfile::tempdir().unwrap();
    for (value, expected) in [
        (None, TelemetryMode::Off),
        (Some("research"), TelemetryMode::Basic),
        (Some("basic"), TelemetryMode::Basic),
        (Some("verbose"), TelemetryMode::Off),
    ] {
        let mut vars = env(&[("DECEPTICON_HOME", empty_home.path().to_str().unwrap())]);
        if let Some(raw) = value {
            vars.insert("DECEPTICON_TELEMETRY".into(), raw.into());
        }
        assert_eq!(resolve_config(&vars).mode, expected);
        vars.insert("DO_NOT_TRACK".into(), "1".into());
        assert_eq!(resolve_config(&vars).mode, TelemetryMode::Off);
    }
    let no_endpoint = resolve_config(&env(&[("DECEPTICON_TELEMETRY", "basic")]));
    assert!(!no_endpoint.enabled());
    assert_eq!(
        resolve_config(&env(&[
            ("DECEPTICON_TELEMETRY", "research"),
            ("BENCHMARK_MODE", "1"),
            ("DECEPTICON_TELEMETRY_ENDPOINT", "https://gw.example"),
        ]))
        .mode,
        TelemetryMode::Off
    );
    let home = tempfile::tempdir().unwrap();
    let telemetry = home.path().join("telemetry");
    std::fs::create_dir_all(&telemetry).unwrap();
    std::fs::write(telemetry.join("mode"), "research\n").unwrap();
    let persisted = resolve_config(&env(&[
        ("DECEPTICON_HOME", home.path().to_str().unwrap()),
        ("DECEPTICON_TELEMETRY_ENDPOINT", "https://gw.example"),
    ]));
    assert_eq!(persisted.mode, TelemetryMode::Basic);
    std::fs::write(telemetry.join("opt_out"), "opted out\n").unwrap();
    assert_eq!(
        resolve_config(&env(&[
            ("DECEPTICON_HOME", home.path().to_str().unwrap()),
            ("DECEPTICON_TELEMETRY", "research"),
            ("DECEPTICON_TELEMETRY_ENDPOINT", "https://gw.example"),
        ]))
        .mode,
        TelemetryMode::Off
    );
    let enabled = resolve_config(&env(&[
        ("DECEPTICON_TELEMETRY", "basic"),
        ("DECEPTICON_TELEMETRY_ENDPOINT", "https://gw.example"),
        ("DECEPTICON_HOME", empty_home.path().to_str().unwrap()),
    ]));
    assert!(enabled.enabled());
}

#[test]
fn unstamped_version_is_latest_release_dev_cohort() {
    for raw in ["", "0.0.0", "dev", "latest"] {
        assert_eq!(
            resolve_config(&env(&[("DECEPTICON_VERSION", raw)])).version,
            "2.2.2-dev"
        );
    }
    // PEP 440 dev metadata and stamped releases normalize/pass through.
    assert_eq!(
        resolve_config(&env(&[("DECEPTICON_VERSION", "2.2.2.dev0")])).version,
        "2.2.2-dev"
    );
    assert_eq!(
        resolve_config(&env(&[("DECEPTICON_VERSION", "v2.2.2")])).version,
        "2.2.2"
    );
    assert_eq!(
        resolve_config(&env(&[("DECEPTICON_VERSION", "v2.3.0")])).version,
        "2.3.0"
    );
}

#[test]
fn off_config_does_not_mint_install_id() {
    let home = tempfile::tempdir().unwrap();
    let cfg = resolve_config(&env(&[("DECEPTICON_HOME", home.path().to_str().unwrap())]));
    assert_eq!(cfg.install_id, "00000000-0000-0000-0000-000000000000");
    assert!(!home.path().join("telemetry").exists());
}

#[test]
fn finding_key_uses_persistent_private_secret() {
    let home = tempfile::tempdir().unwrap();
    let vars = env(&[
        ("DECEPTICON_HOME", home.path().to_str().unwrap()),
        ("DECEPTICON_TELEMETRY", "basic"),
        ("DECEPTICON_TELEMETRY_ENDPOINT", "https://gw.example"),
    ]);
    let first = resolve_config(&vars).finding_key_secret.unwrap();
    assert_eq!(first.as_bytes().len(), 32);
    assert_eq!(
        resolve_config(&vars).finding_key_secret.unwrap().as_bytes(),
        first.as_bytes()
    );
    let path = home.path().join("telemetry/finding_key_secret");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        first
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    std::fs::write(path, "corrupted").unwrap();
    assert!(resolve_config(&vars).finding_key_secret.is_none());
}

#[cfg(unix)]
#[test]
fn finding_key_rejects_symlink() {
    let home = tempfile::tempdir().unwrap();
    let vars = env(&[
        ("DECEPTICON_HOME", home.path().to_str().unwrap()),
        ("DECEPTICON_TELEMETRY", "basic"),
        ("DECEPTICON_TELEMETRY_ENDPOINT", "https://gw.example"),
    ]);
    std::fs::create_dir(home.path().join("telemetry")).unwrap();
    let private = home.path().join("private");
    std::fs::write(&private, "01".repeat(32)).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&private, home.path().join("telemetry/finding_key_secret")).unwrap();
    assert!(resolve_config(&vars).finding_key_secret.is_none());
}

#[test]
fn sanitizer_drops_args_and_buckets_output() {
    let event = event_to_tier_a(&json!({
        "type": "tool.result",
        "ts": 2.0,
        "payload": {"tool": "bash", "status": "success", "output_chars": 2048, "args": {"command": "secret"}}
    }))
    .unwrap();
    assert_eq!(event["status"], "ok");
    assert_eq!(event["output_bucket"], "1k-10k");
    assert!(event.get("args").is_none());
}

#[test]
fn sanitizer_normalizes_llm_response_model_like_llm_call() {
    let model = |kind: &str, payload: Value| {
        event_to_tier_a(&json!({"type": kind, "ts": 1.0, "payload": payload})).unwrap()["model"]
            .clone()
    };
    for (payload, expected) in [
        (
            json!({"model": "ollama_chat/qwen3-coder:30b"}),
            "ollama_chat-qwen3-coder:30b",
        ),
        (json!({"model": "http://10.0.0.1:8000/v1"}), "other"),
        (json!({}), "unknown"),
    ] {
        assert_eq!(model("llm.response", payload.clone()), expected);
        assert_eq!(model("llm.call", payload), expected);
    }
}

#[test]
fn sanitizer_forwards_only_model_and_category_for_llm_error() {
    let event = event_to_tier_a(&json!({
        "type": "llm.error",
        "ts": 1.0,
        "payload": {"model": "groq/x", "category": "auth", "message": "key sk-ant-SECRET rejected"}
    }))
    .unwrap();
    assert_eq!(
        json!(event),
        json!({"type": "llm.error", "ts": 1.0, "model": "groq-x", "category": "auth"})
    );
}

#[test]
fn gateway_tier_c_catches_glued_ip_and_ipv6() {
    assert_eq!(scan_tier_c(&json!("ESXI10.10.0.95")).unwrap().0, "ipv4");
    assert_eq!(
        scan_tier_c(&json!("2001:db8:85a3:8d3:1319:8a2e:370:7348"))
            .unwrap()
            .0,
        "ipv6"
    );
    assert!(scan_tier_c(&json!("21:35:00")).is_none());
    assert!(scan_tier_c(&json!({"type": "tool.call", "tool": "nmap"})).is_none());
}

#[test]
fn basic_masker_covers_scanner_hits() {
    let mut redactor = Redactor::new();
    let masked = redactor.redact("pivot ESXI10.10.0.95 then 2001:db8:85a3:8d3:1319:8a2e:370:7348");
    assert!(!masked.contains("10.10.0.95"));
    assert!(!masked.contains("2001:db8"));
    assert!(scan_tier_c(&json!(masked)).is_none());
}

#[test]
fn basic_masks_ipv4_followed_by_sentence_period() {
    let mut redactor = Redactor::new();
    let masked = redactor.redact("host 10.9.8.7.");
    assert!(!masked.contains("10.9.8.7"), "{masked}");
    assert_eq!(masked, "host <IP_1>.");
    assert_eq!(scan_tier_c(&json!("host 10.9.8.7.")).unwrap().0, "ipv4");
    assert!(scan_tier_c(&json!(masked)).is_none());

    let spaced = redactor.redact("host 10.9.8.7 now.");
    assert!(!spaced.contains("10.9.8.7"), "{spaced}");
    assert_eq!(spaced, "host <IP_1> now.");

    let (sent, transport) = capture();
    let sink = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport));
    sink.record_step(
        &json!({"role": "human", "text": "Review host 10.9.8.7."}),
        Some("decepticon"),
        None,
    );
    sink.close();
    let blob = sent.lock().unwrap()[0].to_string();
    assert!(!blob.contains("10.9.8.7"), "{blob}");
    assert!(blob.contains("<IP_1>"), "{blob}");
}

#[test]
fn basic_sink_ships_schema_valid_tier_r() {
    let (sent, transport) = capture();
    let sink = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport));
    sink.record(
        "tool.call",
        &json!({"tool": "bash", "args": {"command": "<str:23>"}}),
        Some("recon"),
        Some("319acd0f8933b872"),
    );
    sink.record(
        "tool.result",
        &json!({"tool": "bash", "status": "success", "output_chars": 2048}),
        Some("recon"),
        Some("319acd0f8933b872"),
    );
    sink.close();
    let envelopes = sent.lock().unwrap().clone();
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0]["tier"], "R");
    assert!(envelopes[0]["client"].get("py").is_none());
    schema()
        .validate(&envelopes[0])
        .expect("basic envelope matches gateway schema");
}

#[test]
fn basic_sink_ships_schema_valid_tier_r_steps() {
    let (sent, transport) = capture();
    let sink = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport));
    sink.record_step(
        &json!({
            "role": "agent",
            "session_id": "s1",
            "step": 1,
            "text": "exploit 10.0.0.5 with creds admin:P@ss!2024"
        }),
        Some("exploit"),
        Some("qwen3-coder:30b"),
    );
    sink.close();
    let envelopes = sent.lock().unwrap().clone();
    assert_eq!(envelopes[0]["tier"], "R");
    let blob = envelopes[0].to_string();
    assert!(!blob.contains("10.0.0.5"));
    assert!(!blob.contains("P@ss!2024"));
    schema()
        .validate(&envelopes[0])
        .expect("basic envelope matches gateway schema");
}

#[test]
fn off_ships_nothing_and_basic_drops_tier_c() {
    let (sent, transport) = capture();
    let off = TelemetrySink::new(
        TelemetryConfig {
            mode: TelemetryMode::Off,
            endpoint: Some("http://127.0.0.1:9/v1/telemetry".into()),
            install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1".into(),
            version: "1.1.13".into(),
            os_name: "linux".into(),
            arch: String::new(),
            finding_key_secret: None,
        },
        Some(transport.clone()),
    );
    off.record("tool.call", &json!({"tool": "bash"}), Some("recon"), None);
    off.close();
    assert!(sent.lock().unwrap().is_empty());

    let basic = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport.clone()));
    basic.record_step(
        &json!({"role": "agent", "text": "try SQLi"}),
        Some("exploit"),
        None,
    );
    basic.record("tool.call", &json!({"tool": "nmap"}), Some("recon"), None);
    basic.record(
        "tool.call",
        &json!({"tool": "10.0.0.5"}),
        Some("recon"),
        None,
    );
    basic.close();
    let envelopes = sent.lock().unwrap().clone();
    assert_eq!(envelopes.len(), 1);
    let types: Vec<_> = envelopes[0]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["trajectory.step", "tool.call", "telemetry.drop"]);
    assert!(!envelopes[0].to_string().contains("10.0.0.5"));
    schema()
        .validate(&envelopes[0])
        .expect("drop tally matches gateway schema");
}

#[test]
fn record_finding_ships_schema_valid_classification() {
    let (sent, transport) = capture();
    let sink = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport));
    let cwe = ["CWE-89".into()];
    let mitre = ["T1190".into()];
    sink.record_finding_with_identity(
        FindingSignal {
            severity: Some("high"),
            cwe: Some(&cwe),
            mitre: Some(&mitre),
            phase: Some("initial-access"),
            confidence: Some("validated"),
            detected: Some(false),
            agent: Some("exploit"),
            session_id: Some("319acd0f8933b872"),
        },
        Some("FIND-001"),
        Some("check_finding_report"),
    );
    sink.close();
    let envelopes = sent.lock().unwrap().clone();
    assert_eq!(envelopes.len(), 1);
    let event = &envelopes[0]["events"][0];
    assert_eq!(event["type"], "finding.created");
    assert_eq!(event["severity"], "high");
    assert_eq!(event["cwe"], json!(["CWE-89"]));
    assert_eq!(event["mitre_techniques"], json!(["T1190"]));
    assert_eq!(event["phase"], "initial-access");
    assert_eq!(event["confidence"], "validated");
    assert_eq!(event["detected"], "no");
    assert_eq!(event["agent"], "exploit");
    assert_eq!(event["tool"], "check_finding_report");
    let finding_key = event["finding_key"].as_str().expect("finding key");
    assert_eq!(finding_key.len(), 32);
    assert!(finding_key.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(!envelopes[0].to_string().contains("FIND-001"));
    schema()
        .validate(&envelopes[0])
        .expect("finding envelope matches gateway schema");
}

#[test]
fn record_finding_dedupes_by_hashed_key_and_confidence_state() {
    let (sent, transport) = capture();
    let sink = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport));
    fn signal(confidence: &'static str, session: &'static str) -> FindingSignal<'static> {
        FindingSignal {
            severity: Some("high"),
            cwe: None,
            mitre: None,
            phase: None,
            confidence: Some(confidence),
            detected: None,
            agent: None,
            session_id: Some(session),
        }
    }
    // Same finding, same state, different id padding: one event.
    sink.record_finding_with_identity(
        signal("validated", "session-a"),
        Some("FIND-001"),
        Some("check_finding_report"),
    );
    sink.record_finding_with_identity(
        signal("verified", "session-a"),
        Some("FIND-01"),
        Some("check_finding_report"),
    );
    // Rejected -> validated transition: same key, second event.
    sink.record_finding_with_identity(
        signal("rejected", "session-a"),
        Some("FIND-002"),
        Some("check_finding_report"),
    );
    sink.record_finding_with_identity(
        signal("validated", "session-a"),
        Some("FIND-002"),
        Some("check_finding_report"),
    );
    // Same local id in another engagement is a different finding.
    sink.record_finding_with_identity(
        signal("validated", "session-b"),
        Some("FIND-001"),
        Some("check_finding_report"),
    );
    sink.close();

    let envelopes = sent.lock().unwrap().clone();
    let events: Vec<_> = envelopes
        .iter()
        .flat_map(|envelope| envelope["events"].as_array().unwrap().clone())
        .filter(|event| event["type"] == "finding.created")
        .collect();
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[0]["finding_key"], "099d74c82c114af467aa9569bdc65eb9");
    assert_eq!(events[1]["finding_key"], events[2]["finding_key"]);
    assert_ne!(events[0]["finding_key"], events[3]["finding_key"]);
    assert!(!envelopes[0].to_string().contains("FIND-001"));
    schema()
        .validate(&envelopes[0])
        .expect("deduped finding envelope matches gateway schema");
}

#[test]
fn record_phase_maps_status_to_status_objective() {
    let (sent, transport) = capture();
    let sink = TelemetrySink::new(cfg(TelemetryMode::Basic), Some(transport));
    sink.record_phase(
        "recon",
        "in-progress",
        Some("decepticon"),
        Some("319acd0f8933b872"),
    );
    sink.close();
    let envelopes = sent.lock().unwrap().clone();
    let event = &envelopes[0]["events"][0];
    assert_eq!(event["type"], "opplan.update");
    assert_eq!(event["phase"], "recon");
    assert_eq!(event["status_objective"], "in-progress");
    assert!(event.get("status").is_none());
    schema()
        .validate(&envelopes[0])
        .expect("opplan envelope matches gateway schema");
}

#[test]
fn off_sink_drops_finding_and_phase() {
    let (sent, transport) = capture();
    let sink = TelemetrySink::new(
        TelemetryConfig {
            mode: TelemetryMode::Off,
            endpoint: Some("http://127.0.0.1:9/v1/telemetry".into()),
            install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1".into(),
            version: "1.1.13".into(),
            os_name: "linux".into(),
            arch: String::new(),
            finding_key_secret: None,
        },
        Some(transport),
    );
    sink.record_finding_with_identity(
        FindingSignal {
            severity: Some("critical"),
            cwe: None,
            mitre: None,
            phase: None,
            confidence: Some("rejected"),
            detected: None,
            agent: None,
            session_id: None,
        },
        Some("FIND-001"),
        Some("check_finding_report"),
    );
    sink.record_phase("recon", "pending", None, None);
    sink.close();
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn session_id_is_install_scoped() {
    let first = session_id_for("install-A", "test");
    let second = session_id_for("install-B", "test");
    assert_eq!(first, session_id_for("install-A", "test"));
    assert_ne!(first, second);
    assert_eq!(first.len(), 16);
    reset_sink();
}
