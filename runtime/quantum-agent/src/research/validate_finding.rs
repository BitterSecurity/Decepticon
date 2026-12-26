//! Unattached Quantum port of Python `validate_finding`.
//!
//! Role inventories do not register this tool. Callers inject a sandbox
//! resolver and an engagement graph store.

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use fancy_regex::RegexBuilder;
use neo4rs::{BoltType, ConfigBuilder, Graph, Row, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::{Mutex, OnceCell};

use super::kg_candidate::engagement;
use super::kg_record::legacy_id;
use crate::sandbox::client::{SandboxDaemonClient, normalize_workspace};
use crate::sandbox::local::LocalBindingResolver;

const RUNNER_TIMEOUT_SECONDS: f64 = 120.0;
const COMMAND_TIMEOUT_SECONDS: i64 = 60;
const POC_SESSION: &str = "poc";
const POC_ERR_TIMEOUT: &str = "[POC_TIMEOUT]";
const POC_ERR_INCOMPLETE: &str = "[POC_INCOMPLETE]";
const POC_ERR_SANDBOX: &str = "[SANDBOX_ERROR]";
const BASE_METRICS: [&str; 8] = ["AV", "AC", "PR", "UI", "S", "C", "I", "A"];
static GRAPH_LOCK: Mutex<()> = Mutex::const_new(());

type ClientResolver =
    Arc<dyn Fn(String) -> Fut<'static, Result<Arc<SandboxDaemonClient>, String>> + Send + Sync>;
type CommandRunner = Arc<dyn Fn(String) -> Fut<'static, CommandResult> + Send + Sync>;

#[derive(Clone, Debug)]
struct CommandResult {
    stdout: String,
    stderr: String,
    code: i64,
}

#[derive(Clone, Debug, PartialEq)]
struct CvssVector {
    av: char,
    ac: char,
    pr: char,
    ui: char,
    scope: char,
    c: char,
    i: char,
    a: char,
}

#[derive(Clone, Debug)]
struct PocResult {
    validated: bool,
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
    cvss: Option<String>,
    cvss_score: Option<f64>,
    severity: Option<String>,
    output_hash: String,
    duration_seconds: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphNode {
    pub id: String,
    pub kind: String,
    pub key: String,
    pub label: String,
    pub props: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphEdge {
    pub id: String,
    pub src: String,
    pub dst: String,
    pub kind: String,
}

pub(crate) trait GraphStore: Send + Sync {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>>;
    fn lookup<'a>(
        &'a self,
        engagement: &'a str,
        vuln_id: &'a str,
    ) -> Fut<'a, Result<Option<GraphNode>, String>>;
    fn persist<'a>(
        &'a self,
        engagement: &'a str,
        vuln: &'a GraphNode,
        finding: GraphNode,
        edges: Vec<GraphEdge>,
    ) -> Fut<'a, Result<(), String>>;
}

trait FindingTelemetry: Send + Sync {
    fn record_finding(
        &self,
        severity: Option<&str>,
        cwe: Option<&[String]>,
        mitre: Option<&[String]>,
        confidence: &str,
        state: &Value,
    );
}

struct SinkTelemetry;

impl FindingTelemetry for SinkTelemetry {
    fn record_finding(
        &self,
        severity: Option<&str>,
        cwe: Option<&[String]>,
        mitre: Option<&[String]>,
        confidence: &str,
        state: &Value,
    ) {
        let sink = crate::event_log::telemetry::get_sink();
        let session = crate::event_log::telemetry::session_for_state(state);
        sink.record_finding(crate::event_log::telemetry::FindingSignal {
            severity,
            cwe,
            mitre,
            phase: None,
            confidence: Some(confidence),
            detected: None,
            agent: None,
            session_id: Some(&session),
        });
    }
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn split_patterns(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn excerpt(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn output_hash(stdout: &str, stderr: &str, code: i64) -> String {
    let mut hash = Sha1::new();
    hash.update(stdout.as_bytes());
    hash.update(b"||");
    hash.update(stderr.as_bytes());
    hash.update(format!("||{code}").as_bytes());
    format!("{:x}", hash.finalize())[..16].into()
}

fn edge_id(src: &str, kind: &str, dst: &str) -> String {
    let digest = Sha1::digest(format!("{src}->{kind}->{dst}::").as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn metric_choices(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "AV" => "NALP",
        "AC" => "LH",
        "PR" => "NLH",
        "UI" => "NR",
        "S" => "UC",
        "C" | "I" | "A" => "HLN",
        _ => return None,
    })
}

fn enum_name(kind: &str) -> &'static str {
    match kind {
        "AV" => "AV",
        "AC" => "AC",
        "PR" => "PR",
        "UI" => "UI",
        "S" => "Scope",
        "C" | "I" | "A" => "Impact",
        _ => "CVSS",
    }
}

fn parse_cvss_vector(vector: &str) -> Result<CvssVector, String> {
    if !vector.starts_with("CVSS:3.1/") {
        return Err("CVSS vector must start with 'CVSS:3.1/'".into());
    }
    let mut metrics = Map::new();
    for segment in vector["CVSS:3.1/".len()..].split('/') {
        let (key, separator, value) = match segment.split_once(':') {
            Some((key, value)) => (key, true, value),
            None => (segment, false, ""),
        };
        if !separator || key.is_empty() || value.is_empty() {
            return Err(format!("invalid CVSS metric '{segment}'"));
        }
        if metrics.contains_key(key) {
            return Err(format!("duplicate CVSS metric '{key}'"));
        }
        metrics.insert(key.to_owned(), json!(value));
    }
    let mut unexpected: Vec<_> = metrics
        .keys()
        .filter(|key| !BASE_METRICS.contains(&key.as_str()))
        .cloned()
        .collect();
    if !unexpected.is_empty() {
        unexpected.sort();
        return Err(format!(
            "unsupported CVSS metrics: {}",
            unexpected.join(", ")
        ));
    }
    let mut missing: Vec<_> = BASE_METRICS
        .iter()
        .copied()
        .filter(|key| !metrics.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(format!("missing CVSS metrics: {}", missing.join(", ")));
    }
    let read = |key: &str| metrics[key].as_str().unwrap_or_default().to_owned();
    for key in BASE_METRICS {
        let value = read(key);
        let allowed = metric_choices(key).expect("base metric");
        if value.len() != 1 || !allowed.contains(&value) {
            return Err(format!("'{value}' is not a valid {}", enum_name(key)));
        }
    }
    Ok(CvssVector {
        av: read("AV").chars().next().unwrap(),
        ac: read("AC").chars().next().unwrap(),
        pr: read("PR").chars().next().unwrap(),
        ui: read("UI").chars().next().unwrap(),
        scope: read("S").chars().next().unwrap(),
        c: read("C").chars().next().unwrap(),
        i: read("I").chars().next().unwrap(),
        a: read("A").chars().next().unwrap(),
    })
}

impl CvssVector {
    fn to_vector_string(&self) -> String {
        format!(
            "CVSS:3.1/AV:{}/AC:{}/PR:{}/UI:{}/S:{}/C:{}/I:{}/A:{}",
            self.av, self.ac, self.pr, self.ui, self.scope, self.c, self.i, self.a
        )
    }

    fn impact_weight(value: char) -> f64 {
        match value {
            'H' => 0.56,
            'L' => 0.22,
            _ => 0.0,
        }
    }

    fn base_score(&self) -> f64 {
        let iss = 1.0
            - (1.0 - Self::impact_weight(self.c))
                * (1.0 - Self::impact_weight(self.i))
                * (1.0 - Self::impact_weight(self.a));
        let changed = self.scope == 'C';
        let impact = if changed {
            7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powi(15)
        } else {
            6.42 * iss
        };
        let av = match self.av {
            'N' => 0.85,
            'A' => 0.62,
            'L' => 0.55,
            _ => 0.2,
        };
        let ac = if self.ac == 'L' { 0.77 } else { 0.44 };
        let ui = if self.ui == 'N' { 0.85 } else { 0.62 };
        let pr = match (self.pr, changed) {
            ('N', _) => 0.85,
            ('L', true) => 0.68,
            ('L', false) => 0.62,
            (_, true) => 0.5,
            _ => 0.27,
        };
        let exploitability = 8.22 * av * ac * pr * ui;
        if impact <= 0.0 {
            return 0.0;
        }
        let base = if changed {
            (1.08 * (impact + exploitability)).min(10.0)
        } else {
            (impact + exploitability).min(10.0)
        };
        (base * 10.0).ceil() / 10.0
    }

    fn severity(&self) -> &'static str {
        let score = self.base_score();
        if score >= 9.0 {
            "critical"
        } else if score >= 7.0 {
            "high"
        } else if score >= 4.0 {
            "medium"
        } else if score > 0.0 {
            "low"
        } else {
            "info"
        }
    }
}

fn python_regex_unsupported(pattern: &str) -> bool {
    pattern.contains("\\p{") || pattern.contains("\\P{")
}

fn fold_python_ignorecase(input: &str) -> String {
    input
        .chars()
        .map(|character| match character {
            'İ' | 'ı' => 'i',
            'K' => 'k',
            other => other,
        })
        .collect()
}

fn regex_hits(pattern: &str, blob: &str) -> Result<bool, ()> {
    if let Ok(regex) = regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .build()
    {
        return Ok(regex.is_match(blob));
    }
    let regex = RegexBuilder::new(pattern)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .backtrack_limit(100_000)
        .seek(false)
        .build()
        .map_err(|_| ())?;
    regex.is_match(blob).map_err(|_| ())
}

fn pattern_matches(blob: &str, pattern: &str) -> bool {
    if python_regex_unsupported(pattern) {
        return blob.to_lowercase().contains(&pattern.to_lowercase());
    }
    let folded_pattern = fold_python_ignorecase(pattern);
    let folded_blob = fold_python_ignorecase(blob);
    match regex_hits(&folded_pattern, &folded_blob) {
        Ok(true) => true,
        Ok(false) => folded_blob
            .strip_suffix('\n')
            .filter(|trimmed| !trimmed.ends_with('\n'))
            .is_some_and(|trimmed| regex_hits(&folded_pattern, trimmed).unwrap_or(false)),
        Err(()) => blob.to_lowercase().contains(&pattern.to_lowercase()),
    }
}

fn match_signals(blob: &str, patterns: &[String]) -> Vec<String> {
    let mut matched = Vec::new();
    for pattern in patterns {
        if pattern_matches(blob, pattern) {
            matched.push(pattern.clone());
        }
    }
    matched
}

fn python_sandbox_crash_type(error: &str) -> &'static str {
    if error == "boom" {
        "RuntimeError"
    } else if error == "refused"
        || error.contains("Connection refused")
        || error.contains("connection refused")
        || error.starts_with("ConnectError")
    {
        "ConnectError"
    } else if error.starts_with("ConnectTimeout") {
        "ConnectTimeout"
    } else {
        "SandboxError"
    }
}

fn completion_code(output: &str) -> Option<i64> {
    static COMPLETE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let complete = COMPLETE.get_or_init(|| {
        Regex::new(r"(?:^|\n)\[DCPTN_COMPLETE exit=(\d{1,3})\]\s*\z")
            .expect("static completion pattern")
    });
    complete
        .captures(output)
        .and_then(|matched| matched[1].parse::<i64>().ok())
        .filter(|code| *code <= 255)
}

async fn sandbox_runner(
    client: &SandboxDaemonClient,
    command: &str,
    workspace: &str,
) -> CommandResult {
    let result = tokio::time::timeout(
        std::time::Duration::from_secs_f64(RUNNER_TIMEOUT_SECONDS),
        client.execute_tmux_async(
            command,
            POC_SESSION,
            Some(COMMAND_TIMEOUT_SECONDS),
            false,
            Some(workspace),
        ),
    )
    .await;
    match result {
        Err(_) => CommandResult {
            stdout: String::new(),
            stderr: format!(
                "{POC_ERR_TIMEOUT} runner exceeded {:.1}s",
                RUNNER_TIMEOUT_SECONDS
            ),
            code: -1,
        },
        Ok(Err(error)) => CommandResult {
            stdout: String::new(),
            stderr: format!(
                "{POC_ERR_SANDBOX} {}: {error}",
                python_sandbox_crash_type(&error)
            ),
            code: -1,
        },
        Ok(Ok(output)) => {
            let code = completion_code(&output);
            CommandResult {
                code: code.unwrap_or(-1),
                stderr: if code.is_some() {
                    String::new()
                } else {
                    format!("{POC_ERR_INCOMPLETE} terminal command completion is unverified")
                },
                stdout: output,
            }
        }
    }
}

fn string_list(props: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    let values = match props.get(key) {
        Some(Value::Array(values)) => values,
        _ => return None,
    };
    let items: Vec<String> = values
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    (!items.is_empty()).then_some(items)
}

fn finding_from_result(result: &PocResult, vuln: &GraphNode) -> (GraphNode, Vec<GraphEdge>) {
    let key = format!("finding::{}", result.output_hash);
    let id = legacy_id("Finding", &key);
    let label_src: String = vuln.label.chars().take(80).collect();
    let label = if result.validated {
        format!("validated: {label_src}")
    } else {
        format!("rejected: {label_src}")
    };
    let mut props = Map::new();
    props.insert("validated".into(), json!(result.validated));
    props.insert("vuln_id".into(), json!(result.vuln_id));
    props.insert("summary".into(), json!(result.summary));
    props.insert(
        "stdout_excerpt".into(),
        json!(excerpt(&result.stdout_excerpt, 400)),
    );
    props.insert("exit_code".into(), json!(result.exit_code));
    props.insert(
        "negative_exit_code".into(),
        json!(result.negative_exit_code),
    );
    props.insert(
        "negative_stdout_excerpt".into(),
        json!(excerpt(&result.negative_stdout_excerpt, 400)),
    );
    props.insert(
        "negative_stderr_excerpt".into(),
        json!(excerpt(&result.negative_stderr_excerpt, 400)),
    );
    props.insert(
        "negative_output_hash".into(),
        json!(result.negative_output_hash),
    );
    props.insert("cvss_score".into(), json!(result.cvss_score));
    let finding = GraphNode {
        id: id.clone(),
        kind: "Finding".into(),
        key,
        label,
        props,
    };
    let edges = ["VALIDATES", "MAPS_TO"]
        .into_iter()
        .map(|kind| GraphEdge {
            id: edge_id(&id, kind, &vuln.id),
            src: id.clone(),
            dst: vuln.id.clone(),
            kind: kind.into(),
        })
        .collect();
    (finding, edges)
}

fn apply_vuln_update(vuln: &mut GraphNode, result: &PocResult, now: f64) {
    vuln.props
        .insert("validated".into(), json!(result.validated));
    vuln.props.insert("validated_at".into(), json!(now));
    vuln.props
        .insert("output_hash".into(), json!(result.output_hash));
    if let Some(severity) = &result.severity {
        vuln.props.insert("severity".into(), json!(severity));
    }
    if let Some(score) = result.cvss_score {
        vuln.props.insert("cvss_score".into(), json!(score));
        vuln.props.insert("cvss_vector".into(), json!(result.cvss));
    }
}

async fn validate_poc(
    vuln_id: &str,
    poc_command: &str,
    success_patterns: &[String],
    runner: CommandRunner,
    negative_command: &str,
    negative_patterns: &[String],
    cvss: Option<&CvssVector>,
) -> PocResult {
    let start = Instant::now();
    let positive = runner(poc_command.to_owned()).await;
    let duration_seconds = (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    let combined = format!("{}\n{}", positive.stdout, positive.stderr);
    let mut success = match_signals(&combined, success_patterns);

    let mut neg_hits = Vec::new();
    let mut n_out = String::new();
    let mut n_err = String::new();
    let mut n_code = None;
    let neg_ran = !negative_command.is_empty() && !negative_patterns.is_empty();
    if neg_ran {
        let negative = runner(negative_command.to_owned()).await;
        n_out = negative.stdout;
        n_err = negative.stderr;
        n_code = Some(negative.code);
        let n_combined = format!("{n_out}\n{n_err}");
        neg_hits = match_signals(&n_combined, negative_patterns);
        if !match_signals(&n_combined, success_patterns).is_empty() {
            success.clear();
        }
    }

    let validated = positive.code == 0
        && !success.is_empty()
        && (!neg_ran || (n_code == Some(0) && !neg_hits.is_empty()));
    let summary = format!(
        "{} success signals, {} negative hits, neg_ran={}, exit={}, negative_exit={}",
        success.len(),
        neg_hits.len(),
        if neg_ran { "True" } else { "False" },
        positive.code,
        n_code.map_or_else(|| "None".into(), |code| code.to_string())
    );
    PocResult {
        validated,
        vuln_id: vuln_id.to_owned(),
        summary,
        success_signals: success,
        negative_signals: neg_hits,
        stdout_excerpt: excerpt(&positive.stdout, 1600),
        stderr_excerpt: excerpt(&positive.stderr, 800),
        exit_code: positive.code,
        negative_exit_code: n_code,
        negative_stdout_excerpt: excerpt(&n_out, 1600),
        negative_stderr_excerpt: excerpt(&n_err, 800),
        negative_output_hash: n_code
            .map(|code| output_hash(&n_out, &n_err, code))
            .unwrap_or_default(),
        cvss: cvss.map(CvssVector::to_vector_string),
        cvss_score: cvss.map(CvssVector::base_score),
        severity: cvss.map(|vector| vector.severity().to_owned()),
        output_hash: output_hash(&positive.stdout, &positive.stderr, positive.code),
        duration_seconds,
    }
}

impl PocResult {
    fn to_dict(&self) -> Value {
        json!({
            "validated": self.validated,
            "vuln_id": self.vuln_id,
            "summary": self.summary,
            "success_signals": self.success_signals,
            "negative_signals": self.negative_signals,
            "stdout_excerpt": excerpt(&self.stdout_excerpt, 800),
            "stderr_excerpt": excerpt(&self.stderr_excerpt, 400),
            "exit_code": self.exit_code,
            "negative_exit_code": self.negative_exit_code,
            "negative_stdout_excerpt": excerpt(&self.negative_stdout_excerpt, 800),
            "negative_stderr_excerpt": excerpt(&self.negative_stderr_excerpt, 400),
            "negative_output_hash": self.negative_output_hash,
            "cvss": self.cvss,
            "cvss_score": self.cvss_score,
            "severity": self.severity,
            "output_hash": self.output_hash,
            "duration_seconds": self.duration_seconds,
        })
    }
}

fn required_string<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, Value> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| json!({"error": format!("{name} must be a string")}))
}

