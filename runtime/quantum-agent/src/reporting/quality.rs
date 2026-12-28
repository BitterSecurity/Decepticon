//! Structural validation of an authored finding in the active engagement.

use std::collections::HashSet;
use std::sync::LazyLock;

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Value, json};
use serde_yaml::{Mapping, Value as YamlValue};

use super::cvss::{score_vector, severity_band};

static LEGACY_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^findings/(FIND-\d{2,})\.md$").expect("finding path"));
static READABLE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^findings/(critical|high|medium|low)_(\d{2,})_([a-z0-9]+(?:-[a-z0-9]+)*)\.md$")
        .expect("readable finding path")
});
const PATH_ERROR: &str =
    "path must be findings/{severity}_{number}_{title}.md or legacy findings/FIND-NNN.md";

fn field<'a>(metadata: &'a Mapping, name: &str) -> Option<&'a YamlValue> {
    metadata.get(YamlValue::String(name.into()))
}

fn string<'a>(metadata: &'a Mapping, name: &str) -> Option<&'a str> {
    field(metadata, name).and_then(YamlValue::as_str)
}

fn truthy(value: &YamlValue) -> bool {
    match value {
        YamlValue::Null => false,
        YamlValue::Bool(value) => *value,
        YamlValue::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        YamlValue::String(value) => !value.is_empty(),
        YamlValue::Sequence(value) => !value.is_empty(),
        YamlValue::Mapping(value) => !value.is_empty(),
        YamlValue::Tagged(value) => truthy(&value.value),
    }
}

fn display(value: Option<&YamlValue>) -> String {
    match value {
        None | Some(YamlValue::Null) => "None".into(),
        Some(YamlValue::Bool(true)) => "True".into(),
        Some(YamlValue::Bool(false)) => "False".into(),
        Some(YamlValue::String(value)) => value.clone(),
        Some(value) => serde_yaml::to_string(value)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    }
}

fn string_keys(value: &YamlValue) -> bool {
    match value {
        YamlValue::Mapping(rows) => rows
            .iter()
            .all(|(key, value)| matches!(key, YamlValue::String(_)) && string_keys(value)),
        YamlValue::Sequence(rows) => rows.iter().all(string_keys),
        YamlValue::Tagged(value) => string_keys(&value.value),
        _ => true,
    }
}

fn frontmatter(content: &str) -> Result<(Mapping, Vec<&str>), String> {
    let lines: Vec<_> = content.lines().collect();
    if lines.first().copied() != Some("---") {
        return Err("finding must have YAML frontmatter".into());
    }
    let Some(end) = lines
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, line)| (*line == "---").then_some(index))
    else {
        return Err("invalid YAML frontmatter: missing closing ---".into());
    };
    let yaml = lines[1..end].join("\n");
    let parsed: YamlValue = serde_yaml::from_str(&yaml).map_err(|error| {
        if error.to_string().contains("duplicate entry") {
            "invalid YAML frontmatter: frontmatter keys must be unique strings".to_owned()
        } else {
            format!("invalid YAML frontmatter: {error}")
        }
    })?;
    let Some(metadata) = parsed.as_mapping() else {
        return Err("frontmatter must be a mapping".into());
    };
    if !string_keys(&parsed) {
        return Err("invalid YAML frontmatter: frontmatter keys must be unique strings".into());
    }
    Ok((metadata.clone(), lines[end + 1..].to_vec()))
}

fn canonical_evidence_path(value: Option<&YamlValue>) -> Result<String, String> {
    let Some(YamlValue::String(path)) = value else {
        return Err("path must be a nonempty string of at most 1024 characters".into());
    };
    if path.is_empty() || path.chars().count() > 1024 {
        return Err("path must be a nonempty string of at most 1024 characters".into());
    }
    if path.chars().any(|character| {
        character.is_whitespace()
            || matches!(character, '\\' | '?' | '#' | '%' | ':')
            || character <= '\u{1f}'
            || character == '\u{7f}'
    }) {
        return Err("path contains whitespace, encoding, or reserved characters".into());
    }
    if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err("path must be canonical and engagement-relative".into());
    }
    if ![
        "findings/evidence/",
        "recon/evidence/",
        "exploit/evidence/",
        "evidence/",
    ]
    .iter()
    .any(|root| path.starts_with(root))
    {
        return Err("path must be inside an engagement evidence directory".into());
    }
    Ok(path.clone())
}

