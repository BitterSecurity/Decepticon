use std::fs;

use decepticon_sandbox_web::fetch_envelope::{INLINE_CONTENT_LIMIT, fetch_envelope};
use decepticon_sandbox_web::reporting::FetchResult;

fn result(ok: bool, content: String) -> FetchResult {
    FetchResult {
        ok,
        content,
        final_url: "https://example.com/page".to_owned(),
        verdict: if ok { "weak_ok" } else { "blocked" }.to_owned(),
        profile_used: None,
        trace: Vec::new(),
        summary: "source summary".to_owned(),
        planned_attempts: 0,
        executed_attempts: 0,
        grid_exhausted: false,
        stop_reason: if ok { "success" } else { "exhausted" }.to_owned(),
        untried_routes: Vec::new(),
        needs_agent_browser: false,
    }
}

#[test]
fn short_success_and_failure_keep_full_content_and_exit_status() {
    for (ok, code) in [(true, 0), (false, 1)] {
        let output = fetch_envelope(&result(ok, "안녕🙂".to_owned()), None, 123);
        assert_eq!(output.exit_code, code);
        assert_eq!(output.envelope["ok"], ok);
        assert_eq!(output.envelope["content"], "안녕🙂");
        assert_eq!(output.envelope["content_length"], 3);
        assert_eq!(output.envelope["content_truncated"], false);
        assert!(output.envelope.get("content_path").is_none());
    }
}

#[test]
fn exactly_fifteen_thousand_code_points_stay_inline() {
    let content = "🙂".repeat(INLINE_CONTENT_LIMIT);
    let output = fetch_envelope(&result(true, content.clone()), None, 123);
    assert_eq!(output.envelope["content"], content);
    assert_eq!(output.envelope["content_length"], INLINE_CONTENT_LIMIT);
    assert_eq!(output.envelope["content_truncated"], false);
    assert!(output.envelope.get("content_path").is_none());
}

#[test]
fn large_content_without_workspace_stays_truncated_with_null_path() {
    let content = "🙂".repeat(INLINE_CONTENT_LIMIT + 1);
    let output = fetch_envelope(&result(false, content), None, 123);
    assert_eq!(output.exit_code, 1);
    assert_eq!(output.envelope["content_length"], INLINE_CONTENT_LIMIT + 1);
    assert_eq!(output.envelope["content_truncated"], true);
    assert_eq!(output.envelope["content_path"], serde_json::Value::Null);
    assert_eq!(
        output.envelope["content"].as_str().unwrap().chars().count(),
        INLINE_CONTENT_LIMIT
    );
}

#[test]
fn large_content_is_written_in_full_and_tag_is_decimal_bounded() {
    let workspace = tempfile::tempdir().unwrap();
    let content = "한".repeat(INLINE_CONTENT_LIMIT + 1);
    let path = workspace.path().join(".scratch/web_123456789012.html");
    for (ok, exit_code) in [(true, 0), (false, 1)] {
        let output = fetch_envelope(
            &result(ok, content.clone()),
            Some(workspace.path()),
            123456789012345,
        );
        assert_eq!(output.exit_code, exit_code);
        assert_eq!(output.envelope["content_path"], path.to_str().unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert_eq!(output.envelope["content_length"], INLINE_CONTENT_LIMIT + 1);
        assert_eq!(
            output.envelope["content"].as_str().unwrap().chars().count(),
            INLINE_CONTENT_LIMIT
        );
    }
}

#[test]
fn offload_write_error_keeps_truncated_envelope() {
    let workspace = tempfile::tempdir().unwrap();
    let not_a_directory = workspace.path().join("regular-file");
    fs::write(&not_a_directory, "occupied").unwrap();
    let content = "z".repeat(INLINE_CONTENT_LIMIT + 1);
    let output = fetch_envelope(&result(true, content), Some(&not_a_directory), 123);
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.envelope["content_truncated"], true);
    assert_eq!(output.envelope["content_path"], serde_json::Value::Null);
    assert_eq!(
        output.envelope["content"].as_str().unwrap().len(),
        INLINE_CONTENT_LIMIT
    );
}

#[test]
fn empty_workspace_does_not_write_relative_to_process_directory() {
    let content = "z".repeat(INLINE_CONTENT_LIMIT + 1);
    let output = fetch_envelope(&result(true, content), Some(std::path::Path::new("")), 123);
    assert_eq!(output.envelope["content_truncated"], true);
    assert_eq!(output.envelope["content_path"], serde_json::Value::Null);
}
