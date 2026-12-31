use chrono::DateTime;
use serde_json::json;

use super::*;
use crate::engagement::scope::normalize_scope;
use crate::recorded::each_unit;
use crate::sandbox::roe::{PolicyOptions, compile_openshell_policy};

const UNITS: &str = include_str!("../../fixtures/parity-units/internals_roe.json");

/// Times that Python reads and this parser refuses, so the whole block counts
/// as malformed.
const STRICTER_TIMES: [&str; 7] = [
    "2026-01-02T03Z",
    "2026-01-02T03:04:05 +00:00",
    "20260102T030405Z",
    "2026-W01-5T03:04:05Z",
    "2026-01-02t03:04:05+00:00",
    "2026-01-02T03:04:05+0000",
    "2026-01-02T03:04:05.5+00:00:30",
];

fn shown(decision: Decision) -> Value {
    json!([
        decision.allow,
        decision.code,
        decision.detail,
        decision.risk,
        decision.matched
    ])
}

/// Rules from a document, or from text that need not be JSON.
fn rules(document: &Value) -> MachineEnforcement {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("roe.json");
    match document {
        Value::String(text) => std::fs::write(&path, text).unwrap(),
        document => std::fs::write(&path, document.to_string()).unwrap(),
    }
    RoeFile::read(&path).enforcement()
}

#[test]
fn target_decisions_match_recorded_python_calls() {
    each_unit(UNITS, "evaluate_target", |args, expected| {
        let rules = rules(&args[0]);
        let targets = args[1].as_array().unwrap().iter();
        let actual: Value = targets
            .map(|target| shown(rules.evaluate_target(target.as_str().unwrap())))
            .collect();
        assert_eq!(actual, *expected, "{} {}", args[0], args[1]);
        assert_eq!(
            rules.has_scope(),
            expected[0][1] != "ROE_CONFIG_MISSING",
            "{}",
            args[0]
        );
    });
}

#[test]
fn command_decisions_match_python_or_are_stricter() {
    let mut stricter = 0;
    each_unit(UNITS, "evaluate_command", |args, expected| {
        let decision = rules(&args[0]).evaluate_command(args[1].as_str().unwrap());
        if decision.detail.ends_with("cannot be evaluated; refusing") {
            assert!(!decision.allow);
            return;
        }
        assert_eq!(shown(decision), *expected, "{} {}", args[0], args[1]);
    });
    // Python skips a pattern that it cannot compile. Here it refuses.
    for pattern in ["(", "[a", "*a", "a{2", "(?P<a>x)(?P<a>y)", "a)"] {
        let block = json!({"machine_enforcement": {"forbidden_command_patterns": [pattern]}});
        let decision = rules(&block).evaluate_command("id");
        stricter += usize::from(!decision.allow);
        assert!(decision.allow || decision.code == "FORBIDDEN_COMMAND");
    }
    assert!(stricter >= 4, "{stricter}");
}

#[test]
fn time_decisions_match_recorded_python_calls() {
    each_unit(UNITS, "evaluate_time", |args, expected| {
        let rules = rules(&args[0]);
        let now = DateTime::parse_from_rfc3339(args[1].as_str().unwrap()).unwrap();
        let next = rules.windows.next_allowed_at(now.to_utc());
        let next = next.map(|time| isoformat(&time));
        let decision = rules.evaluate_time(now);
        let next = next.filter(|_| decision.code != "ROE_CONFIG_MISSING");
        let actual = json!([shown(decision), next]);
        assert_eq!(actual, *expected, "{} {}", args[0], args[1]);
    });
}

#[test]
fn malformed_blocks_match_recorded_python_errors() {
    each_unit(UNITS, "block_error", |args, expected| {
        let error = MachineEnforcement::from_block(args[0].as_object().unwrap()).err();
        assert_eq!(json!(error), *expected, "{}", args[0]);
    });
    each_unit(UNITS, "window_time", |args, expected| {
        let time = args[0].as_str().unwrap();
        let block = json!({"authorized_windows": [[time, "9999-01-01T00:00:00Z"]]});
        let windows = MachineEnforcement::from_block(block.as_object().unwrap());
        let start = windows
            .ok()
            .map(|rules| isoformat(&rules.windows.authorized[0].0));
        if STRICTER_TIMES.contains(&time) {
            assert!(expected.is_string() && start.is_none(), "{time}");
        } else {
            assert_eq!(json!(start), *expected, "{time}");
        }
    });
}