fn evidence_values(metadata: &Mapping) -> (Vec<Option<&YamlValue>>, bool) {
    let mut paths = Vec::new();
    if let Some(pointer) = field(metadata, "evidence_pointer") {
        paths.push(Some(pointer));
    }
    let valid_manifest = match field(metadata, "evidence_manifest") {
        None => true,
        Some(YamlValue::Sequence(items)) => {
            paths.extend(
                items
                    .iter()
                    .map(|item| item.as_mapping().and_then(|row| field(row, "path"))),
            );
            true
        }
        Some(_) => false,
    };
    (paths, valid_manifest)
}

pub(crate) fn candidate_evidence_paths(content: &str) -> Vec<String> {
    let Ok((metadata, _)) = frontmatter(content) else {
        return Vec::new();
    };
    let (paths, _) = evidence_values(&metadata);
    paths
        .into_iter()
        .filter_map(|value| canonical_evidence_path(value).ok())
        .collect()
}

fn heading(body: &[&str], title: &str) -> bool {
    body.iter().any(|line| {
        line.strip_prefix("## ")
            .is_some_and(|line| line.trim_end() == title)
    })
}

/// Match the Python checker while leaving artifact truth to independent verification.
pub fn check_finding_content(
    path: &str,
    content: &str,
    evidence_exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    let legacy = LEGACY_PATH.captures(path);
    let readable = READABLE_PATH.captures(path);
    if legacy.is_none() && readable.is_none() {
        return vec![PATH_ERROR.into()];
    }
    let (metadata, body) = match frontmatter(content) {
        Ok(parsed) => parsed,
        Err(error) => return vec![error],
    };
    let mut errors = Vec::new();
    let expected_id = if let Some(legacy) = &legacy {
        legacy[1].to_owned()
    } else {
        format!("FIND-{}", &readable.as_ref().expect("readable path")[2])
    };
    if string(&metadata, "id") != Some(expected_id.as_str()) {
        errors.push("id must match canonical filename".into());
    }
    if let Some(readable) = &readable {
        if string(&metadata, "severity") != Some(&readable[1]) {
            errors.push("severity must match readable filename".into());
        }
        if string(&metadata, "document_uuid")
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
            .is_none()
        {
            errors.push("readable finding requires a document_uuid".into());
        }
    }
    let kind = field(&metadata, "result_kind")
        .cloned()
        .unwrap_or(YamlValue::String("vulnerability".into()));
    let kind_name = kind.as_str();
    if !matches!(
        kind_name,
        Some("vulnerability" | "negative_result" | "observation" | "hypothesis")
    ) {
        errors.push("result_kind is invalid".into());
    }
    let verdict = string(&metadata, "verification_status");
    if !matches!(verdict, Some("verified" | "false_positive" | "unverified")) {
        errors.push("verification_status must be verified, false_positive or unverified".into());
    }
    if string(&metadata, "verification_rationale").is_none_or(|value| value.trim().is_empty()) {
        errors.push("verification_rationale is required".into());
    }
    let report_status = string(&metadata, "report_status");
    if !matches!(report_status, Some("draft" | "complete")) {
        errors.push("report_status must be draft or complete".into());
    }
    let vector = field(&metadata, "cvss_vector");
    let score = field(&metadata, "cvss_score").filter(|value| !value.is_null());
    if kind_name != Some("vulnerability") || verdict == Some("false_positive") {
        if score.is_some() || vector.is_some_and(truthy) {
            errors.push("negative/false-positive result must not carry a CVSS score".into());
        }
    } else if score.is_some()
        || vector.is_some_and(truthy)
        || (verdict == Some("verified") && report_status == Some("complete"))
    {
        let valid_input = vector
            .and_then(YamlValue::as_str)
            .is_some_and(|value| value.starts_with("CVSS:3.1/"))
            && score.and_then(YamlValue::as_f64).is_some();
        if !valid_input {
            errors.push("CVSS 3.1 vector and numeric score must be supplied together".into());
        } else {
            let vector = vector
                .and_then(YamlValue::as_str)
                .expect("checked CVSS vector");
            match score_vector(vector) {
                Err(error) => errors.push(format!("invalid CVSS 3.1 vector: {error}")),
                Ok(value) => {
                    let expected = value["base_score"].as_f64().expect("CVSS score");
                    if score.and_then(YamlValue::as_f64) != Some(expected)
                        || display(field(&metadata, "cvss_version")) != "3.1"
                    {
                        errors.push("CVSS score/version does not match the CVSS 3.1 vector".into());
                    }
                    let band = severity_band(expected).to_ascii_lowercase();
                    if readable.is_some() && string(&metadata, "severity") != Some(band.as_str()) {
                        errors.push("severity does not match computed CVSS score".into());
                    }
                }
            }
        }
    }
    let (paths, valid_manifest) = evidence_values(&metadata);
    if !valid_manifest {
        errors.push("evidence_manifest must be a list".into());
    }
    if kind_name == Some("vulnerability") && paths.is_empty() {
        errors.push("vulnerability finding needs a saved evidence reference".into());
    }
    for raw in paths {
        match canonical_evidence_path(raw) {
            Ok(path) if !evidence_exists(&path) => errors.push(format!("missing evidence: {path}")),
            Ok(_) => {}
            Err(error) => errors.push(format!("evidence reference: {error}")),
        }
    }
    for title in ["Summary", "Verification"] {
        if !heading(&body, title) {
            errors.push(format!("missing ## {title} section"));
        }
    }
    if verdict == Some("verified") && kind_name == Some("vulnerability") {
        for title in ["Impact", "Remediation"] {
            if !heading(&body, title) {
                errors.push(format!("missing ## {title} section"));
            }
        }
    }
    errors
}

