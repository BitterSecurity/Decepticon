use std::sync::LazyLock;

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::kg::{
    KnowledgeGraph, Node, load_engagement_graph, prop_or_empty, python_json, python_str,
    python_truthy, valid_engagement,
};
use crate::workspace::{LOCKED_ROE_ERROR, WorkspaceScope};

const SARIF_VERSION: &str = "2.1.0";
const SARIF_SCHEMA: &str =
    "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";
const DRIVER_NAME: &str = "Decepticon";
const DRIVER_INFORMATION_URI: &str = "https://github.com/BitterSecurity/Decepticon";
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
static RULE_ID_SAFE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_.\-:]+").expect("rule id"));

struct OwnedScope {
    engagement_name: String,
    graph_label: String,
    workspace: String,
}

pub fn render_sarif(graph: &KnowledgeGraph, engagement_id: &str) -> String {
    let mut nodes: Vec<&Node> = graph
        .nodes
        .values()
        .filter(|node| matches!(node.kind.as_str(), "Vulnerability" | "Finding"))
        .collect();
    nodes.sort_by(|left, right| left.created_at.total_cmp(&right.created_at));
    let mut rules = Vec::new();
    let mut rule_index_by_id = Map::new();
    for node in &nodes {
        let rule_id = stable_rule_id(node);
        if rule_index_by_id.contains_key(&rule_id) {
            continue;
        }
        let title = node_title(node);
        let description = node_description(node, &title);
        rule_index_by_id.insert(rule_id.clone(), json!(rules.len()));
        rules.push(json!({
            "id": rule_id,
            "name": title,
            "shortDescription": {"text": title},
            "fullDescription": {"text": description},
            "defaultConfiguration": {
                "level": sarif_level(node.props.get("severity"), node.props.get("cvss_score"))
            }
        }));
    }
    let results: Vec<Value> = nodes
        .iter()
        .map(|node| result_for(node, &rule_index_by_id))
        .collect();
    python_json(&json!({
        "$schema": SARIF_SCHEMA,
        "version": SARIF_VERSION,
        "runs": [{
            "tool": {"driver": {"name": DRIVER_NAME, "informationUri": DRIVER_INFORMATION_URI, "rules": rules}},
            "automationDetails": {"id": format!("{engagement_id}/sarif")},
            "results": results,
        }]
    }))
}

pub async fn render_sarif_scoped(
    engagement_id: &str,
    output_path: &str,
    state: &Value,
    config: Option<&Value>,
    backend: &BackendRef,
    graph: Option<&KnowledgeGraph>,
) -> Result<Value, String> {
    let scope = resolve_owned_scope(state, config)?;
    if scope.workspace != "/workspace"
        && scope.workspace != format!("/workspace/{}", scope.engagement_name)
    {
        return Err("engagement workspace mismatch".into());
    }
    let workspace =
        WorkspaceScope::new(Some(&scope.workspace), false).map_err(|error| error.to_string())?;
    let real_path = workspace.real(Some(&output_path.replace('\\', "/")))?;
    if workspace.roe_locked(&real_path) {
        return Err(LOCKED_ROE_ERROR.into());
    }
    let loaded;
    let graph = match graph {
        Some(graph) => graph,
        None => {
            loaded = load_engagement_graph(&scope.graph_label).await?;
            &loaded
        }
    };
    let text = render_sarif(graph, engagement_id);
    let parsed: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let content = text.into_bytes();
    if content.len() > MAX_OUTPUT_BYTES {
        return Err("SARIF output exceeds 1 MiB".into());
    }
    let bytes = content.len();
    let mut cx = BackendCx::new(state, None, config.cloned());
    let replies = backend
        .upload_files(&mut cx, &[(output_path.to_owned(), content)])
        .ok_or_else(|| "upload_files unsupported".to_string())?
        .await;
    if replies.len() != 1 || replies[0].path != output_path {
        return Err("sandbox write response mismatch".into());
    }
    if let Some(error) = replies[0].error.as_deref() {
        if error == LOCKED_ROE_ERROR {
            return Err(LOCKED_ROE_ERROR.into());
        }
        return Err(format!("sandbox write failed: {error}"));
    }
    Ok(json!({
        "engagement_id": engagement_id,
        "path": output_path,
        "bytes": bytes,
        "results": parsed["runs"][0]["results"].as_array().map(Vec::len).unwrap_or(0),
    }))
}

