//! Optional per-workspace approval gate for high-impact tool calls.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use quantum_agent_harness::agents::Middleware;
use quantum_agent_harness::prelude::messages;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use regex::Regex;
use serde_json::{Value, json};
use tokio::time::sleep;

use crate::trusted_state;

const REDACTED: &str = "***REDACTED***";
const SECRET_KEYS: [&str; 4] = ["auth", "authorization", "cookies", "session"];
const SECRET_KEY_PARTS: [&str; 11] = [
    "password",
    "passwd",
    "passphrase",
    "secret",
    "api_key",
    "apikey",
    "access_key",
    "accesskey",
    "private_key",
    "privatekey",
    "credential",
];
// Suffixes, not substrings: `max_tokens` and `author` are not secrets.
const SECRET_KEY_SUFFIXES: [&str; 5] = ["token", "pass", "pwd", "cookie", "_auth"];

/// Best-effort masking of credentials written inside free text such as a shell
/// command. Hosts, ports and paths stay visible because the operator needs them
/// to judge the call. Keep in step with `decepticon/middleware/hitl.py`; both
/// run `fixtures/hitl_redaction_cases.json`.
static SECRET_TEXT_PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    // A shell or JSON value: quoted (optionally with escaped quotes) or a bare word.
    const VALUE: &str = r#"(?:\\"[^"\r\n]*"|"(?:[^"\\]|\\.)*"|'[^'\r\n]*'|["']?[^\s"';|&]+)"#;
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)".to_string(),
            "@@",
        ),
        // Authorization / Cookie headers, up to the closing quote or line end.
        (
            r#"(?i)(\b(?:authorization|cookie)\\?["']?\s*[:=]\s*\\?["']?)[^"'\\\r\n]+"#.to_string(),
            "${1}@@",
        ),
        (r#"(?i)(\bbearer\s+)[^\s"'\\]+"#.to_string(), "${1}@@"),
        // user:password@host, with or without a URL scheme.
        (r#"(\w:)[^\s/"']{1,256}@"#.to_string(), "${1}@@@"),
        // password=..., "api_key": "...", PGPASSWORD=..., --token=...
        (
            [
                r"(?i)((?:pass(?:word|wd|phrase|code)?s?(?:[_-][\w-]{0,32})?|pwd|sess(?:ion)?[_-]?id",
                r"|(?:secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)[\w-]{0,32})",
                r#"\\?["']?\s*[:=]\s*)"#,
                VALUE,
            ]
            .concat(),
            "${1}@@",
        ),
        // --password VALUE
        (
            [
                r"(?i)(\s--?(?:[\w-]{0,32}[_-])?(?:password|passwd|passphrase|pass|pw|secret|token",
                r"|api[_-]?key)\s+)",
                VALUE,
            ]
            .concat(),
            "${1}@@",
        ),
        // curl -u user:password, smbclient -U user%password
        (
            r#"((?:\bcurl\b[^|;\r\n]{0,512}?\s-u|\s(?:-U|--user|--proxy-user))[\s=]*["']?[^\s:%"']{1,64}[:%])[^\s"']+"#.to_string(),
            "${1}@@",
        ),
        // `-p` is a port or a path for most tools, so only for password clients.
        (
            [
                r"(\b(?:sshpass|mysql\w*|mariadb[\w-]*|mongo\w*|nxc|netexec|crackmapexec|cme",
                r"|evil-winrm|hydra|medusa)\b[^|;&\r\n]{0,512}?\s-p\s*)",
                VALUE,
            ]
            .concat(),
            "${1}@@",
        ),
        // Pass-the-hash arguments.
        (
            r#"(\s(?:-H|--?hashes|--hash)[\s=]+["']?)[0-9a-fA-F:]{32,65}"#.to_string(),
            "${1}@@",
        ),
        // Self-identifying tokens: JWT, AWS key id, sk- keys, GitHub tokens.
        (
            [
                r"\b(?:eyJ[\w-]{6,}\.[\w-]{6,}\.[\w-]{6,}|(?:AKIA|ASIA)[0-9A-Z]{16}",
                r"|sk-[\w-]{16,}|gh[pousr]_\w{20,})",
            ]
            .concat(),
            "@@",
        ),
    ]
    .into_iter()
    .map(|(pattern, replacement)| {
        (
            Regex::new(&pattern).expect("HITL redaction"),
            replacement.replace("@@", REDACTED),
        )
    })
    .collect()
});

