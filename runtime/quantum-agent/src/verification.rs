use std::sync::{Arc, OnceLock};
use std::time::Instant;

use fancy_regex::RegexBuilder;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use uuid::Uuid;

use crate::reporting::cvss::score_vector;
use crate::sandbox::client::{SandboxDaemonClient, normalize_workspace};
use crate::sandbox::local::LocalBindingResolver;
use crate::sandbox::work_graph::WorkGraphScope;

const RUNNER_TIMEOUT_SECONDS: u64 = 120;
const COMMAND_TIMEOUT_SECONDS: i64 = 60;

type ClientResolver =
    Arc<dyn Fn(String) -> Fut<'static, Result<Arc<SandboxDaemonClient>, String>> + Send + Sync>;

#[derive(Debug)]
struct VerificationRequest {
    finding_id: String,
    poc_command: String,
    success_patterns: Vec<String>,
    negative_command: String,
    negative_patterns: Vec<String>,
    cvss: String,
    cvss_score: f64,
    severity: String,
}

impl VerificationRequest {
    fn parse(args: &Map<String, Value>) -> Result<Self, Value> {
        let fields = [
            "finding_id",
            "poc_command",
            "success_patterns",
            "negative_command",
            "negative_patterns",
            "cvss_vector",
        ];
        let missing: Vec<_> = fields
            .iter()
            .copied()
            .filter(|field| {
                args.get(*field)
                    .and_then(Value::as_str)
                    .is_none_or(|value| value.trim().is_empty())
            })
            .collect();
        if !missing.is_empty() {
            return Err(
                json!({"error":"mandatory verification fields are missing","fields":missing}),
            );
        }
        let read = |field: &str| args[field].as_str().unwrap_or_default().to_owned();
        let cvss = read("cvss_vector");
        if !cvss.starts_with("CVSS:3.1/")
            || cvss.split('/').count() != 9
            || cvss
                .split('/')
                .skip(1)
                .any(|part| !strict_base_metric(part))
        {
            return Err(
                json!({"error":"bad CVSS vector: expected a complete CVSS:3.1 base vector"}),
            );
        }
        let scored = score_vector(&cvss)
            .map_err(|error| json!({"error":format!("bad CVSS vector: {error}")}))?;
        let success_patterns = patterns(&read("success_patterns"));
        let negative_patterns = patterns(&read("negative_patterns"));
        if success_patterns.is_empty() || negative_patterns.is_empty() {
            return Err(
                json!({"error":"success_patterns and negative_patterns must each contain a pattern"}),
            );
        }
        let cvss_score = scored["base_score"]
            .as_f64()
            .ok_or_else(|| json!({"error":"bad CVSS vector: score unavailable"}))?;
        let severity = if cvss_score == 0.0 {
            "info".into()
        } else {
            scored["base_severity"]
                .as_str()
                .ok_or_else(|| json!({"error":"bad CVSS vector: severity unavailable"}))?
                .to_ascii_lowercase()
        };
        let normalized = scored["normalized_vector"]
            .as_str()
            .ok_or_else(|| json!({"error":"bad CVSS vector: normalized vector unavailable"}))?;
        Ok(Self {
            finding_id: read("finding_id"),
            poc_command: read("poc_command"),
            success_patterns,
            negative_command: read("negative_command"),
            negative_patterns,
            cvss: normalized.into(),
            cvss_score,
            severity,
        })
    }
}

fn strict_base_metric(part: &str) -> bool {
    let Some((key, value)) = part.split_once(':') else {
        return false;
    };
    let choices = match key {
        "AV" => "NALP",
        "AC" => "LH",
        "PR" => "NLH",
        "UI" => "NR",
        "S" => "UC",
        "C" | "I" | "A" => "HLN",
        _ => return false,
    };
    value.len() == 1 && choices.contains(value)
}

fn patterns(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn workspace(state: &Value, exact_work_root: bool) -> Result<String, String> {
    let raw = state.get("workspace_path").and_then(Value::as_str);
    if exact_work_root {
        WorkGraphScope::require_workspace(raw)?;
    }
    let normalized = normalize_workspace(raw);
    if raw.is_some_and(|path| {
        (normalized == "/workspace" && path.trim() != "/workspace")
            || path.split('/').any(|part| part == "." || part == "..")
    }) {
        return Err("Invalid sandbox workspace path".into());
    }
    Ok(normalized)
}

#[derive(Debug)]
struct CommandResult {
    stdout: String,
    stderr: String,
    code: i64,
}

fn completion_code(output: &str) -> Option<i64> {
    static COMPLETE: OnceLock<Regex> = OnceLock::new();
    let complete = COMPLETE.get_or_init(|| {
        Regex::new(r"(?:^|\n)\[DCPTN_COMPLETE exit=(\d{1,3})\]\s*\z")
            .expect("static completion pattern")
    });
    complete
        .captures(output)
        .and_then(|matched| matched[1].parse::<i64>().ok())
        .filter(|code| *code <= 255)
}

async fn run_command(
    client: &SandboxDaemonClient,
    command: &str,
    session: &str,
    workspace: &str,
) -> CommandResult {
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(RUNNER_TIMEOUT_SECONDS),
        client.execute_tmux_async(
            command,
            session,
            Some(COMMAND_TIMEOUT_SECONDS),
            false,
            Some(workspace),
        ),
    )
    .await;
    match result {
        Err(_) => CommandResult {
            stdout: String::new(),
            stderr: format!("[POC_TIMEOUT] runner exceeded {RUNNER_TIMEOUT_SECONDS}s"),
            code: -1,
        },
        Ok(Err(error)) => CommandResult {
            stdout: String::new(),
            stderr: format!("[SANDBOX_ERROR] {error}"),
            code: -1,
        },
        Ok(Ok(output)) => {
            let code = completion_code(&output);
            CommandResult {
                code: code.unwrap_or(-1),
                stderr: if code.is_some() {
                    String::new()
                } else {
                    "[POC_INCOMPLETE] terminal command completion is unverified".into()
                },
                stdout: output,
            }
        }
    }
}