#[test]
fn empty_fractional_seconds_are_refused() {
    // Python 3.12 accepts this spelling, while Python 3.13 rejects it.
    // Keep the Rust safety contract without recording version-dependent Python output.
    let block = json!({"authorized_windows": [["2026-01-02T03:04:05.Z", "9999-01-01T00:00:00Z"]]});
    assert!(MachineEnforcement::from_block(block.as_object().unwrap()).is_err());
}

#[test]
fn patterns_match_recorded_python_calls() {
    each_unit(UNITS, "matches_domain_glob", |args, expected| {
        let [pattern, host] = [0, 1].map(|at| args[at].as_str().unwrap());
        let actual = matches_domain_glob(pattern, host);
        assert_eq!(json!(actual), *expected, "{pattern} {host}");
    });
    each_unit(UNITS, "wildcard_base_domain", |args, expected| {
        let actual = wildcard_base_domain(args[0].as_str().unwrap());
        assert_eq!(json!(actual), *expected, "{}", args[0]);
    });
}

/// The sandbox policy refuses at least every scope that Python's compiler does.
#[test]
fn sandbox_policy_refuses_what_python_refuses() {
    let options = PolicyOptions::from_values(&Default::default()).unwrap();
    each_unit(UNITS, "policy_refused", |args, expected| {
        let refused = !compile_openshell_policy(&args[0], &options)
            .errors
            .is_empty();
        if expected == &json!(true) {
            assert!(refused, "{}", args[0]);
        }
    });
}

/// Hosts that Rust asks for in ASCII, or reads as the HTTP client does.
const OTHER_TARGETS: [&str; 4] = [
    "bücher.example",
    "https://bücher.example/x",
    "http://2130706433/",
    "10.0.0.0/255.255.255.0",
];

#[test]
fn normalized_targets_match_python_except_for_known_forms() {
    each_unit(UNITS, "normalize_target", |args, expected| {
        let target = args[0].as_str().unwrap();
        let scope = normalize_scope(&[target.into()], &[]).map(|scope| scope.in_scope);
        let actual = json!(scope.unwrap_or_default());
        if OTHER_TARGETS.contains(&target) {
            assert_ne!(actual, *expected, "{target}");
        } else {
            assert_eq!(actual, *expected, "{target}");
        }
    });
}

#[test]
fn a_file_that_cannot_be_read_is_not_an_absent_one() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("roe.json");
    assert!(matches!(RoeFile::read(&path), RoeFile::Absent));
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(RoeFile::read(&path), RoeFile::Malformed));
    assert!(!RoeFile::read(&path).enforcement().has_scope());
}

/// Refusals written out here, so they hold without the recorded cases.
#[test]
fn excluded_targets_commands_and_windows_are_refused() {
    let rules = rules(&json!({"machine_enforcement": {
        "in_scope": ["10.0.0.0/8", "*.example.com"],
        "out_of_scope": ["10.1.0.0/255.255.0.0", "vault.example.com", "2001:db8::1"],
        "forbidden_command_patterns": ["mkfs"],
        "authorized_windows": [["2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z"]],
    }}));
    for target in [
        "10.1.2.3",
        "vault.example.com",
        "http://[2001:db8::1]/",
        "other.test",
    ] {
        assert!(!rules.evaluate_target(target).allow, "{target}");
    }
    assert!(rules.evaluate_target("10.2.0.1").allow);
    assert!(!rules.evaluate_command("mkfs /dev/sda").allow);
    let late = DateTime::parse_from_rfc3339("2026-01-03T00:00:00Z").unwrap();
    assert!(!rules.evaluate_time(late).allow);
}

#[test]
fn a_missing_or_malformed_block_refuses_every_target() {
    for document in [
        json!({}),
        json!("not json"),
        json!({"machine_enforcement": {"in_scope": 3}}),
    ] {
        let decision = rules(&document).evaluate_target("example.com");
        assert!(!decision.allow, "{document}");
        assert_eq!(decision.code, "ROE_CONFIG_MISSING", "{document}");
    }
}