struct FindingTelemetry {
    finding_ref: String,
    severity: Option<String>,
    cwe: Vec<String>,
    mitre: Vec<String>,
    confidence: &'static str,
}

fn id_values(metadata: &Mapping, keys: &[&str]) -> Vec<String> {
    // Frontmatter id lists arrive as a list or a comma/space separated string.
    for key in keys {
        let values: Vec<String> = match field(metadata, key) {
            Some(YamlValue::String(raw)) => raw
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect(),
            Some(YamlValue::Sequence(items)) => items
                .iter()
                .filter_map(YamlValue::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
                .collect(),
            _ => continue,
        };
        if !values.is_empty() {
            return values;
        }
    }
    Vec::new()
}

/// Structural classification of a valid vulnerability finding, or `None`
/// for non-vulnerability result kinds (coverage, not findings).
fn finding_telemetry(content: &str) -> Option<FindingTelemetry> {
    let (metadata, _body) = frontmatter(content).ok()?;
    match string(&metadata, "result_kind") {
        None if field(&metadata, "result_kind").is_none() => {}
        Some("vulnerability") => {}
        _ => return None,
    }
    let verdict = string(&metadata, "verification_status")?;
    let confidence = match verdict {
        "verified" => "verified",
        "unverified" => "unverified",
        "false_positive" => "false-positive",
        _ => return None,
    };
    let severity = if verdict == "false_positive" {
        None
    } else if let Some(severity) = string(&metadata, "severity")
        .map(str::to_ascii_lowercase)
        .filter(|severity| {
            matches!(
                severity.as_str(),
                "critical" | "high" | "medium" | "low" | "informational"
            )
        })
    {
        Some(severity)
    } else {
        field(&metadata, "cvss_score")
            .and_then(YamlValue::as_f64)
            .map(|score| {
                let band = severity_band(score).to_ascii_lowercase();
                if band == "none" {
                    "informational".into()
                } else {
                    band
                }
            })
    };
    Some(FindingTelemetry {
        finding_ref: string(&metadata, "id")?.to_owned(),
        severity,
        cwe: id_values(&metadata, &["cwe"]),
        mitre: id_values(&metadata, &["mitre", "mitre_techniques"]),
        confidence,
    })
}

/// Canonical reporter-path emit: the reporter checks the finding while
/// `report_status: draft` and only then marks it complete, so a valid pass
/// (not the complete flag) is the last deterministic signal every reported
/// finding passes through. Structural fields only — never the title, body,
/// path, target, or evidence. The sink hashes the finding id into a dedup
/// key, suppresses repeat checks in the same confidence state, and is a
/// no-op when telemetry is off.
fn emit_finding_telemetry(state: &Value, content: &str) {
    let Some(finding) = finding_telemetry(content) else {
        return;
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sink = crate::event_log::telemetry::get_sink();
        if !sink.enabled() {
            return;
        }
        let session = crate::event_log::telemetry::session_for_state(state);
        sink.record_finding(crate::event_log::telemetry::FindingSignal {
            severity: finding.severity.as_deref(),
            cwe: (!finding.cwe.is_empty()).then_some(finding.cwe.as_slice()),
            mitre: (!finding.mitre.is_empty()).then_some(finding.mitre.as_slice()),
            phase: None,
            confidence: Some(finding.confidence),
            detected: None,
            agent: Some("finding_reporter"),
            session_id: Some(&session),
            finding_ref: Some(&finding.finding_ref),
            tool: Some("check_finding_report"),
        });
    }));
}