fn matched_signals(output: &str, patterns: &[String]) -> Result<Vec<String>, String> {
    let mut matched = Vec::new();
    for pattern in patterns {
        let found = match RegexBuilder::new(pattern)
            .case_insensitive(true)
            .dot_matches_new_line(true)
            .backtrack_limit(100_000)
            .seek(false)
            .build()
        {
            Ok(regex) => regex
                .is_match(output)
                .map_err(|error| format!("signal pattern evaluation failed: {error}"))?,
            Err(_) => output
                .to_ascii_lowercase()
                .contains(&pattern.to_ascii_lowercase()),
        };
        if found {
            matched.push(pattern.clone());
        }
    }
    Ok(matched)
}

fn output_hash(stdout: &str, stderr: &str, code: i64) -> String {
    let mut hash = Sha1::new();
    hash.update(stdout.as_bytes());
    hash.update(b"||");
    hash.update(stderr.as_bytes());
    hash.update(format!("||{code}").as_bytes());
    format!("{:x}", hash.finalize())[..16].into()
}

fn excerpt(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[derive(Debug, Serialize)]
struct VerificationOutcome {
    validated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    vuln_id: String,
    summary: String,
    success_signals: Vec<String>,
    negative_signals: Vec<String>,
    stdout_excerpt: String,
    stderr_excerpt: String,
    exit_code: i64,
    negative_exit_code: Option<i64>,
    negative_stdout_excerpt: String,
    negative_stderr_excerpt: String,
    negative_output_hash: String,
    cvss: String,
    cvss_score: f64,
    severity: String,
    output_hash: String,
    duration_seconds: f64,
}

struct SessionCleanup {
    client: Arc<SandboxDaemonClient>,
    runtime: tokio::runtime::Handle,
    session: String,
    workspace: String,
    armed: bool,
}

impl SessionCleanup {
    fn new(client: Arc<SandboxDaemonClient>, workspace: &str) -> Self {
        Self {
            client,
            runtime: tokio::runtime::Handle::current(),
            session: format!("poc-{}", Uuid::new_v4().simple()),
            workspace: workspace.into(),
            armed: true,
        }
    }

    fn session(&self) -> &str {
        &self.session
    }

    async fn close(&mut self) -> Result<(), String> {
        let result = self
            .client
            .kill_session(&self.session, Some(&self.workspace))
            .await;
        if result.is_ok() {
            self.armed = false;
        }
        result
    }
}

impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let client = self.client.clone();
        let session = self.session.clone();
        let workspace = self.workspace.clone();
        self.runtime.spawn(async move {
            if let Err(error) = client.kill_session(&session, Some(&workspace)).await {
                eprintln!("workspace verifier could not close canceled sandbox session: {error}");
            }
        });
    }
}

