//! Finding retest lifecycle: reproduced, fixed, or inconclusive.
//!
//! A failed request never proves a finding fixed. A `fixed` verdict requires a
//! comparable environment, a working negative control, and evidence. Retests
//! are append-only per finding so original evidence and reports stay preserved.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const VERDICTS: [&str; 3] = ["fixed", "inconclusive", "reproduced"];

static SAFE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$").expect("safe id regex"));
static LOCK: Mutex<()> = Mutex::new(());

fn json_text(value: &Value) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|_| "{\"error\":\"retest json failed\"}".into())
}

fn error_json(message: impl AsRef<str>) -> String {
    json_text(&json!({"error": message.as_ref()}))
}

fn workspace_root(workspace: Option<&Path>) -> Result<&Path, String> {
    match workspace {
        Some(path) if !path.as_os_str().is_empty() => Ok(path),
        _ => Err(UNBOUND.into()),
    }
}

fn retest_dir(workspace: &Path) -> PathBuf {
    workspace.join("findings").join("retests")
}

fn ledger_path(workspace: &Path) -> PathBuf {
    workspace.join("findings").join("retests.jsonl")
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(python_isspace)
}

fn safe_id(value: &str, label: &str) -> Result<String, String> {
    let value = python_strip(value);
    if !SAFE_ID.is_match(value) {
        return Err(format!("{label} must be a canonical identifier"));
    }
    Ok(value.to_string())
}

fn finding_path(workspace: &Path, finding_id: &str) -> Result<PathBuf, String> {
    Ok(retest_dir(workspace).join(format!("{}.json", safe_id(finding_id, "finding_id")?)))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
}

fn evidence_exists(workspace: &Path, exchange_id: &str) -> Result<bool, String> {
    let exchange_id = safe_id(exchange_id, "evidence_id")?;
    let path = workspace
        .join("evidence")
        .join("exchanges")
        .join(format!("{exchange_id}.json"));
    if !regular_file(&path) {
        return Ok(false);
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(false);
    };
    let Ok(record) = serde_json::from_str::<Value>(&text) else {
        return Ok(false);
    };
    Ok(record
        .as_object()
        .and_then(|object| object.get("id"))
        .and_then(Value::as_str)
        == Some(exchange_id.as_str()))
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(python_strip)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn write_document(path: &Path, document: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("retest.json"),
        Uuid::new_v4().simple()
    ));
    let body = serde_json::to_string_pretty(document).map_err(|error| error.to_string())?;
    fs::write(&tmp, body).map_err(|error| error.to_string())?;
    fs::rename(&tmp, path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        error.to_string()
    })?;
    Ok(())
}

fn append_ledger(workspace: &Path, record: &Value) -> Result<(), String> {
    let ledger = ledger_path(workspace);
    if let Some(parent) = ledger.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&ledger)
        .map_err(|error| error.to_string())?;
    let line = serde_json::to_string(record).map_err(|error| error.to_string())?;
    writeln!(file, "{line}").map_err(|error| error.to_string())
}

fn python_repr_str(value: &str) -> String {
    format!("'{value}'")
}

pub struct RecordFindingRetest<'a> {
    pub finding_id: &'a str,
    pub verdict: &'a str,
    pub summary: &'a str,
    pub evidence: &'a str,
    pub negative_control: &'a str,
    pub environment_comparable: bool,
    pub evidence_ids: &'a str,
    pub preconditions: &'a str,
    pub tested_by: &'a str,
}

impl<'a> RecordFindingRetest<'a> {
    pub fn new(finding_id: &'a str, verdict: &'a str, summary: &'a str, evidence: &'a str) -> Self {
        Self {
            finding_id,
            verdict,
            summary,
            evidence,
            negative_control: "",
            environment_comparable: false,
            evidence_ids: "",
            preconditions: "",
            tested_by: "retester",
        }
    }
}