fn optional_string<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, Value> {
    match args.get(name) {
        None => Ok(""),
        Some(value) => value
            .as_str()
            .ok_or_else(|| json!({"error": format!("{name} must be a string")})),
    }
}

fn graph_fail(error: String) -> Fail {
    if error.starts_with("KGStore missing required env vars") {
        Fail::Py("KGStoreConfigError", error)
    } else {
        Fail::Py("KGStoreUnavailableError", error)
    }
}

async fn persist_if_present(
    store: &dyn GraphStore,
    telemetry: &dyn FindingTelemetry,
    engagement: &str,
    result: &PocResult,
    state: &Value,
) -> Result<(), String> {
    let Some(mut vuln) = store.lookup(engagement, &result.vuln_id).await? else {
        return Ok(());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0);
    apply_vuln_update(&mut vuln, result, now);
    let cwe = string_list(&vuln.props, "cwe");
    let mitre = string_list(&vuln.props, "mitre");
    let (finding, edges) = finding_from_result(result, &vuln);
    store.persist(engagement, &vuln, finding, edges).await?;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        telemetry.record_finding(
            result.severity.as_deref(),
            cwe.as_deref(),
            mitre.as_deref(),
            if result.validated {
                "validated"
            } else {
                "rejected"
            },
            state,
        );
    }));
    Ok(())
}