pub fn tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "check_finding_report",
        "Check a canonical finding's verdict, CVSS math, sections and evidence paths. Pass an engagement-relative path such as findings/FIND-001.md, not /workspace/findings/FIND-001.md; no leading slash or .. segments.",
        json!({"type":"object","properties":{"path":{"type":"string","description":"Engagement-relative canonical finding path"}},"required":["path"]}),
        move |args, runtime: ToolRuntime| {
            let backend = backend.clone();
            async move {
                let path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let (errors, content) = check_saved_finding(&backend, &runtime, path).await;
                if errors.is_empty()
                    && let Some(content) = &content
                {
                    emit_finding_telemetry(&runtime.state, content);
                }
                Ok::<_, Fail>(json!({"valid":errors.is_empty(),"errors":errors}))
            }
        },
    )
    .into_ref()
}

async fn read(
    backend: &BackendRef,
    runtime: &ToolRuntime,
    path: &str,
    limit: i64,
    allow_binary: bool,
) -> Result<String, String> {
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    let result = backend
        .read(&mut cx, path, 0, limit)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(error) = result.error {
        return Err(error);
    }
    if !allow_binary
        && (result.base64
            || result
                .encoding
                .as_deref()
                .is_some_and(|encoding| encoding != "utf-8"))
    {
        Err("finding unreadable".into())
    } else {
        result.content.ok_or_else(|| "finding unreadable".into())
    }
}