fn record_inner(
    workspace: Option<&Path>,
    input: &RecordFindingRetest<'_>,
) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let finding_id = safe_id(input.finding_id, "finding_id")?;
    let verdict = python_strip(input.verdict).to_ascii_lowercase();
    if !VERDICTS.contains(&verdict.as_str()) {
        let mut valid = VERDICTS;
        valid.sort_unstable();
        return Err(format!(
            "invalid verdict: {} (valid: {})",
            python_repr_str(&verdict),
            valid.join(", ")
        ));
    }
    let summary = python_strip(input.summary);
    let evidence = python_strip(input.evidence);
    if summary.is_empty() {
        return Err("summary is required".into());
    }
    if evidence.is_empty() {
        return Err("evidence is required".into());
    }
    let negative_control = python_strip(input.negative_control);
    if matches!(verdict.as_str(), "reproduced" | "fixed") && negative_control.is_empty() {
        return Err(format!(
            "negative_control is required for a {verdict} verdict"
        ));
    }
    if verdict == "fixed" && !input.environment_comparable {
        return Err(
            "environment_comparable must be true before a finding can be marked fixed".into(),
        );
    }
    let ids = split_csv(input.evidence_ids);
    for exchange_id in &ids {
        if !evidence_exists(workspace, exchange_id)? {
            return Err(format!("referenced evidence does not exist: {exchange_id}"));
        }
    }
    let tested_by = {
        let trimmed = python_strip(input.tested_by);
        if trimmed.is_empty() {
            "retester".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let record = json!({
        "id": format!("retest-{}", &Uuid::new_v4().simple().to_string()[..12]),
        "finding_id": finding_id,
        "verdict": verdict,
        "summary": summary,
        "evidence": evidence,
        "negative_control": negative_control,
        "environment_comparable": input.environment_comparable,
        "evidence_ids": ids,
        "preconditions": split_csv(input.preconditions),
        "tested_by": tested_by,
        "tested_at": now_seconds(),
    });
    let path = finding_path(workspace, &finding_id)?;
    let _guard = LOCK
        .lock()
        .map_err(|_| "retest lock poisoned".to_string())?;
    let mut document = json!({
        "finding_id": finding_id,
        "retests": [],
        "updated_at": now_seconds(),
    });
    if path.is_file() {
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("existing retest history is unreadable: {error}"))?;
        let existing: Value = serde_json::from_str(&text)
            .map_err(|error| format!("existing retest history is unreadable: {error}"))?;
        if existing
            .as_object()
            .and_then(|object| object.get("retests"))
            .is_some_and(Value::is_array)
        {
            document = existing;
        }
    }
    document["retests"]
        .as_array_mut()
        .expect("retests array")
        .push(record.clone());
    document["latest"] = record.clone();
    document["updated_at"] = json!(now_seconds());
    write_document(&path, &document)?;
    append_ledger(workspace, &record)?;
    Ok(json!({
        "recorded": true,
        "retest": record,
        "finding_id": finding_id,
        "status": verdict,
        "auto_mark_fixed": verdict == "fixed",
    }))
}

fn status_inner(workspace: Option<&Path>, finding_id: &str) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let finding_id = safe_id(finding_id, "finding_id")?;
    let path = finding_path(workspace, &finding_id)?;
    if !path.is_file() {
        return Ok(json!({
            "finding_id": finding_id,
            "status": "not_retested",
            "latest": Value::Null,
            "retest_count": 0,
            "history": [],
        }));
    }
    let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let document: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let retests = document
        .get("retests")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let latest = retests.last().cloned();
    let status = latest
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|object| object.get("verdict"))
        .cloned()
        .unwrap_or_else(|| json!("not_retested"));
    Ok(json!({
        "finding_id": finding_id,
        "status": status,
        "latest": latest,
        "retest_count": retests.len(),
        "history": retests,
    }))
}