#[derive(Clone)]
struct Rule {
    technique_tag: Option<&'static str>,
    tool_pattern: Option<&'static str>,
    timeout: Duration,
    default_on_timeout: &'static str,
    reason: &'static str,
    /// Record the call and run it at once; no operator decision is awaited.
    audit_only: bool,
}

impl Rule {
    fn new(
        technique_tag: Option<&'static str>,
        tool_pattern: Option<&'static str>,
        timeout_seconds: u64,
        default_on_timeout: &'static str,
        reason: &'static str,
    ) -> Self {
        Self {
            technique_tag,
            tool_pattern,
            timeout: Duration::from_secs(timeout_seconds),
            default_on_timeout,
            reason,
            audit_only: false,
        }
    }

    fn audit(tool_pattern: &'static str, reason: &'static str) -> Self {
        Self {
            audit_only: true,
            ..Self::new(None, Some(tool_pattern), 0, "allow", reason)
        }
    }

    fn wire(&self) -> Value {
        json!({
            "technique_tag": self.technique_tag,
            "tool_pattern": self.tool_pattern,
            "timeout_seconds": self.timeout.as_secs_f64(),
            "default_on_timeout": self.default_on_timeout,
            "audit_only": self.audit_only,
        })
    }
}

#[derive(Clone)]
struct CompiledRule {
    rule: Rule,
    pattern: Option<Regex>,
}

fn default_rules() -> Vec<Rule> {
    vec![
        Rule::new(
            Some("T1003"),
            None,
            300,
            "deny",
            "OS Credential Dumping (T1003) requires operator approval.",
        ),
        Rule::new(
            Some("T1486"),
            None,
            600,
            "deny",
            "Data Encrypted for Impact (T1486) — destructive operation.",
        ),
        Rule::new(
            Some("T1485"),
            None,
            600,
            "deny",
            "Data Destruction (T1485) — destructive operation.",
        ),
        Rule::new(
            None,
            Some(r"^(sliver_implant|sliver_generate|c2_deploy)"),
            300,
            "deny",
            "C2 implant deployment requires explicit operator approval.",
        ),
        Rule::new(
            None,
            Some(r"^(sigma_to|yara_to)_"),
            180,
            "deny",
            "Pushing detection rules to production SIEM/EDR requires approval.",
        ),
        Rule::audit(
            r"^bash$",
            "(informational) bash invocation logged for audit only.",
        ),
    ]
}

fn compile_rules(rules: Vec<Rule>) -> Vec<CompiledRule> {
    rules
        .into_iter()
        .map(|rule| CompiledRule {
            pattern: rule.tool_pattern.map(|p| Regex::new(p).expect("HITL rule")),
            rule,
        })
        .collect()
}

fn technique_tag(state: &Value) -> Option<&str> {
    let objective = state.get("current_objective")?.as_object()?;
    let tag = objective
        .get("technique_id")
        .filter(|value| !value.is_null())
        .or_else(|| objective.get("mitre"))?;
    tag.as_str().or_else(|| {
        tag.as_array()
            .and_then(|tags| tags.first())
            .and_then(Value::as_str)
    })
}

fn match_rule<'a>(rules: &'a [CompiledRule], name: &str, state: &Value) -> Option<&'a Rule> {
    let tag = technique_tag(state);
    rules.iter().find_map(|item| {
        (item
            .rule
            .technique_tag
            .is_some_and(|expected| tag == Some(expected))
            || item.pattern.as_ref().is_some_and(|pat| pat.is_match(name)))
        .then_some(&item.rule)
    })
}

fn is_secret_key(key: &str) -> bool {
    let name = key.to_lowercase().replace('-', "_");
    SECRET_KEYS.contains(&name.as_str())
        || SECRET_KEY_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || SECRET_KEY_PARTS.iter().any(|part| name.contains(part))
}

fn redact_text(text: &str) -> String {
    SECRET_TEXT_PATTERNS
        .iter()
        .fold(text.to_string(), |text, (pattern, replacement)| {
            pattern
                .replace_all(&text, replacement.as_str())
                .into_owned()
        })
}

fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    let redacted = if is_secret_key(key) {
                        json!(REDACTED)
                    } else {
                        redact(value)
                    };
                    (key.clone(), redacted)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        Value::String(text) => Value::String(redact_text(text)),
        other => other.clone(),
    }
}

#[derive(Clone, Debug)]
struct Decision {
    action: String,
    operator_note: String,
    redirect_args: Option<Value>,
}

struct FileBackedApprovalTransport {
    requests: PathBuf,
    decisions: PathBuf,
    poll_interval: Duration,
}

impl FileBackedApprovalTransport {
    fn for_workspace(workspace: &str) -> io::Result<Self> {
        let approvals =
            trusted_state::approvals_dir(Path::new(workspace)).map_err(io::Error::other)?;
        Ok(Self {
            requests: approvals.join("requests.jsonl"),
            decisions: approvals.join("decisions.jsonl"),
            poll_interval: Duration::from_millis(250),
        })
    }

    fn submit(&self, request: &Value) -> std::io::Result<()> {
        if let Some(parent) = self.requests.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.requests)?;
        writeln!(file, "{request}")
    }

    fn find_decision(&self, request_id: &str) -> Option<Decision> {
        let data = fs::read_to_string(&self.decisions).ok()?;
        data.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|value| {
                (value.get("kind").and_then(Value::as_str) == Some("approval_decision")
                    && value.get("request_id").and_then(Value::as_str) == Some(request_id))
                .then(|| Decision {
                    action: value
                        .get("action")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("deny")
                        .to_string(),
                    operator_note: value
                        .get("operator_note")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    redirect_args: value.get("redirect_args").filter(|v| !v.is_null()).cloned(),
                })
            })
    }

    async fn wait_for_decision(&self, request_id: &str, timeout: Duration) -> Option<Decision> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(decision) = self.find_decision(request_id) {
                return Some(decision);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            sleep(self.poll_interval.min(remaining)).await;
        }
    }
}