async fn run_tool(
    args: Map<String, Value>,
    state: Value,
    sandbox: Option<Arc<SandboxDaemonClient>>,
    store: Arc<dyn GraphStore>,
    telemetry: Arc<dyn FindingTelemetry>,
    workspace: String,
) -> Result<String, Fail> {
    let Some(client) = sandbox else {
        return Ok(python_json(
            &json!({"error":"HTTPTransportSandbox not initialized"}),
        ));
    };
    let vuln_id = match required_string(&args, "vuln_id") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let poc_command = match required_string(&args, "poc_command") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let success_patterns = match required_string(&args, "success_patterns") {
        Ok(value) => split_patterns(value),
        Err(error) => return Ok(python_json(&error)),
    };
    let negative_command = match optional_string(&args, "negative_command") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let negative_patterns_raw = match optional_string(&args, "negative_patterns") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let cvss_vector = match optional_string(&args, "cvss_vector") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let cvss = if cvss_vector.is_empty() {
        None
    } else {
        match parse_cvss_vector(&cvss_vector) {
            Ok(parsed) => Some(parsed),
            Err(error) => {
                return Ok(python_json(
                    &json!({"error": format!("bad CVSS vector: {error}")}),
                ));
            }
        }
    };

    let _guard = GRAPH_LOCK.lock().await;
    store.ready().await.map_err(graph_fail)?;
    let engagement =
        engagement(&state).map_err(|error| Fail::Py("ValueError", error.to_owned()))?;

    let runner_client = client.clone();
    let runner_workspace = workspace.clone();
    let runner: CommandRunner = Arc::new(move |command| {
        let client = runner_client.clone();
        let workspace = runner_workspace.clone();
        Box::pin(async move { sandbox_runner(&client, &command, &workspace).await })
    });
    let negative_patterns = if negative_patterns_raw.is_empty() {
        Vec::new()
    } else {
        split_patterns(&negative_patterns_raw)
    };
    let result = validate_poc(
        &vuln_id,
        &poc_command,
        &success_patterns,
        runner,
        &negative_command,
        &negative_patterns,
        cvss.as_ref(),
    )
    .await;
    persist_if_present(
        store.as_ref(),
        telemetry.as_ref(),
        engagement,
        &result,
        &state,
    )
    .await
    .map_err(graph_fail)?;
    Ok(python_json(&result.to_dict()))
}