async fn verify(
    client: Arc<SandboxDaemonClient>,
    workspace: &str,
    request: VerificationRequest,
) -> VerificationOutcome {
    let mut cleanup = SessionCleanup::new(client.clone(), workspace);
    let started = Instant::now();
    let positive = run_command(&client, &request.poc_command, cleanup.session(), workspace).await;
    let duration_seconds = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    let negative = if positive.code < 0 {
        None
    } else {
        Some(
            run_command(
                &client,
                &request.negative_command,
                cleanup.session(),
                workspace,
            )
            .await,
        )
    };
    let cleanup_result = cleanup.close().await;
    let positive_blob = format!("{}\n{}", positive.stdout, positive.stderr);
    let negative_blob = negative
        .as_ref()
        .map(|result| format!("{}\n{}", result.stdout, result.stderr));
    let signals = (|| -> Result<_, String> {
        let Some(negative_blob) = negative_blob.as_deref() else {
            return Ok((Vec::new(), Vec::new(), Vec::new()));
        };
        Ok((
            matched_signals(&positive_blob, &request.success_patterns)?,
            matched_signals(negative_blob, &request.negative_patterns)?,
            matched_signals(negative_blob, &request.success_patterns)?,
        ))
    })();
    let mut errors = Vec::new();
    let (mut success, negative_hits, baseline_success) = match signals {
        Ok(signals) => signals,
        Err(error) => {
            errors.push(error);
            (Vec::new(), Vec::new(), Vec::new())
        }
    };
    if let Err(error) = cleanup_result {
        errors.push(format!("sandbox session cleanup failed: {error}"));
    }
    if !baseline_success.is_empty() {
        success.clear();
    }
    let validated = errors.is_empty()
        && positive.code == 0
        && !success.is_empty()
        && negative.as_ref().is_some_and(|result| result.code == 0)
        && !negative_hits.is_empty();
    VerificationOutcome {
        validated,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        vuln_id: request.finding_id,
        summary: format!(
            "{} success signals, {} negative hits, neg_ran={}, exit={}, negative_exit={}",
            success.len(),
            negative_hits.len(),
            if negative.is_some() { "True" } else { "False" },
            positive.code,
            negative
                .as_ref()
                .map_or_else(|| "None".into(), |result| result.code.to_string())
        ),
        success_signals: success,
        negative_signals: negative_hits,
        stdout_excerpt: excerpt(&positive.stdout, 800),
        stderr_excerpt: excerpt(&positive.stderr, 400),
        exit_code: positive.code,
        negative_exit_code: negative.as_ref().map(|result| result.code),
        negative_stdout_excerpt: negative
            .as_ref()
            .map_or_else(String::new, |result| excerpt(&result.stdout, 800)),
        negative_stderr_excerpt: negative
            .as_ref()
            .map_or_else(String::new, |result| excerpt(&result.stderr, 400)),
        negative_output_hash: negative.as_ref().map_or_else(String::new, |result| {
            output_hash(&result.stdout, &result.stderr, result.code)
        }),
        cvss: request.cvss,
        cvss_score: request.cvss_score,
        severity: request.severity,
        output_hash: output_hash(&positive.stdout, &positive.stderr, positive.code),
        duration_seconds,
    }
}

fn emit_finding_telemetry(state: &Value, outcome: &VerificationOutcome) {
    let sink = crate::event_log::telemetry::get_sink();
    if !sink.enabled() {
        return;
    }
    let session = crate::event_log::telemetry::session_for_state(state);
    sink.record_finding(crate::event_log::telemetry::FindingSignal {
        severity: Some(&outcome.severity),
        cwe: None,
        mitre: None,
        phase: None,
        confidence: Some(if outcome.validated {
            "validated"
        } else {
            "rejected"
        }),
        detected: None,
        agent: None,
        session_id: Some(&session),
        finding_ref: Some(&outcome.vuln_id),
        tool: Some("validate_workspace_finding"),
    });
}

fn tool_with_resolver(client: ClientResolver, exact_work_root: bool) -> ToolRef {
    tool_fn(
        "validate_workspace_finding",
        "Run a PoC and a mandatory baseline control in the admitted sandbox. A finding validates only when both commands complete with matching, distinct signals.",
        json!({"type":"object","properties":{
            "finding_id":{"type":"string"},
            "poc_command":{"type":"string"},
            "success_patterns":{"type":"string"},
            "negative_command":{"type":"string"},
            "negative_patterns":{"type":"string"},
            "cvss_vector":{"type":"string"}
        },"required":["finding_id","poc_command","success_patterns","negative_command","negative_patterns","cvss_vector"]}),
        move |args, runtime| {
            let client = client.clone();
            async move {
                let value = match VerificationRequest::parse(&args) {
                    Err(error) => error,
                    Ok(request) => match workspace(&runtime.state, exact_work_root) {
                        Err(error) => json!({"error":error}),
                        Ok(workspace) => match client(workspace.clone()).await {
                            Err(error) => json!({"error":format!("sandbox unavailable: {error}")}),
                            Ok(client) => {
                                let outcome = verify(client, &workspace, request).await;
                                emit_finding_telemetry(&runtime.state, &outcome);
                                serde_json::to_value(outcome)
                                    .map_err(|error| Fail::Py("RuntimeError", error.to_string()))?
                            }
                        },
                    },
                };
                serde_json::to_string(&value)
                    .map_err(|error| Fail::Py("RuntimeError", error.to_string()))
            }
        },
    )
    .into_ref()
}

pub fn admitted_tool(resolver: Arc<LocalBindingResolver>) -> ToolRef {
    let client: ClientResolver = Arc::new(move |workspace| {
        let resolver = resolver.clone();
        Box::pin(async move { Ok(resolver.resolve(&workspace).await?.daemon.clone()) })
    });
    tool_with_resolver(client, false)
}

pub(crate) fn work_verification_tool(scope: WorkGraphScope) -> ToolRef {
    let client: ClientResolver = Arc::new(move |workspace| {
        let scope = scope.clone();
        Box::pin(async move { scope.daemon_for_workspace(&workspace) })
    });
    tool_with_resolver(client, true)
}

#[cfg(test)]
mod tests;