fn list_inner(workspace: Option<&Path>, finding_id: &str) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    if !python_strip(finding_id).is_empty() {
        let finding_id = safe_id(finding_id, "finding_id")?;
        let path = finding_path(workspace, &finding_id)?;
        if !path.is_file() {
            return Ok(json!({"finding_id": finding_id, "retests": []}));
        }
        let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        return serde_json::from_str(&text).map_err(|error| error.to_string());
    }
    let directory = retest_dir(workspace);
    let mut findings = Vec::new();
    if directory.is_dir() {
        let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for path in paths {
            if is_symlink(&path) || !regular_file(&path) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(document) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if document.is_object() {
                findings.push(document);
            }
        }
    }
    let total = findings.len();
    Ok(json!({"findings": findings, "total": total}))
}

pub fn record_finding_retest(workspace: Option<&Path>, input: RecordFindingRetest<'_>) -> String {
    match record_inner(workspace, &input) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

pub fn get_finding_retest_status(workspace: Option<&Path>, finding_id: &str) -> String {
    match status_inner(workspace, finding_id) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

pub fn list_finding_retests(workspace: Option<&Path>, finding_id: &str) -> String {
    match list_inner(workspace, finding_id) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn arg_bool(args: &Map<String, Value>, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn record_finding_retest_tool() -> ToolRef {
    tool_fn(
        "record_finding_retest",
        "Record a reproduced/fixed/inconclusive retest with mandatory controls.\n\n``fixed`` requires a comparable environment and a working negative\ncontrol; ``reproduced`` also requires the control. Original finding\nevidence is never modified, and every retest appends to its history.",
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string"},
                "verdict": {"type": "string"},
                "summary": {"type": "string"},
                "evidence": {"type": "string"},
                "negative_control": {"type": "string", "default": ""},
                "environment_comparable": {"type": "boolean", "default": false},
                "evidence_ids": {"type": "string", "default": ""},
                "preconditions": {"type": "string", "default": ""},
                "tested_by": {"type": "string", "default": "retester"}
            },
            "required": ["finding_id", "verdict", "summary", "evidence"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(record_finding_retest(
                bound_workspace(&runtime.state),
                RecordFindingRetest {
                    finding_id: arg_str(&args, "finding_id", ""),
                    verdict: arg_str(&args, "verdict", ""),
                    summary: arg_str(&args, "summary", ""),
                    evidence: arg_str(&args, "evidence", ""),
                    negative_control: arg_str(&args, "negative_control", ""),
                    environment_comparable: arg_bool(&args, "environment_comparable", false),
                    evidence_ids: arg_str(&args, "evidence_ids", ""),
                    preconditions: arg_str(&args, "preconditions", ""),
                    tested_by: arg_str(&args, "tested_by", "retester"),
                },
            )))
        },
    )
    .into_ref()
}

fn get_finding_retest_status_tool() -> ToolRef {
    tool_fn(
        "get_finding_retest_status",
        "Read the latest retest verdict and full history for a finding.",
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string"}
            },
            "required": ["finding_id"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(get_finding_retest_status(
                bound_workspace(&runtime.state),
                arg_str(&args, "finding_id", ""),
            )))
        },
    )
    .into_ref()
}