fn tool_with(
    resolver: Option<ClientResolver>,
    store: Arc<dyn GraphStore>,
    telemetry: Arc<dyn FindingTelemetry>,
) -> ToolRef {
    tool_fn(
        "validate_finding",
        "Run a PoC inside the sandbox and mark the vuln validated on hit.",
        json!({"type":"object","properties":{
            "vuln_id":{"type":"string"},
            "poc_command":{"type":"string"},
            "success_patterns":{"type":"string"},
            "negative_command":{"type":"string","default":""},
            "negative_patterns":{"type":"string","default":""},
            "cvss_vector":{"type":"string","default":""}
        },"required":["vuln_id","poc_command","success_patterns"]}),
        move |args, runtime| {
            let resolver = resolver.clone();
            let store = store.clone();
            let telemetry = telemetry.clone();
            async move {
                let workspace = normalize_workspace(
                    runtime.state.get("workspace_path").and_then(Value::as_str),
                );
                let sandbox = match resolver {
                    Some(resolver) => resolver(workspace.clone()).await.ok(),
                    None => None,
                };
                let text = run_tool(
                    args,
                    runtime.state.clone(),
                    sandbox,
                    store,
                    telemetry,
                    workspace,
                )
                .await?;
                Ok::<_, Fail>(Value::String(text))
            }
        },
    )
    .into_ref()
}