pub fn tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "report_sarif",
        "Export the current graph as SARIF into the owned sandbox workspace.",
        json!({
            "type": "object",
            "properties": {
                "engagement_id": {"type": "string"},
                "output_path": {"type": "string"}
            },
            "required": ["engagement_id", "output_path"]
        }),
        move |args, runtime: ToolRuntime| {
            let backend = backend.clone();
            async move {
                let engagement_id = args
                    .get("engagement_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let output_path = args
                    .get("output_path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let config = runtime.ctx.context().cloned();
                match render_sarif_scoped(
                    engagement_id,
                    output_path,
                    &runtime.state,
                    config.as_ref(),
                    &backend,
                    None,
                )
                .await
                {
                    Ok(value) => Ok::<_, Fail>(value),
                    Err(error) => Err(Fail::Py("ValueError", error)),
                }
            }
        },
    )
    .into_ref()
}

fn resolve_owned_scope(state: &Value, config: Option<&Value>) -> Result<OwnedScope, String> {
    let Some(state) = state.as_object() else {
        return Err("trusted engagement state missing".into());
    };
    let Some(label) = state.get("engagement_name").and_then(Value::as_str) else {
        return Err("trusted engagement label invalid".into());
    };
    let graph_label = match state.get("kg_engagement") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| "trusted engagement label invalid".to_string())?,
        None => label,
    };
    for value in [label, graph_label] {
        if value != value.trim() || !valid_engagement(value) {
            return Err("trusted engagement label invalid".into());
        }
    }
    let Some(workspace) = state.get("workspace_path").and_then(Value::as_str) else {
        return Err("engagement workspace mismatch".into());
    };
    if workspace != "/workspace" && workspace != format!("/workspace/{label}") {
        return Err("engagement workspace mismatch".into());
    }
    if let Some(config) = config {
        let Some(config) = config.as_object() else {
            return Err("run config invalid".into());
        };
        let configurable = match config.get("configurable") {
            Some(value) => value
                .as_object()
                .ok_or_else(|| "run config invalid".to_string())?,
            None => config,
        };
        for (key, expected) in [
            ("engagement_name", label),
            ("kg_engagement", graph_label),
            ("workspace_path", workspace),
        ] {
            if configurable
                .get(key)
                .is_some_and(|found| found.as_str() != Some(expected))
            {
                return Err("run config and engagement state mismatch".into());
            }
        }
    }
    Ok(OwnedScope {
        engagement_name: label.to_owned(),
        graph_label: graph_label.to_owned(),
        workspace: workspace.to_owned(),
    })
}

fn result_for(node: &Node, rule_index_by_id: &Map<String, Value>) -> Value {
    let rule_id = stable_rule_id(node);
    let rule_index = rule_index_by_id
        .get(&rule_id)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let message = node_description(node, &node_title(node));
    let mut result = json!({
        "ruleId": rule_id,
        "ruleIndex": rule_index,
        "level": sarif_level(node.props.get("severity"), node.props.get("cvss_score")),
        "message": {"text": message},
        "locations": [location_for(node)],
        "partialFingerprints": partial_fingerprints(node),
    });
    let tags = result_tags(node);
    if !tags.is_empty() {
        result["properties"] = json!({"tags": tags});
    }
    result
}

fn sarif_level(severity: Option<&Value>, cvss_score: Option<&Value>) -> &'static str {
    if let Some(Value::String(severity)) = severity {
        match severity.trim().to_ascii_lowercase().as_str() {
            "critical" | "high" => return "error",
            "medium" => return "warning",
            "low" | "info" | "informational" => return "note",
            _ => {}
        }
    }
    let score = cvss_score.and_then(|value| match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        Value::Bool(_) | Value::Null => None,
        other => python_str(other).parse().ok(),
    });
    match score {
        Some(score) if score >= 7.0 => "error",
        Some(score) if score >= 4.0 => "warning",
        _ => "note",
    }
}