fn list_finding_retests_tool() -> ToolRef {
    tool_fn(
        "list_finding_retests",
        "List retest histories for one finding or every recorded finding.",
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string", "default": ""}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(list_finding_retests(
                bound_workspace(&runtime.state),
                arg_str(&args, "finding_id", ""),
            )))
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        record_finding_retest_tool(),
        get_finding_retest_status_tool(),
        list_finding_retests_tool(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::Arc;

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("retest json")
    }

    fn base<'a>(
        finding_id: &'a str,
        verdict: &'a str,
        summary: &'a str,
    ) -> RecordFindingRetest<'a> {
        let mut input =
            RecordFindingRetest::new(finding_id, verdict, summary, "request/response pair");
        input.negative_control = "benign input returns 200";
        input.environment_comparable = verdict.eq_ignore_ascii_case("fixed");
        input
    }

    fn record(workspace: &Path, finding_id: &str, verdict: &str, summary: &str) -> Value {
        parse(&record_finding_retest(
            Some(workspace),
            base(finding_id, verdict, summary),
        ))
    }

    #[test]
    fn reproduced_requires_negative_control() {
        let workspace = tempfile::tempdir().unwrap();
        let mut input = base("FIND-001", "reproduced", "The injection still executes");
        input.negative_control = "";
        let rejected = parse(&record_finding_retest(Some(workspace.path()), input));
        assert!(
            rejected["error"]
                .as_str()
                .unwrap()
                .contains("negative_control is required")
        );
    }

    #[test]
    fn fixed_requires_control_and_comparable_environment() {
        let workspace = tempfile::tempdir().unwrap();
        let mut no_env = base("FIND-001", "fixed", "The injection still executes");
        no_env.environment_comparable = false;
        let no_env = parse(&record_finding_retest(Some(workspace.path()), no_env));
        assert!(
            no_env["error"]
                .as_str()
                .unwrap()
                .contains("environment_comparable must be true")
        );
        let recorded = record(
            workspace.path(),
            "FIND-001",
            "fixed",
            "The injection still executes",
        );
        assert_eq!(recorded["recorded"], true);
        assert_eq!(recorded["status"], "fixed");
        assert_eq!(recorded["auto_mark_fixed"], true);
        let status = parse(&get_finding_retest_status(
            Some(workspace.path()),
            "FIND-001",
        ));
        assert_eq!(status["status"], "fixed");
        assert_eq!(status["retest_count"], 1);
        assert_eq!(status["history"][0]["verdict"], "fixed");
    }

    #[test]
    fn history_is_append_only_and_list_returns_findings() {
        let workspace = tempfile::tempdir().unwrap();
        record(
            workspace.path(),
            "FIND-001",
            "reproduced",
            "The injection still executes",
        );
        let ledger_path = workspace.path().join("findings/retests.jsonl");
        let first_ledger = fs::read_to_string(&ledger_path).unwrap();
        record(
            workspace.path(),
            "FIND-001",
            "inconclusive",
            "could not reproduce after restart",
        );
        let status = parse(&get_finding_retest_status(
            Some(workspace.path()),
            "FIND-001",
        ));
        assert_eq!(status["retest_count"], 2);
        assert_eq!(status["status"], "inconclusive");
        let verdicts: Vec<&str> = status["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["verdict"].as_str().unwrap())
            .collect();
        assert_eq!(verdicts, ["reproduced", "inconclusive"]);
        let listed = parse(&list_finding_retests(Some(workspace.path()), ""));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["findings"][0]["finding_id"], "FIND-001");
        let ledger = fs::read_to_string(&ledger_path).unwrap();
        assert!(ledger.starts_with(&first_ledger));
        assert_eq!(ledger.lines().count(), 2);
    }

    #[test]
    fn unresolved_evidence_id_is_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let mut missing = base("FIND-001", "reproduced", "The injection still executes");
        missing.evidence_ids = "x-does-not-exist";
        let missing = parse(&record_finding_retest(Some(workspace.path()), missing));
        assert!(
            missing["error"]
                .as_str()
                .unwrap()
                .contains("referenced evidence does not exist")
        );
        let exchanges = workspace.path().join("evidence/exchanges");
        fs::create_dir_all(&exchanges).unwrap();
        fs::write(
            exchanges.join("x-1.json"),
            r#"{"id":"x-1","url":"https://example.com"}"#,
        )
        .unwrap();
        let mut accepted = base("FIND-001", "reproduced", "The injection still executes");
        accepted.evidence_ids = " x-1 , , ";
        accepted.preconditions = " a, ,b ";
        accepted.tested_by = "  ";
        let accepted = parse(&record_finding_retest(Some(workspace.path()), accepted));
        assert_eq!(accepted["recorded"], true);
        assert_eq!(accepted["retest"]["evidence_ids"], json!(["x-1"]));
        assert_eq!(accepted["retest"]["preconditions"], json!(["a", "b"]));
        assert_eq!(accepted["retest"]["tested_by"], "retester");
        assert_eq!(accepted["auto_mark_fixed"], false);
    }

    #[test]
    fn invalid_evidence_id_is_not_treated_as_missing() {
        let workspace = tempfile::tempdir().unwrap();
        let mut input = base("FIND-001", "reproduced", "The injection still executes");
        input.evidence_ids = "bad id";
        let rejected = parse(&record_finding_retest(Some(workspace.path()), input));
        assert_eq!(
            rejected["error"],
            "evidence_id must be a canonical identifier"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_or_directory_evidence_is_missing() {
        let workspace = tempfile::tempdir().unwrap();
        let exchanges = workspace.path().join("evidence/exchanges");
        fs::create_dir_all(&exchanges).unwrap();
        let real = exchanges.join("real.json");
        fs::write(&real, r#"{"id":"x-link","url":"https://example.com"}"#).unwrap();
        symlink(&real, exchanges.join("x-link.json")).unwrap();
        fs::create_dir(exchanges.join("x-dir.json")).unwrap();
        fs::write(exchanges.join("x-bad.json"), "not-json").unwrap();
        fs::write(exchanges.join("x-arr.json"), "[1]").unwrap();
        fs::write(exchanges.join("x-mismatch.json"), r#"{"id":"other"}"#).unwrap();
        fs::write(
            exchanges.join("x-noid.json"),
            r#"{"url":"https://example.com"}"#,
        )
        .unwrap();
        for evidence_id in ["x-link", "x-dir", "x-bad", "x-arr", "x-mismatch", "x-noid"] {
            let mut input = base("FIND-001", "reproduced", "The injection still executes");
            input.evidence_ids = evidence_id;
            let rejected = parse(&record_finding_retest(Some(workspace.path()), input));
            assert!(
                rejected["error"].as_str().unwrap().contains(&format!(
                    "referenced evidence does not exist: {evidence_id}"
                )),
                "{rejected}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn list_all_skips_symlink_history_files() {
        let workspace = tempfile::tempdir().unwrap();
        record(
            workspace.path(),
            "FIND-001",
            "reproduced",
            "The injection still executes",
        );
        let history = workspace.path().join("findings/retests/FIND-001.json");
        symlink(
            &history,
            workspace.path().join("findings/retests/FIND-LINK.json"),
        )
        .unwrap();
        fs::write(
            workspace.path().join("findings/retests/FIND-BAD.json"),
            "not-json",
        )
        .unwrap();
        fs::write(
            workspace.path().join("findings/retests/skip-arr.json"),
            "[1,2]",
        )
        .unwrap();
        let listed = parse(&list_finding_retests(Some(workspace.path()), ""));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["findings"][0]["finding_id"], "FIND-001");
        let followed = parse(&get_finding_retest_status(
            Some(workspace.path()),
            "FIND-LINK",
        ));
        assert_eq!(followed["finding_id"], "FIND-LINK");
        assert_eq!(followed["retest_count"], 1);
        let listed_one = parse(&list_finding_retests(Some(workspace.path()), "FIND-LINK"));
        assert_eq!(listed_one["finding_id"], "FIND-001");
    }

    #[test]
    fn missing_history_is_not_retested() {
        let workspace = tempfile::tempdir().unwrap();
        let status = parse(&get_finding_retest_status(
            Some(workspace.path()),
            "FIND-001",
        ));
        assert_eq!(status["status"], "not_retested");
        assert_eq!(status["latest"], Value::Null);
        assert_eq!(status["retest_count"], 0);
        assert_eq!(status["history"], json!([]));
        let listed = parse(&list_finding_retests(Some(workspace.path()), "FIND-001"));
        assert_eq!(listed["finding_id"], "FIND-001");
        assert_eq!(listed["retests"], json!([]));
    }

    #[test]
    fn unbound_workspace_fails_closed() {
        assert_eq!(
            parse(&get_finding_retest_status(None, "FIND-001"))["error"],
            UNBOUND
        );
        assert_eq!(parse(&list_finding_retests(None, ""))["error"], UNBOUND);
    }

    #[test]
    fn unreadable_history_is_an_error() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path().join("findings/retests");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("FIND-001.json"), "not-json").unwrap();
        let mut input = base(
            "FIND-001",
            "inconclusive",
            "could not reproduce after restart",
        );
        input.negative_control = "";
        let rejected = parse(&record_finding_retest(Some(workspace.path()), input));
        assert!(
            rejected["error"]
                .as_str()
                .unwrap()
                .contains("existing retest history is unreadable")
        );
    }

    #[test]
    fn non_history_json_is_replaced() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path().join("findings/retests");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("FIND-001.json"), r#"{"hello":1}"#).unwrap();
        let recorded = record(
            workspace.path(),
            "FIND-001",
            "inconclusive",
            "could not reproduce after restart",
        );
        assert_eq!(recorded["recorded"], true);
        let status = parse(&get_finding_retest_status(
            Some(workspace.path()),
            "FIND-001",
        ));
        assert_eq!(status["retest_count"], 1);
    }

    #[test]
    fn python_strip_and_refusal_order() {
        let workspace = tempfile::tempdir().unwrap();
        let mut input = base(
            "\u{001c}FIND-FS\u{001c}",
            " FIXED ",
            "The injection still executes",
        );
        input.environment_comparable = true;
        let recorded = parse(&record_finding_retest(Some(workspace.path()), input));
        assert_eq!(recorded["finding_id"], "FIND-FS");
        assert_eq!(recorded["status"], "fixed");
        let bad_id = parse(&record_finding_retest(
            Some(workspace.path()),
            RecordFindingRetest::new("../escape", "nope", "", ""),
        ));
        assert_eq!(bad_id["error"], "finding_id must be a canonical identifier");
        let bad_verdict = parse(&record_finding_retest(
            Some(workspace.path()),
            RecordFindingRetest::new("FIND-001", "nope", "", ""),
        ));
        assert_eq!(
            bad_verdict["error"],
            "invalid verdict: 'nope' (valid: fixed, inconclusive, reproduced)"
        );
        let empty_summary = parse(&record_finding_retest(
            Some(workspace.path()),
            RecordFindingRetest::new("FIND-001", "inconclusive", "  ", "pair"),
        ));
        assert_eq!(empty_summary["error"], "summary is required");
    }

    const RETEST_NAMES: [&str; 3] = [
        "record_finding_retest",
        "get_finding_retest_status",
        "list_finding_retests",
    ];

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return value;
        }
        let start = trimmed.find('{').expect("retest tool json");
        let end = trimmed.rfind('}').expect("retest tool json");
        serde_json::from_str(&trimmed[start..=end]).expect("retest tool json")
    }

    async fn invoke_retest_text(name: &str, args: Value, workspace: Option<&str>) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "retest-1")]),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use retest tools as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: tools(),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"Record the retest"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("retest-1"))
            .unwrap();
        messages::content_text(message)
    }

    async fn invoke_retest(name: &str, args: Value, workspace: Option<&str>) -> Value {
        tool_json(&invoke_retest_text(name, args, workspace).await)
    }

    #[test]
    fn tools_export_three_retest_names() {
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
        assert_eq!(names, RETEST_NAMES);
    }

    #[test]
    fn tool_schemas_match_python_defaults() {
        let exported = tools();
        let record = exported[0].args_schema();
        assert_eq!(
            record["required"],
            json!(["finding_id", "verdict", "summary", "evidence"])
        );
        assert_eq!(record["properties"]["negative_control"]["default"], "");
        assert_eq!(
            record["properties"]["environment_comparable"]["default"],
            false
        );
        assert_eq!(record["properties"]["evidence_ids"]["default"], "");
        assert_eq!(record["properties"]["preconditions"]["default"], "");
        assert_eq!(record["properties"]["tested_by"]["default"], "retester");
        let status = exported[1].args_schema();
        assert_eq!(status["required"], json!(["finding_id"]));
        let list = exported[2].args_schema();
        assert_eq!(list["properties"]["finding_id"]["default"], "");
        assert!(list.get("required").is_none() || list["required"] == json!([]));
        for tool in &exported {
            assert!(
                tool.args_schema()["properties"]
                    .as_object()
                    .unwrap()
                    .get("workspace_path")
                    .is_none(),
                "{} schema exposes workspace_path",
                tool.name()
            );
        }
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        let backend: BackendRef = Arc::new(StateBackend);
        for role in [
            "analyst",
            "recon",
            "exploit",
            "finding_reporter",
            "finding_verifier",
            "verifier",
            "detector",
        ] {
            let inventories = [
                roles::standard_tools(role, &[], &[], &[], &backend),
                roles::tools_for_role(role, &[], &[], &[], &backend),
            ];
            for inventory in inventories {
                let names: Vec<_> = inventory
                    .iter()
                    .map(|tool| tool.name().to_string())
                    .collect();
                for name in RETEST_NAMES {
                    assert_eq!(
                        names.iter().any(|attached| attached == name),
                        matches!(role, "analyst" | "finding_verifier" | "verifier"),
                        "{role} {name} attachment"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn unattached_tools_write_through_the_agent_graph() {
        let workspace = tempfile::tempdir().unwrap();
        let foreign = tempfile::tempdir().unwrap();
        let recorded = invoke_retest(
            "record_finding_retest",
            json!({
                "finding_id": "FIND-001",
                "verdict": "reproduced",
                "summary": "The injection still executes",
                "evidence": "request/response pair",
                "negative_control": "benign input returns 200",
                "workspace_path": foreign.path().to_str().unwrap()
            }),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(recorded["recorded"], true);
        assert_eq!(recorded["status"], "reproduced");
        assert_eq!(recorded["auto_mark_fixed"], false);
        assert!(
            workspace
                .path()
                .join("findings/retests/FIND-001.json")
                .is_file()
        );
        assert!(!foreign.path().join("findings").exists());
        let status = invoke_retest(
            "get_finding_retest_status",
            json!({"finding_id": "FIND-001"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(status["status"], "reproduced");
        assert_eq!(status["retest_count"], 1);
        let listed = invoke_retest(
            "list_finding_retests",
            json!({}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["findings"][0]["finding_id"], "FIND-001");
        let missing_control = invoke_retest(
            "record_finding_retest",
            json!({
                "finding_id": "FIND-001",
                "verdict": "reproduced",
                "summary": "The injection still executes",
                "evidence": "request/response pair"
            }),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert!(
            missing_control["error"]
                .as_str()
                .unwrap()
                .contains("negative_control is required")
        );
    }

    #[tokio::test]
    async fn unattached_tools_return_unbound_json() {
        let unbound = invoke_retest(
            "get_finding_retest_status",
            json!({"finding_id": "FIND-001"}),
            None,
        )
        .await;
        assert_eq!(unbound["error"], UNBOUND);
        let listed = invoke_retest("list_finding_retests", json!({}), None).await;
        assert_eq!(listed["error"], UNBOUND);
        let recorded = invoke_retest(
            "record_finding_retest",
            json!({
                "finding_id": "FIND-001",
                "verdict": "inconclusive",
                "summary": "could not reproduce after restart",
                "evidence": "request/response pair"
            }),
            Some(""),
        )
        .await;
        assert_eq!(recorded["error"], UNBOUND);
    }
}