/// Unattached production constructor. Sandbox stays uninitialized until a
/// caller supplies an admitted resolver.
pub fn tool() -> ToolRef {
    tool_with(
        None,
        Arc::new(Neo4jGraphStore::default()),
        Arc::new(SinkTelemetry),
    )
}

/// Same tool bound to an admitted local sandbox resolver. Still unattached.
pub fn admitted_tool(resolver: Arc<LocalBindingResolver>) -> ToolRef {
    let client: ClientResolver = Arc::new(move |workspace| {
        let resolver = resolver.clone();
        Box::pin(async move { Ok(resolver.resolve(&workspace).await?.daemon.clone()) })
    });
    tool_with(
        Some(client),
        Arc::new(Neo4jGraphStore::default()),
        Arc::new(SinkTelemetry),
    )
}

#[derive(Default)]
struct Neo4jGraphStore {
    graph: OnceCell<Graph>,
}

impl Neo4jGraphStore {
    async fn graph(&self) -> Result<&Graph, String> {
        self.graph
            .get_or_try_init(|| async {
                let required = |key: &str| {
                    std::env::var(key)
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or(())
                };
                let mut missing = Vec::new();
                let uri = required("DECEPTICON_NEO4J_URI").unwrap_or_default();
                let user = required("DECEPTICON_NEO4J_USER").unwrap_or_default();
                let password = required("DECEPTICON_NEO4J_PASSWORD").unwrap_or_default();
                if uri.is_empty() {
                    missing.push("DECEPTICON_NEO4J_URI");
                }
                if user.is_empty() {
                    missing.push("DECEPTICON_NEO4J_USER");
                }
                if password.is_empty() {
                    missing.push("DECEPTICON_NEO4J_PASSWORD");
                }
                if !missing.is_empty() {
                    return Err(format!(
                        "KGStore missing required env vars: {}",
                        missing.join(", ")
                    ));
                }
                let config = ConfigBuilder::default()
                    .uri(uri)
                    .user(user)
                    .password(password)
                    .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| "neo4j".into()))
                    .build()
                    .map_err(|error| error.to_string())?;
                Graph::connect(config)
                    .await
                    .map_err(|error| format!("failed to open Neo4j driver at connection: {error}"))
            })
            .await
    }
}