fn node_title(node: &Node) -> String {
    prop_or_empty(&node.props, "title")
        .map(python_str)
        .or_else(|| (!node.label.is_empty()).then(|| node.label.clone()))
        .unwrap_or_else(|| node.id.clone())
}

fn node_description(node: &Node, title: &str) -> String {
    prop_or_empty(&node.props, "description")
        .or_else(|| prop_or_empty(&node.props, "summary"))
        .map(python_str)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| title.to_owned())
}

fn stable_rule_id(node: &Node) -> String {
    match node.props.get("cwe") {
        Some(Value::Array(values)) if !values.is_empty() => {
            let first = python_str(&values[0]);
            let first = first.trim();
            if !first.is_empty() {
                return normalize_rule_id(first);
            }
        }
        Some(Value::String(cwe)) if !cwe.trim().is_empty() => {
            return normalize_rule_id(cwe.trim());
        }
        _ => {}
    }
    let title = node_title(node);
    let title = title.trim();
    if !title.is_empty() {
        let normalized = normalize_rule_id(title);
        if !normalized.is_empty() {
            return normalized;
        }
        return node.id.clone();
    }
    node.id.clone()
}

fn normalize_rule_id(text: &str) -> String {
    let clipped: String = RULE_ID_SAFE
        .replace_all(text, "-")
        .trim_matches('-')
        .chars()
        .take(120)
        .collect();
    if clipped.is_empty() {
        "rule".into()
    } else {
        clipped
    }
}

fn location_for(node: &Node) -> Value {
    let uri = ["file", "url"]
        .into_iter()
        .find_map(|key| match node.props.get(key) {
            Some(Value::String(value)) if !value.trim().is_empty() => Some(value.trim().to_owned()),
            _ => None,
        })
        .unwrap_or_else(|| format!("workspace/findings/{}.md", node.id));
    let mut physical = json!({"artifactLocation": {"uri": uri}});
    let line = match node.props.get("line") {
        Some(Value::Number(number)) => number.as_i64().filter(|line| *line > 0),
        Some(other) => python_str(other)
            .parse::<i64>()
            .ok()
            .filter(|line| *line > 0),
        None => None,
    };
    if let Some(line) = line {
        physical["region"] = json!({"startLine": line});
    }
    json!({"physicalLocation": physical})
}

fn result_tags(node: &Node) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(Value::String(severity)) = node.props.get("severity") {
        let severity = severity.trim();
        if !severity.is_empty() {
            tags.push(format!("severity:{}", severity.to_ascii_lowercase()));
        }
    }
    push_tag_values(&mut tags, node.props.get("cwe"));
    push_tag_values(&mut tags, node.props.get("mitre"));
    if let Some(Value::String(vector)) = node.props.get("cvss_vector") {
        let vector = vector.trim();
        if !vector.is_empty() {
            tags.push(vector.to_owned());
        }
    }
    tags
}

fn push_tag_values(tags: &mut Vec<String>, value: Option<&Value>) {
    match value {
        Some(Value::Array(values)) => {
            for entry in values {
                let text = python_str(entry);
                let text = text.trim();
                if !text.is_empty() {
                    tags.push(text.to_owned());
                }
            }
        }
        Some(Value::String(text)) if !text.trim().is_empty() => tags.push(text.trim().to_owned()),
        _ => {}
    }
}