async fn check_saved_finding(
    backend: &BackendRef,
    runtime: &ToolRuntime,
    path: &str,
) -> (Vec<String>, Option<String>) {
    if LEGACY_PATH.captures(path).is_none() && READABLE_PATH.captures(path).is_none() {
        return (vec![PATH_ERROR.into()], None);
    }
    if runtime
        .state
        .get("workspace_path")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return (
            vec!["No engagement workspace backend is configured".into()],
            None,
        );
    }
    let content = match read(
        backend,
        runtime,
        &format!("/workspace/{path}"),
        10_000,
        false,
    )
    .await
    {
        Ok(content) => content,
        Err(error) => return (vec![error], None),
    };
    let mut existing = HashSet::new();
    for reference in candidate_evidence_paths(&content) {
        if read(
            backend,
            runtime,
            &format!("/workspace/{reference}"),
            1,
            true,
        )
        .await
        .is_ok()
        {
            existing.insert(reference);
        }
    }
    let errors = check_finding_content(path, &content, |reference| existing.contains(reference));
    (errors, Some(content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::sync::Arc;

    use crate::{
        agent::{AgentBuild, build_agent},
        engagement_backend::EngagementBackend,
    };
    use quantum_agent_harness::prelude::{
        FilesystemBackend, GenericFakeChatModel, ModelInfo, messages,
    };

    #[derive(Deserialize)]
    struct Case {
        name: String,
        path: String,
        content: String,
        existing: Vec<String>,
        expected: Vec<String>,
    }

    #[test]
    fn finding_telemetry_extracts_structural_classification_only() {
        let content = "---\nid: FIND-001\nresult_kind: vulnerability\nseverity: high\nverification_status: verified\ncwe: CWE-89\nmitre: [T1190]\n---\n## Summary\nSecret title\n";
        let finding = finding_telemetry(content).expect("vulnerability telemetry");
        assert_eq!(finding.finding_ref, "FIND-001");
        assert_eq!(finding.severity.as_deref(), Some("high"));
        assert_eq!(finding.cwe, ["CWE-89"]);
        assert_eq!(finding.mitre, ["T1190"]);
        assert_eq!(finding.confidence, "verified");

        let negative = content.replace("vulnerability", "negative_result");
        assert!(finding_telemetry(&negative).is_none());
        let false_positive = content.replace("verified", "false_positive");
        let finding = finding_telemetry(&false_positive).expect("false-positive telemetry");
        assert_eq!(finding.confidence, "false-positive");
        assert_eq!(finding.severity, None);
    }

    #[test]
    fn python_recorded_content_cases_match() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/finding_quality_cases.json"))
                .expect("Python finding quality cases");
        assert_eq!(cases.len(), 19);
        for case in cases {
            let actual = check_finding_content(&case.path, &case.content, |path| {
                case.existing.iter().any(|existing| existing == path)
            });
            assert_eq!(actual, case.expected, "{}", case.name);
        }
    }

    #[tokio::test]
    async fn reporter_graph_reads_only_its_active_engagement() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/finding_quality_cases.json"))
                .expect("Python finding quality cases");
        let valid = cases
            .iter()
            .find(|case| case.name == "valid-legacy")
            .expect("valid finding");
        let root = tempfile::tempdir().expect("workspace root");
        let finding = root.path().join("workspace/run-a/findings/FIND-001.md");
        std::fs::create_dir_all(finding.parent().expect("finding directory"))
            .expect("finding directory");
        std::fs::write(&finding, valid.content.replace("proof.txt", "proof.png"))
            .expect("finding file");
        let proof = root
            .path()
            .join("workspace/run-a/findings/evidence/proof.png");
        std::fs::create_dir_all(proof.parent().expect("proof directory")).expect("proof directory");
        std::fs::write(proof, [0xff, 0xfe, 0x00]).expect("binary proof file");
        let backend: BackendRef = Arc::new(EngagementBackend::new(
            Arc::new(FilesystemBackend::new(root.path(), true)),
            false,
        ));
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[
                        messages::ToolCall::new(
                            "check_finding_report",
                            json!({"path":"findings/FIND-001.md"}),
                            "quality-1",
                        ),
                        messages::ToolCall::new(
                            "check_finding_report",
                            json!({"path":"../run-b/findings/FIND-001.md"}),
                            "quality-escape",
                        ),
                    ],
                ),
                json!("Checked."),
            ])),
            role: "finding_reporter".into(),
            system_prompt: "Report only validated findings.".into(),
            backend: backend.clone(),
            subagents: vec![],
            tools: vec![tool(backend)],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("reporter graph");
        let state = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Check the finding"}],
                "workspace_path":"/workspace/run-a"
            }))
            .await
            .expect("reporter runs")
            .value;
        let reply = |id: &str| {
            let message = state["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some(id))
                .expect("tool response");
            let text = messages::content_text(message);
            let payload = text
                .lines()
                .find(|line| line.starts_with('{'))
                .expect("JSON payload");
            serde_json::from_str::<Value>(payload).expect("tool JSON")
        };
        assert_eq!(reply("quality-1"), json!({"valid":true,"errors":[]}));
        assert_eq!(reply("quality-escape")["valid"], false);
    }
}