async fn rows(graph: &Graph, statement: neo4rs::Query) -> Result<Vec<Row>, String> {
    let mut stream = graph
        .execute(statement)
        .await
        .map_err(|error| error.to_string())?;
    let mut result = Vec::new();
    while let Some(row) = stream.next().await.map_err(|error| error.to_string())? {
        result.push(row);
    }
    Ok(result)
}

fn field<T: serde::de::DeserializeOwned>(row: &Row, key: &str) -> Result<T, String> {
    row.get(key).map_err(|error| format!("KG {key}: {error}"))
}

impl GraphStore for Neo4jGraphStore {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
        Box::pin(async move { self.graph().await.map(|_| ()) })
    }

    fn lookup<'a>(
        &'a self,
        engagement: &'a str,
        vuln_id: &'a str,
    ) -> Fut<'a, Result<Option<GraphNode>, String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            for row in rows(
                graph,
                query(
                    "MATCH (n) WHERE n.engagement = $engagement \
                     RETURN head(labels(n)) AS kind, n.key AS key, n._legacy_id AS id, \
                            n.label AS label, properties(n) AS props",
                )
                .param("engagement", engagement),
            )
            .await?
            {
                let kind: String = field(&row, "kind")?;
                let key: String = field(&row, "key")?;
                let stored: Option<String> = field(&row, "id")?;
                let id = stored
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&kind, &key));
                if id != vuln_id {
                    continue;
                }
                let label: String = field(&row, "label").unwrap_or_else(|_| key.clone());
                let mut props: Value = field(&row, "props")?;
                let map = props
                    .as_object_mut()
                    .ok_or("KG node properties were not an object")?;
                for reserved in [
                    "engagement",
                    "label",
                    "firstseen",
                    "lastupdated",
                    "created_by",
                    "source_episode_id",
                    "_legacy_id",
                    "key",
                ] {
                    map.remove(reserved);
                }
                return Ok(Some(GraphNode {
                    id,
                    kind,
                    key,
                    label,
                    props: map.clone(),
                }));
            }
            Ok(None)
        })
    }

    fn persist<'a>(
        &'a self,
        engagement: &'a str,
        vuln: &'a GraphNode,
        finding: GraphNode,
        edges: Vec<GraphEdge>,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs_f64())
                .unwrap_or(0.0);
            let vuln_props = BoltType::try_from(Value::Object(vuln.props.clone()))
                .map_err(|error| error.to_string())?;
            graph
                .run(
                    query(
                        "MATCH (n) WHERE n.engagement = $engagement AND n.key = $key \
                         AND $kind IN labels(n) \
                         SET n += $props, n._legacy_id = $id, n.lastupdated = $now, n.label = $label",
                    )
                    .param("engagement", engagement)
                    .param("key", vuln.key.as_str())
                    .param("kind", vuln.kind.as_str())
                    .param("props", vuln_props)
                    .param("id", vuln.id.as_str())
                    .param("now", now)
                    .param("label", vuln.label.as_str()),
                )
                .await
                .map_err(|error| error.to_string())?;
            let finding_props = BoltType::try_from(Value::Object(finding.props.clone()))
                .map_err(|error| error.to_string())?;
            graph
                .run(
                    query(
                        "MERGE (n:Finding {key: $key, engagement: $engagement}) \
                         ON CREATE SET n.firstseen = $now \
                         SET n.label = $label, n.lastupdated = $now, n.created_by = 'legacy_shim', \
                             n.source_episode_id = 'legacy', n += $props, n._legacy_id = $id",
                    )
                    .param("key", finding.key.as_str())
                    .param("engagement", engagement)
                    .param("now", now)
                    .param("label", finding.label.as_str())
                    .param("props", finding_props)
                    .param("id", finding.id.as_str()),
                )
                .await
                .map_err(|error| error.to_string())?;
            for edge in edges {
                graph
                    .run(
                        query(&format!(
                            "MATCH (s) WHERE s.engagement = $engagement AND s._legacy_id = $src \
                             MATCH (d) WHERE d.engagement = $engagement AND d._legacy_id = $dst \
                             MERGE (s)-[r:{} {{key: $edge_key, engagement: $engagement}}]->(d) \
                             ON CREATE SET r.firstseen = $now, r.lastupdated = $now, r.weight = 1.0, \
                               r.created_by = 'legacy_shim', r.source_episode_id = 'legacy' \
                             ON MATCH SET r.lastupdated = $now, r.weight = 1.0",
                            edge.kind
                        ))
                        .param("engagement", engagement)
                        .param("src", edge.src.as_str())
                        .param("dst", edge.dst.as_str())
                        .param("edge_key", edge.id.as_str())
                        .param("now", now),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