fn partial_fingerprints(node: &Node) -> Value {
    let cwe_text = match node.props.get("cwe") {
        Some(Value::Array(values)) => values.iter().map(python_str).collect::<Vec<_>>().join(","),
        Some(value) if python_truthy(value) => python_str(value),
        _ => String::new(),
    };
    let prop = |key: &str| node.props.get(key).map(python_str).unwrap_or_default();
    let location = prop_or_empty(&node.props, "file")
        .or_else(|| prop_or_empty(&node.props, "url"))
        .map(python_str)
        .unwrap_or_default();
    let raw = [
        node.id.as_str(),
        &node_title(node),
        &prop("severity"),
        &location,
        &cwe_text,
        &prop("cvss_vector"),
    ]
    .join("|");
    json!({
        "decepticonFindingId": node.id,
        "decepticonStableHash": format!("{:x}", Sha256::digest(raw.as_bytes())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::engagement_backend::EngagementBackend;
    use crate::reporting::kg::tests::{clear_report_env, env_lock};
    use quantum_agent_harness::prelude::{
        FilesystemBackend, GenericFakeChatModel, ModelInfo, messages,
    };
    use serde_json::json;

    use crate::agent::{AgentBuild, build_agent};

    fn props(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    fn seeded_graph() -> KnowledgeGraph {
        let mut graph = KnowledgeGraph::default();
        let mut ssrf = Node::make(
            "Vulnerability",
            "SSRF in /proxy",
            "ssrf",
            props(&[
                ("severity", json!("critical")),
                ("cvss_score", json!(9.8)),
                (
                    "cvss_vector",
                    json!("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H"),
                ),
                (
                    "summary",
                    json!("Server fetches arbitrary URLs allowing IMDS access."),
                ),
                (
                    "description",
                    json!("Detailed description of SSRF exploit chain."),
                ),
                ("cwe", json!(["CWE-918"])),
                ("mitre", json!(["T1190"])),
                ("url", json!("/proxy")),
                ("file", json!("src/proxy/handler.py")),
                ("line", json!(42)),
            ]),
        );
        ssrf.created_at = 1.0;
        let mut redirect = Node::make(
            "Finding",
            "Open redirect on /login",
            "redirect",
            props(&[
                ("severity", json!("medium")),
                ("cvss_score", json!(5.4)),
                ("url", json!("/login?next=//attacker")),
                ("summary", json!("Next-param redirects off-site.")),
            ]),
        );
        redirect.created_at = 2.0;
        let cve = Node::make(
            "CVE",
            "CVE-2024-1234",
            "CVE-2024-1234",
            props(&[("score", json!(9.8))]),
        );
        graph.nodes.insert(ssrf.id.clone(), ssrf);
        graph.nodes.insert(redirect.id.clone(), redirect);
        graph.nodes.insert(cve.id.clone(), cve);
        graph
    }

    fn owned_state() -> Value {
        json!({
            "engagement_name": "owned-run",
            "workspace_path": "/workspace"
        })
    }

    fn backend_for(root: &std::path::Path) -> BackendRef {
        Arc::new(EngagementBackend::new(
            Arc::new(FilesystemBackend::new(root, true)),
            false,
        ))
    }

    async fn invoke_report(root: &std::path::Path, output_path: &str, state: Value) -> String {
        let backend = backend_for(root);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_sarif",
                        json!({
                            "engagement_id": "display",
                            "output_path": output_path
                        }),
                        "sarif-call",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Export the report.".into(),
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
        .unwrap();
        let mut input = state;
        input["messages"] = json!([{"role": "user", "content": "Write the SARIF report"}]);
        match Arc::new(graph).invoke(input).await {
            Ok(output) => {
                let message = output.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("sarif-call")
                    })
                    .unwrap();
                messages::content_text(message)
            }
            Err(Fail::Py(_, message)) => message,
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn renderer_emits_python_sarif_shape() {
        let payload: Value = serde_json::from_str(&render_sarif(&seeded_graph(), "eng-1")).unwrap();
        assert_eq!(payload["version"], SARIF_VERSION);
        assert_eq!(payload["$schema"], SARIF_SCHEMA);
        assert_eq!(payload["runs"][0]["tool"]["driver"]["name"], DRIVER_NAME);
        assert_eq!(
            payload["runs"][0]["tool"]["driver"]["informationUri"],
            DRIVER_INFORMATION_URI
        );
        assert_eq!(payload["runs"][0]["automationDetails"]["id"], "eng-1/sarif");
        assert_eq!(payload["runs"][0]["results"].as_array().unwrap().len(), 2);
        let text = render_sarif(&seeded_graph(), "eng-1");
        assert!(text.contains("\n  \"version\": \"2.1.0\""));
        assert!(!text.contains("CVE-2024-1234"));
        assert_ne!(
            payload["$schema"].as_str(),
            Some("https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.json")
        );
    }

    #[test]
    fn renderer_maps_severity_location_and_rule_ids() {
        let graph = seeded_graph();
        let payload: Value = serde_json::from_str(&render_sarif(&graph, "eng-1")).unwrap();
        let ssrf = payload["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|result| result["message"]["text"].as_str().unwrap().contains("SSRF"))
            .unwrap();
        assert_eq!(ssrf["ruleId"], "CWE-918");
        assert_eq!(ssrf["level"], "error");
        assert_eq!(
            ssrf["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/proxy/handler.py"
        );
        assert_eq!(
            ssrf["locations"][0]["physicalLocation"]["region"]["startLine"],
            42
        );
        let tags = ssrf["properties"]["tags"].as_array().unwrap();
        assert!(tags.iter().any(|tag| tag == "severity:critical"));
        assert!(tags.iter().any(|tag| tag == "CWE-918"));
        assert!(tags.iter().any(|tag| tag == "T1190"));
        let redirect = payload["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|result| result["ruleId"] != "CWE-918")
            .unwrap();
        assert_eq!(
            redirect["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "/login?next=//attacker"
        );
        assert_eq!(sarif_level(Some(&json!("low")), Some(&json!(9.9))), "note");
        assert_eq!(sarif_level(None, Some(&json!(7.0))), "error");
        assert_eq!(sarif_level(None, Some(&json!(4.0))), "warning");
        assert_eq!(sarif_level(Some(&json!("weird")), None), "note");
    }

    #[test]
    fn fingerprints_stay_stable_and_missing_location_uses_finding_path() {
        let graph = seeded_graph();
        let node = graph.by_kind("Vulnerability")[0];
        let first = partial_fingerprints(node);
        let second = partial_fingerprints(node);
        assert_eq!(first, second);
        assert_eq!(first["decepticonStableHash"].as_str().unwrap().len(), 64);

        let mut graph = KnowledgeGraph::default();
        let node = Node::make(
            "Vulnerability",
            "abstract issue",
            "abstract",
            props(&[("severity", json!("low"))]),
        );
        let id = node.id.clone();
        graph.nodes.insert(id.clone(), node);
        let payload: Value = serde_json::from_str(&render_sarif(&graph, "Engagement")).unwrap();
        assert_eq!(
            payload["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"]
                ["uri"],
            format!("workspace/findings/{id}.md")
        );
    }

    #[test]
    fn fingerprints_fall_through_falsy_file_to_url() {
        for (label, file, url, expected) in [
            (
                "falsy-empty",
                json!(""),
                "/keep-url",
                "9aae6fc249087366ed24d92199dd2005377094bdd5eb91c67819dd9d665041d8",
            ),
            (
                "falsy-zero",
                json!(0),
                "/u",
                "eb564fea94e0ae026e95ff1ad195ac4e3efe56720d8fde264b514db8444f4138",
            ),
            (
                "falsy-false",
                json!(false),
                "/u",
                "8bc55348cd473bf893eca64d89622a2036e1a917cc45bb1167c3ec835b329177",
            ),
            (
                "null-file",
                json!(null),
                "/from-url",
                "18f3ae28b7ed841143a8270e5280d32d7ffd5ba9e80f60bff5f049311636f505",
            ),
        ] {
            let mut graph = KnowledgeGraph::default();
            let node = Node::make(
                "Vulnerability",
                label,
                label,
                props(&[
                    ("file", file),
                    ("url", json!(url)),
                    ("severity", json!("low")),
                ]),
            );
            graph.nodes.insert(node.id.clone(), node);
            let payload: Value = serde_json::from_str(&render_sarif(&graph, "eng-1")).unwrap();
            let result = &payload["runs"][0]["results"][0];
            assert_eq!(
                result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
                url
            );
            assert_eq!(
                result["partialFingerprints"]["decepticonStableHash"],
                expected
            );
        }
    }

    #[tokio::test]
    async fn scoped_write_keeps_python_success_fields_and_replaces_prior_report() {
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let graph = seeded_graph();
        let first = render_sarif_scoped(
            "eng-X",
            "/workspace/out/decepticon.sarif",
            &owned_state(),
            None,
            &backend,
            Some(&graph),
        )
        .await
        .unwrap();
        let written = root.path().join("workspace/out/decepticon.sarif");
        let body = std::fs::read(&written).unwrap();
        assert_eq!(first["engagement_id"], "eng-X");
        assert_eq!(first["path"], "/workspace/out/decepticon.sarif");
        assert_eq!(first["bytes"], body.len());
        assert_eq!(first["results"], 2);
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["version"], SARIF_VERSION);

        let mut updated = graph.clone();
        let extra = Node::make(
            "Vulnerability",
            "Second fixture",
            "second",
            props(&[("file", json!("other.py")), ("line", json!(2))]),
        );
        updated.nodes.insert(extra.id.clone(), extra);
        let second = render_sarif_scoped(
            "eng-X",
            "/workspace/out/decepticon.sarif",
            &owned_state(),
            None,
            &backend,
            Some(&updated),
        )
        .await
        .unwrap();
        assert_eq!(second["results"], 3);
        assert_ne!(std::fs::read(&written).unwrap(), body);
    }

    #[tokio::test]
    async fn scoped_write_creates_parent_directories_in_labeled_workspace() {
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let state = json!({
            "engagement_name": "owned-run",
            "kg_engagement": "analyst-graph",
            "workspace_path": "/workspace/owned-run"
        });
        render_sarif_scoped(
            "display-name",
            "/workspace/nested/deeper/decepticon.sarif",
            &state,
            Some(&json!({"configurable": {
                "engagement_name": "owned-run",
                "kg_engagement": "analyst-graph",
                "workspace_path": "/workspace/owned-run"
            }})),
            &backend,
            Some(&seeded_graph()),
        )
        .await
        .unwrap();
        assert!(
            root.path()
                .join("workspace/owned-run/nested/deeper/decepticon.sarif")
                .exists()
        );
    }

    #[tokio::test]
    async fn invalid_scope_and_config_mismatch_refuse_before_write() {
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let graph = seeded_graph();
        for state in [
            json!({}),
            json!({"engagement_name": "owned-run", "workspace_path": "/workspace/foreign"}),
            json!({"engagement_name": "../bad", "workspace_path": "/workspace"}),
            json!({"engagement_name": "owned-run", "kg_engagement": " invalid ", "workspace_path": "/workspace"}),
            json!({"engagement_name": "owned-run", "workspace_path": "/workspace/org/eng"}),
        ] {
            let error = render_sarif_scoped(
                "display",
                "/workspace/out.sarif",
                &state,
                None,
                &backend,
                Some(&graph),
            )
            .await
            .unwrap_err();
            assert!(!error.is_empty(), "{state}");
            assert!(!root.path().join("workspace/out.sarif").exists());
        }
        let error = render_sarif_scoped(
            "display",
            "/workspace/out.sarif",
            &json!({
                "engagement_name": "owned-run",
                "kg_engagement": "analyst-graph",
                "workspace_path": "/workspace/owned-run"
            }),
            Some(&json!({"configurable": {"kg_engagement": "foreign-graph"}})),
            &backend,
            Some(&graph),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "run config and engagement state mismatch");
        assert!(!root.path().join("workspace/owned-run/out.sarif").exists());
    }

    #[tokio::test]
    async fn roe_lock_and_size_limit_refuse_before_upload() {
        let root = tempfile::tempdir().unwrap();
        let roe = root.path().join("workspace/owned-run/plan/roe.json");
        std::fs::create_dir_all(roe.parent().unwrap()).unwrap();
        std::fs::write(&roe, b"operator-confirmed").unwrap();
        let backend = backend_for(root.path());
        let state = json!({
            "engagement_name": "owned-run",
            "workspace_path": "/workspace/owned-run"
        });
        for path in [
            "/workspace/plan/roe.json",
            "/workspace/plan/./roe.json",
            r"/workspace/plan\./roe.json",
        ] {
            let error = render_sarif_scoped(
                "display",
                path,
                &state,
                None,
                &backend,
                Some(&seeded_graph()),
            )
            .await
            .unwrap_err();
            assert_eq!(error, LOCKED_ROE_ERROR);
            assert_eq!(std::fs::read(&roe).unwrap(), b"operator-confirmed");
        }

        let mut graph = KnowledgeGraph::default();
        let node = Node::make(
            "Vulnerability",
            "Large fixture",
            "large",
            props(&[("description", json!("x".repeat(MAX_OUTPUT_BYTES)))]),
        );
        graph.nodes.insert(node.id.clone(), node);
        let error = render_sarif_scoped(
            "display",
            "/workspace/out.sarif",
            &owned_state(),
            None,
            &backend,
            Some(&graph),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "SARIF output exceeds 1 MiB");
        assert!(!root.path().join("workspace/out.sarif").exists());

        let escape = render_sarif_scoped(
            "display",
            "/workspace/../etc/passwd",
            &owned_state(),
            None,
            &backend,
            Some(&seeded_graph()),
        )
        .await
        .unwrap_err();
        assert!(
            escape.contains("traversal") || escape.contains("invalid") || escape.contains("Path"),
            "{escape}"
        );
        assert!(!root.path().join("etc/passwd").exists());
    }

    #[tokio::test]
    async fn unattached_tool_writes_through_the_agent_graph() {
        {
            let _guard = env_lock();
            clear_report_env();
        }
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_sarif",
                        json!({
                            "engagement_id": "eng-X",
                            "output_path": "/workspace/out/decepticon.sarif"
                        }),
                        "sarif-1",
                    )],
                ),
                json!("Wrote SARIF."),
            ])),
            role: "analyst".into(),
            system_prompt: "Export the report.".into(),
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
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({
                "messages": [{"role": "user", "content": "Write the SARIF report"}],
                "engagement_name": "owned-run",
                "workspace_path": "/workspace"
            }))
            .await
            .unwrap()
            .value;
        let message = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("sarif-1"))
            .unwrap();
        let text = messages::content_text(message);
        let payload = text
            .lines()
            .find(|line| line.starts_with('{'))
            .unwrap_or(text.as_str());
        let info: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(info["engagement_id"], "eng-X");
        assert_eq!(info["path"], "/workspace/out/decepticon.sarif");
        assert!(root.path().join("workspace/out/decepticon.sarif").exists());
        let schema = tool(backend_for(root.path()));
        let properties = schema.args_schema()["properties"].as_object().unwrap();
        assert!(properties.contains_key("engagement_id"));
        assert!(properties.contains_key("output_path"));
        assert!(!properties.contains_key("state"));
        assert!(!properties.contains_key("config"));
    }

    #[tokio::test]
    async fn tool_refuses_foreign_workspace_and_roe_from_run_state() {
        let root = tempfile::tempdir().unwrap();
        let foreign = invoke_report(
            root.path(),
            "/workspace/out.sarif",
            json!({
                "engagement_name": "owned-run",
                "workspace_path": "/workspace/foreign"
            }),
        )
        .await;
        assert!(
            foreign.contains("engagement workspace mismatch"),
            "{foreign}"
        );
        assert!(!root.path().join("workspace/out.sarif").exists());

        let nested = invoke_report(
            root.path(),
            "/workspace/out.sarif",
            json!({
                "engagement_name": "owned-run",
                "workspace_path": "/workspace/owned-run/drafts"
            }),
        )
        .await;
        assert!(nested.contains("engagement workspace mismatch"), "{nested}");

        let roe = root.path().join("workspace/owned-run/plan/roe.json");
        std::fs::create_dir_all(roe.parent().unwrap()).unwrap();
        std::fs::write(&roe, b"operator-confirmed").unwrap();
        let locked = invoke_report(
            root.path(),
            "/workspace/plan/./roe.json",
            json!({
                "engagement_name": "owned-run",
                "kg_engagement": "analyst-graph",
                "workspace_path": "/workspace/owned-run"
            }),
        )
        .await;
        assert!(locked.contains(LOCKED_ROE_ERROR), "{locked}");
        assert_eq!(std::fs::read(&roe).unwrap(), b"operator-confirmed");
    }
}