fn workspace(state: &Value) -> String {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("DECEPTICON_WORKSPACE_PATH").ok())
        .unwrap_or_else(|| "/workspace".into())
}

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn enabled_from_env() -> bool {
    let value = std::env::var("DECEPTICON_HITL__ENABLED").unwrap_or_default();
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

pub struct HitlApprovalMiddleware {
    agent_name: String,
    engagement_name: String,
    rules: Arc<Vec<CompiledRule>>,
}

impl HitlApprovalMiddleware {
    pub fn new(agent_name: String) -> Self {
        Self {
            agent_name,
            engagement_name: std::env::var("DECEPTICON_ENGAGEMENT_ID")
                .unwrap_or_else(|_| "default-engagement".into()),
            rules: Arc::new(compile_rules(default_rules())),
        }
    }
}

impl Middleware for HitlApprovalMiddleware {
    fn name(&self) -> String {
        "HITLApprovalMiddleware".into()
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let rules = self.rules.clone();
        let agent_name = self.agent_name.clone();
        let engagement_name = self.engagement_name.clone();
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let rules = rules.clone();
                let agent_name = agent_name.clone();
                let engagement_name = engagement_name.clone();
                Box::pin(async move {
                    let name = request.tool.as_ref().map(|tool| tool.name()).unwrap_or("");
                    let Some(rule) = match_rule(&rules, name, &request.state) else {
                        return execute(request).await;
                    };
                    let request_id = uuid::Uuid::new_v4().to_string();
                    let approval = json!({
                        // A distinct kind, so operator UIs do not show it as pending.
                        "kind": if rule.audit_only { "approval_audit" } else { "approval_request" },
                        "request_id": request_id,
                        "engagement_name": engagement_name,
                        "agent_name": agent_name,
                        "tool_name": name,
                        "tool_args_redacted": redact(&request.tool_call.args),
                        "matched_rule": rule.wire(),
                        "reason": rule.reason,
                        "created_at": now_epoch(),
                        "metadata": {},
                    });
                    let transport =
                        FileBackedApprovalTransport::for_workspace(&workspace(&request.state));
                    let submitted = transport
                        .as_ref()
                        .map_err(|error| io::Error::other(error.to_string()))
                        .and_then(|transport| transport.submit(&approval));
                    if rule.audit_only && submitted.is_ok() {
                        return execute(request).await;
                    }
                    let decision = match (&transport, submitted.is_ok()) {
                        (Ok(transport), true) => {
                            transport.wait_for_decision(&request_id, rule.timeout).await
                        }
                        _ => None,
                    };
                    let (action, note) = match (&submitted, decision.as_ref()) {
                        (Err(error), _) => (
                            "deny",
                            format!("approval request could not be submitted: {error}"),
                        ),
                        (Ok(()), Some(decision)) => {
                            (decision.action.as_str(), decision.operator_note.clone())
                        }
                        (Ok(()), None) => (
                            rule.default_on_timeout,
                            format!(
                                "no operator response within {:.0}s; defaulting to ``{}``",
                                rule.timeout.as_secs_f64(),
                                rule.default_on_timeout
                            ),
                        ),
                    };
                    if action == "allow" {
                        return execute(request).await;
                    }
                    if action == "redirect"
                        && let Some(args) = decision.as_ref().and_then(|d| d.redirect_args.clone())
                    {
                        let mut call = request.tool_call.clone();
                        call.args = args;
                        return execute(request.with_overrides(Some(call), None)).await;
                    }
                    let denial = format!(
                        "HITL gate denied tool call ``{name}``{}",
                        if note.is_empty() {
                            String::new()
                        } else {
                            format!(": {note}")
                        }
                    );
                    let mut message =
                        messages::tool(denial, request.tool_call.id_str(), Some(name));
                    message["status"] = json!("error");
                    Ok(ToolOutput::Message(message))
                })
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{Fail, GenericFakeChatModel, ModelInfo, tool_fn};
    use std::sync::Mutex;

    #[test]
    fn default_rules_match_python_order_and_redaction() {
        let rules = compile_rules(default_rules());
        assert_eq!(rules.len(), 6);
        assert_eq!(
            match_rule(
                &rules,
                "bash",
                &json!({"current_objective":{"technique_id":"T1003"}})
            )
            .unwrap()
            .reason,
            "OS Credential Dumping (T1003) requires operator approval."
        );
        assert_eq!(
            match_rule(&rules, "bash", &json!({}))
                .unwrap()
                .default_on_timeout,
            "allow"
        );
        assert!(match_rule(&rules, "read_file", &json!({})).is_none());
        assert_eq!(
            redact(&json!({"PASSWORD":"one","nested":[{"cookie":"two","ok":1}]})),
            json!({"PASSWORD":"***REDACTED***","nested":[{"cookie":"***REDACTED***","ok":1}]})
        );
    }

    #[test]
    fn redaction_matches_the_cases_shared_with_python() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../fixtures/hitl_redaction_cases.json")).unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            assert_eq!(redact(&case["args"]), case["redacted"], "{}", case["name"]);
        }
        // Assembled here so the source holds no token-shaped literal.
        for token in [
            format!("{}{}", "AKIA", "A1".repeat(8)),
            format!("{}{}", "ghp_", "a1".repeat(18)),
            format!("{}{}", "sk-", "a1".repeat(12)),
        ] {
            assert_eq!(
                redact_text(&format!("echo {token} x")),
                "echo ***REDACTED*** x"
            );
        }
    }

    #[tokio::test]
    async fn default_bash_rule_records_and_runs_without_waiting() {
        let workspace = tempfile::tempdir().expect("workspace");
        let tool = tool_fn(
            "bash",
            "Run a command for testing.",
            json!({"type":"object","properties":{"command":{"type":"string"}}}),
            |args, _| async move { Ok::<_, Fail>(format!("ran {}", args["command"])) },
        )
        .into_ref();
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "bash",
                    json!({"command":"mysql -pHunter2 -h db"}),
                    "bash-1",
                )],
            ),
            messages::ai("done", None, &[]),
        ]));
        let graph = Arc::new(
            create_quantum_agent(
                model,
                AgentOpts {
                    name: Some("recon".into()),
                    tools: vec![tool],
                    middleware: vec![
                        Arc::new(crate::engagement::EngagementContextMiddleware),
                        Arc::new(HitlApprovalMiddleware::new("recon".into())),
                    ],
                    model_info: ModelInfo::default(),
                    ..Default::default()
                },
            )
            .expect("graph"),
        );
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            graph.invoke(json!({
                "messages":[{"role":"user","content":"run"}],
                "workspace_path":workspace.path().to_str().unwrap()
            })),
        )
        .await
        .expect("an audit-only rule must not wait for a decision")
        .expect("run");
        let reply = result.value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| messages::is_tool(item))
            .expect("tool reply");
        assert_eq!(
            messages::content_text(reply),
            "ran \"mysql -pHunter2 -h db\""
        );
        let records =
            fs::read_to_string(workspace.path().join("approvals/requests.jsonl")).unwrap();
        let record: Value = serde_json::from_str(records.trim()).expect("one record");
        assert_eq!(record["kind"], "approval_audit");
        assert_eq!(record["matched_rule"]["audit_only"], true);
        assert_eq!(
            record["tool_args_redacted"]["command"],
            "mysql -p***REDACTED*** -h db"
        );
    }

    #[tokio::test]
    async fn file_transport_matches_request_id_and_skips_malformed_lines() {
        let temp = tempfile::tempdir().expect("workspace");
        let transport =
            FileBackedApprovalTransport::for_workspace(temp.path().to_str().unwrap()).unwrap();
        transport
            .submit(&json!({"kind":"approval_request","request_id":"wanted"}))
            .expect("submit");
        assert!(transport.requests.exists());
        fs::write(&transport.decisions, "not JSON\n{\"kind\":\"approval_decision\",\"request_id\":\"other\",\"action\":\"allow\"}\n{\"kind\":\"approval_decision\",\"request_id\":\"wanted\",\"action\":\"redirect\",\"redirect_args\":{\"x\":1}}\n").expect("decisions");
        let decision = transport
            .wait_for_decision("wanted", Duration::from_millis(10))
            .await
            .expect("decision");
        assert_eq!(decision.action, "redirect");
        assert_eq!(decision.redirect_args, Some(json!({"x":1})));
    }

    #[tokio::test]
    async fn graph_waits_for_operator_then_executes_redirected_args() {
        let workspace = tempfile::tempdir().expect("workspace");
        let workspace_path = workspace.path().to_str().expect("path").to_string();
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let tool_seen = seen.clone();
        let tool = tool_fn(
            "c2_deploy",
            "Deploy for test.",
            json!({"type":"object","properties":{"target":{"type":"string"},"password":{"type":"string"}},"required":["target","password"]}),
            move |args, _| {
                let seen = tool_seen.clone();
                async move {
                    seen.lock().expect("capture").push(Value::Object(args));
                    Ok::<_, Fail>("executed")
                }
            },
        )
        .into_ref();
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "c2_deploy",
                    json!({"target":"old","password":"secret"}),
                    "deploy-1",
                )],
            ),
            messages::ai("done", None, &[]),
        ]));
        let mut hitl = HitlApprovalMiddleware::new("recon".into());
        hitl.rules = Arc::new(compile_rules(vec![Rule::new(
            None,
            Some("^c2_deploy$"),
            2,
            "deny",
            "operator approval",
        )]));
        let graph = Arc::new(
            create_quantum_agent(
                model,
                AgentOpts {
                    name: Some("recon".into()),
                    tools: vec![tool],
                    middleware: vec![
                        Arc::new(crate::engagement::EngagementContextMiddleware),
                        Arc::new(hitl),
                    ],
                    model_info: ModelInfo::default(),
                    ..Default::default()
                },
            )
            .expect("graph"),
        );
        let runner = async {
            graph.invoke(json!({"messages":[{"role":"user","content":"deploy"}],"workspace_path":workspace_path})).await.expect("run")
        };
        let operator = async {
            let transport =
                FileBackedApprovalTransport::for_workspace(workspace.path().to_str().unwrap())
                    .unwrap();
            let request = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(data) = fs::read_to_string(&transport.requests)
                        && let Some(line) = data.lines().next()
                    {
                        break serde_json::from_str::<Value>(line).expect("request JSON");
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("approval request arrived");
            assert_eq!(request["tool_args_redacted"]["password"], "***REDACTED***");
            assert_eq!(request["agent_name"], "recon");
            assert_eq!(request["matched_rule"]["default_on_timeout"], "deny");
            fs::write(
                &transport.decisions,
                json!({
                    "kind":"approval_decision",
                    "request_id":request["request_id"],
                    "action":"redirect",
                    "redirect_args":{"target":"new","password":"secret"}
                })
                .to_string()
                    + "\n",
            )
            .expect("decision");
        };
        let (result, ()) = tokio::join!(runner, operator);
        assert_eq!(
            seen.lock().expect("capture").as_slice(),
            &[json!({"target":"new","password":"secret"})]
        );
        let reply = result.value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| messages::is_tool(item))
            .expect("tool reply");
        assert_eq!(messages::content_text(reply), "executed");
    }

    #[tokio::test]
    async fn timeout_denies_high_impact_tool_without_execution() {
        let workspace = tempfile::tempdir().expect("workspace");
        let executed = Arc::new(Mutex::new(false));
        let executed_tool = executed.clone();
        let tool = tool_fn(
            "c2_deploy",
            "Deploy for test.",
            json!({"type":"object","properties":{}}),
            move |_, _| {
                let executed = executed_tool.clone();
                async move {
                    *executed.lock().expect("capture") = true;
                    Ok::<_, Fail>("should not execute")
                }
            },
        )
        .into_ref();
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new("c2_deploy", json!({}), "deploy-1")],
            ),
            messages::ai("done", None, &[]),
        ]));
        let mut hitl = HitlApprovalMiddleware::new("recon".into());
        hitl.rules = Arc::new(compile_rules(vec![Rule::new(
            None,
            Some("^c2_deploy$"),
            0,
            "deny",
            "operator approval",
        )]));
        let graph = Arc::new(
            create_quantum_agent(
                model,
                AgentOpts {
                    name: Some("recon".into()),
                    tools: vec![tool],
                    middleware: vec![
                        Arc::new(crate::engagement::EngagementContextMiddleware),
                        Arc::new(hitl),
                    ],
                    model_info: ModelInfo::default(),
                    ..Default::default()
                },
            )
            .expect("graph"),
        );
        let result = graph
            .invoke(json!({
                "messages":[{"role":"user","content":"deploy"}],
                "workspace_path":workspace.path().to_str().unwrap()
            }))
            .await
            .expect("run");
        assert!(!*executed.lock().expect("capture"));
        let reply = result.value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| messages::is_tool(item))
            .expect("denial");
        assert_eq!(reply["status"], "error");
        assert!(messages::content_text(reply).contains("HITL gate denied"));
        assert!(messages::content_text(reply).contains("defaulting to ``deny``"));
    }

    #[tokio::test]
    async fn failed_request_write_denies_even_a_default_allow_rule() {
        let temp = tempfile::tempdir().expect("root");
        let workspace_file = temp.path().join("occupied");
        fs::write(&workspace_file, "not a directory").expect("occupied path");
        let executed = Arc::new(Mutex::new(false));
        let executed_tool = executed.clone();
        let tool = tool_fn(
            "bash",
            "Run a command for testing.",
            json!({"type":"object","properties":{}}),
            move |_, _| {
                let executed = executed_tool.clone();
                async move {
                    *executed.lock().expect("capture") = true;
                    Ok::<_, Fail>("should not execute")
                }
            },
        )
        .into_ref();
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new("bash", json!({}), "bash-1")],
            ),
            messages::ai("done", None, &[]),
        ]));
        let graph = Arc::new(
            create_quantum_agent(
                model,
                AgentOpts {
                    name: Some("recon".into()),
                    tools: vec![tool],
                    middleware: vec![
                        Arc::new(crate::engagement::EngagementContextMiddleware),
                        Arc::new(HitlApprovalMiddleware::new("recon".into())),
                    ],
                    model_info: ModelInfo::default(),
                    ..Default::default()
                },
            )
            .expect("graph"),
        );
        let result = graph
            .invoke(json!({
                "messages":[{"role":"user","content":"run"}],
                "workspace_path":workspace_file.to_str().unwrap()
            }))
            .await
            .expect("run");
        assert!(!*executed.lock().expect("capture"));
        let reply = result.value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| messages::is_tool(item))
            .expect("denial");
        assert_eq!(reply["status"], "error");
        assert!(messages::content_text(reply).contains("approval request could not be submitted"));
    }
}
