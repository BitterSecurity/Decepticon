//! Unattached Blue Cell scan and Defense Brief ToolRefs.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use super::{persist, rule_match, tap};
use crate::reporting::kg::{
    Edge, KnowledgeGraph, Node, load_engagement_graph, python_json, run_engagement,
};

const BLUE_CELL_SCAN_DOC: &str = "Score detection rules against Red Cell's own activity and record coverage.\n\n\
Replays the engagement's sandbox session logs, evaluates every detection rule against them, and writes a DetectionFired node per hit (linked to the rule and to the offensive Finding/Technique it caught). Re-running is safe and idempotent — detection timing is preserved from first sighting.\n\n\
WHEN TO USE: after offensive activity has run, to produce the engagement's proven detection-coverage picture (what fired, how fast, and — most importantly — which Findings nothing detected).\n\n\
Args:\n    workspace_path: Engagement workspace root holding .sessions/.\n    rules_path: JSONL file or directory of detection rules. Empty uses the vendored baseline ruleset.";

const DEFENSE_BRIEF_DOC: &str = "Render the engagement's proven detection-coverage brief from the graph.\n\n\
Reads the DetectionFired / DETECTED / DefenseAction state Blue Cell and the Defender wrote, and returns the coverage %, MTTD stats, detected-technique table, detection-gap list, and deployed-rule inventory — both as structured fields and as a ready-to-paste markdown brief.\n\n\
WHEN TO USE: at engagement out-brief, after blue_cell_scan has recorded coverage, to produce the customer's Detection Coverage deliverable.\n\n\
Args:\n    engagement_name: Name shown in the brief header.";

pub fn tools() -> Vec<ToolRef> {
    vec![scan_tool(), brief_tool()]
}

fn scan_tool() -> ToolRef {
    tool_fn(
        "blue_cell_scan",
        BLUE_CELL_SCAN_DOC,
        json!({
            "type": "object",
            "properties": {
                "workspace_path": {"type": "string", "default": ""},
                "rules_path": {"type": "string", "default": ""}
            }
        }),
        |args, runtime| async move {
            let workspace = resolve_workspace(
                args.get("workspace_path")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                &runtime.state,
            );
            let rules_path = args
                .get("rules_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            match run_scan(&runtime.state, &workspace, &rules_path, unix_now()).await {
                Ok(summary) => Ok(json!(python_json(&summary))),
                Err(error) => Err(Fail::Py("KGStoreConfigError", error)),
            }
        },
    )
    .into_ref()
}

fn brief_tool() -> ToolRef {
    tool_fn(
        "defense_brief",
        DEFENSE_BRIEF_DOC,
        json!({
            "type": "object",
            "properties": {
                "engagement_name": {"type": "string", "default": "Engagement"}
            }
        }),
        |args, runtime| async move {
            let name = args
                .get("engagement_name")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or("Engagement");
            match run_brief(&runtime.state, name).await {
                Ok(brief) => Ok(json!(python_json(&brief))),
                Err(error) => Err(Fail::Py("KGStoreConfigError", error)),
            }
        },
    )
    .into_ref()
}

pub async fn run_scan(
    state: &Value,
    workspace: &str,
    rules_path: &str,
    now_ts: f64,
) -> Result<Value, String> {
    let engagement = require_graph(state).await?;
    let mut graph = load_engagement_graph(&engagement).await?;
    let summary = scan_and_record(&mut graph, workspace, rules_path, now_ts);
    persist::persist_scan(&engagement, &graph).await?;
    Ok(summary)
}

pub async fn run_brief(state: &Value, engagement_name: &str) -> Result<Value, String> {
    let engagement = require_graph(state).await?;
    let graph = load_engagement_graph(&engagement).await?;
    let mut brief = build_defense_brief(&graph, engagement_name);
    let markdown = render_brief_markdown(&brief);
    if let Some(object) = brief.as_object_mut() {
        object.insert("markdown".into(), Value::String(markdown));
    }
    Ok(brief)
}

async fn require_graph(state: &Value) -> Result<String, String> {
    let missing = persist::neo4j_missing_vars();
    if !missing.is_empty() {
        return Err(format!(
            "KGStore missing required env vars: {}",
            missing.join(", ")
        ));
    }
    match run_engagement(state)? {
        Some(engagement) => Ok(engagement),
        None => Err("engagement label is required for blue_cell_scan and defense_brief".into()),
    }
}

fn resolve_workspace(explicit: &str, state: &Value) -> String {
    if !explicit.is_empty() {
        return explicit.to_owned();
    }
    if let Some(path) = state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
    {
        return path.to_owned();
    }
    std::env::var("DECEPTICON_WORKSPACE_PATH").unwrap_or_else(|_| "/workspace".into())
}

pub fn scan_and_record(
    graph: &mut KnowledgeGraph,
    workspace: &str,
    rules_path: &str,
    now_ts: f64,
) -> Value {
    let rules = if rules_path.is_empty() {
        rule_match::load_bundled_rules()
    } else {
        rule_match::load_rules(Path::new(rules_path))
    };
    let reported_path = if rules_path.is_empty() {
        "bundled:blue/sample_rules.jsonl".to_owned()
    } else {
        rules_path.to_owned()
    };
    let matcher = rule_match::RuleMatcher::new(rules.clone());
    let events = tap::read_batch(Path::new(workspace));
    let mut detections = 0usize;
    let mut techniques = BTreeSet::new();
    let mut mttds = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for event in &events {
        let payload = event.to_dict();
        let source = payload["source"].as_str().unwrap_or("").to_owned();
        let raw_line = payload
            .get("raw")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                payload
                    .pointer("/actor/command_line")
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .to_owned();
        for hit in matcher.match_event(&payload, now_ts) {
            let base = format!("{}::{source}::{raw_line}", hit.rule.id);
            let seq = seen.get(&base).copied().unwrap_or(0);
            seen.insert(base, seq + 1);
            let key = detection_key(&hit.rule.id, &source, &raw_line, seq);
            mttds.push(record_hit(graph, &source, &hit, &key));
            techniques.extend(hit.rule.mitre.iter().cloned());
            detections += 1;
        }
    }
    let findings = graph.by_kind("Finding");
    let gaps: Vec<String> = findings
        .iter()
        .filter(|finding| !detected(graph, &finding.id))
        .map(|finding| finding.label.clone())
        .collect();
    json!({
        "rules_loaded": rules.len(),
        "rules_path": reported_path,
        "events_scanned": events.len(),
        "detections": detections,
        "techniques_detected": techniques.into_iter().collect::<Vec<_>>(),
        "median_mttd_seconds": median(&mttds).map(round2),
        "findings_total": findings.len(),
        "findings_detected": findings.len() - gaps.len(),
        "detection_gaps": gaps,
    })
}

fn record_hit(
    graph: &mut KnowledgeGraph,
    source: &str,
    hit: &rule_match::DetectionHit,
    key: &str,
) -> f64 {
    let action = Node::make(
        "DefenseAction",
        &hit.rule.title,
        &format!("rule::{}", hit.rule.id),
        props([
            ("rule_id", json!(hit.rule.id)),
            ("level", json!(hit.rule.level)),
            ("mitre", json!(hit.rule.mitre)),
        ]),
    );
    graph.nodes.insert(action.id.clone(), action.clone());
    let mut fired = Node::make(
        "DetectionFired",
        &hit.rule.title,
        key,
        props([
            ("rule_id", json!(hit.rule.id)),
            ("rule_title", json!(hit.rule.title)),
            ("rule_level", json!(hit.rule.level)),
            ("mitre", json!(hit.rule.mitre)),
            ("matched_fields", json!(hit.matched_fields)),
            ("event_ts", json!(hit.event_ts)),
            ("detection_ts", json!(hit.detection_ts)),
            ("mttd_seconds", json!(hit.mttd_seconds())),
            ("source", json!(source)),
        ]),
    );
    if let Some(prior) = graph.nodes.get(&fired.id)
        && prior.props.contains_key("detection_ts")
    {
        fired
            .props
            .insert("detection_ts".into(), prior.props["detection_ts"].clone());
        if let Some(mttd) = prior.props.get("mttd_seconds") {
            fired.props.insert("mttd_seconds".into(), mttd.clone());
        }
        fired.created_at = prior.created_at;
    }
    let mttd = fired
        .props
        .get("mttd_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let fired_id = fired.id.clone();
    graph.nodes.insert(fired_id.clone(), fired);
    let uses = Edge::make(&fired_id, &action.id, "USES_RULE", 1.0, Map::new());
    graph.edges.insert(uses.id.clone(), uses);
    for technique in &hit.rule.mitre {
        for target in attribution_targets(graph, technique) {
            let detected = Edge::make(&fired_id, &target.id, "DETECTED", 1.0, Map::new());
            graph.edges.insert(detected.id.clone(), detected);
        }
    }
    mttd
}

fn detection_key(rule_id: &str, source: &str, raw_line: &str, seq: usize) -> String {
    let digest = Sha1::digest(format!("{source}\0{raw_line}").as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("detection::{rule_id}::{}::{seq}", &hex[..16])
}

fn attribution_targets(graph: &KnowledgeGraph, technique: &str) -> Vec<Node> {
    graph
        .nodes
        .values()
        .filter(|node| {
            matches!(node.kind.as_str(), "Finding" | "Technique")
                && node_techniques(node).contains(technique)
        })
        .cloned()
        .collect()
}

pub fn node_techniques(node: &Node) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for key in ["technique_id", "technique", "mitre", "mitre_techniques"] {
        match node.props.get(key) {
            Some(Value::String(value)) => {
                out.insert(value.clone());
            }
            Some(Value::Array(items)) => {
                out.extend(items.iter().map(python_text));
            }
            _ => {}
        }
    }
    out
}

fn detected(graph: &KnowledgeGraph, finding_id: &str) -> bool {
    graph
        .edges
        .values()
        .any(|edge| edge.kind == "DETECTED" && edge.dst == finding_id)
}

pub fn build_defense_brief(graph: &KnowledgeGraph, engagement_name: &str) -> Value {
    let findings = graph.by_kind("Finding");
    let detected_ids: BTreeSet<_> = findings
        .iter()
        .filter(|finding| detected(graph, &finding.id))
        .map(|finding| finding.id.clone())
        .collect();
    let gap_findings: Vec<_> = findings
        .iter()
        .filter(|finding| !detected_ids.contains(&finding.id))
        .copied()
        .collect();
    let mut detected_tech: BTreeMap<String, Value> = BTreeMap::new();
    let mut mttds = Vec::new();
    let mut event_ts = Vec::new();
    for fired in graph.by_kind("DetectionFired") {
        let mttd = fired
            .props
            .get("mttd_seconds")
            .and_then(json_f64)
            .unwrap_or(0.0);
        mttds.push(mttd);
        if let Some(ts) = fired.props.get("event_ts").and_then(json_f64) {
            event_ts.push(ts);
        }
        let rule_id = fired
            .props
            .get("rule_id")
            .map(python_text)
            .unwrap_or_default();
        if let Some(Value::Array(techniques)) = fired.props.get("mitre") {
            for technique in techniques {
                let technique = python_text(technique);
                let replace = detected_tech
                    .get(&technique)
                    .and_then(|current| current.get("mttd_seconds"))
                    .and_then(json_f64)
                    .is_none_or(|current| mttd < current);
                if replace {
                    detected_tech.insert(
                        technique.clone(),
                        json!({
                            "technique": technique,
                            "mttd_seconds": round2(mttd),
                            "rule_id": rule_id,
                        }),
                    );
                }
            }
        }
    }
    let mut gap_techniques = BTreeSet::new();
    for finding in &gap_findings {
        gap_techniques.extend(node_techniques(finding));
    }
    for technique in detected_tech.keys() {
        gap_techniques.remove(technique);
    }
    let mut detected_techniques: Vec<Value> = detected_tech.into_values().collect();
    detected_techniques.sort_by(|left, right| {
        json_f64(&right["mttd_seconds"])
            .unwrap_or(0.0)
            .total_cmp(&json_f64(&left["mttd_seconds"]).unwrap_or(0.0))
    });
    let observed = findings.len();
    let detected_count = detected_ids.len();
    json!({
        "engagement": engagement_name,
        "window": if event_ts.is_empty() {
            Value::Null
        } else {
            json!({
                "start": event_ts.iter().copied().fold(f64::INFINITY, f64::min),
                "end": event_ts.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            })
        },
        "coverage": {
            "findings_observed": observed,
            "findings_detected": detected_count,
            "findings_missed": gap_findings.len(),
            "detected_pct": if observed == 0 {
                0.0
            } else {
                round1(detected_count as f64 / observed as f64 * 100.0)
            },
        },
        "mttd": {
            "median_seconds": median(&mttds).map(round2),
            "p95_seconds": if mttds.is_empty() { Value::Null } else { json!(round2(percentile(&mttds, 0.95))) },
            "max_seconds": mttds.iter().copied().reduce(f64::max).map(round2),
        },
        "detected_techniques": detected_techniques,
        "missed_techniques": gap_techniques.into_iter().collect::<Vec<_>>(),
        "detection_gaps": gap_findings.iter().map(|finding| json!({
            "finding": finding.label,
            "techniques": node_techniques(finding).into_iter().collect::<Vec<_>>(),
            "severity": finding.props.get("severity").map(python_text).unwrap_or_default(),
        })).collect::<Vec<_>>(),
        "deployed_rules": graph.by_kind("DefenseAction").iter().map(|action| json!({
            "rule_id": action.props.get("rule_id").map(python_text).unwrap_or_default(),
            "title": action.label,
            "mitre": action.props.get("mitre").and_then(Value::as_array).map(|items| items.iter().map(python_text).collect::<Vec<_>>()).unwrap_or_default(),
            "siem_target": action.props.get("siem_target").map(python_text).unwrap_or_default(),
            "status": action.props.get("status").map(python_text).unwrap_or_default(),
        })).collect::<Vec<_>>(),
    })
}

pub fn render_brief_markdown(brief: &Value) -> String {
    let cov = &brief["coverage"];
    let mttd = &brief["mttd"];
    let mut lines = vec![format!(
        "Engagement: {}",
        brief["engagement"].as_str().unwrap_or("")
    )];
    if let Some(window) = brief.get("window").filter(|value| !value.is_null()) {
        lines.push(format!(
            "Time window: {} -> {}",
            window["start"], window["end"]
        ));
    }
    lines.extend([
        String::new(),
        "Detection coverage:".into(),
        format!("   {} findings observed", cov["findings_observed"]),
        format!(
            "   {} detected ({}%)",
            cov["findings_detected"], cov["detected_pct"]
        ),
        format!("   {} missed", cov["findings_missed"]),
    ]);
    if !mttd["median_seconds"].is_null() {
        lines.push(format!("   median MTTD: {}s", mttd["median_seconds"]));
        lines.push(format!("   p95 MTTD: {}s", mttd["p95_seconds"]));
    }
    lines.push(String::new());
    lines.push("Detected techniques (slowest first):".into());
    let detected = brief["detected_techniques"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if detected.is_empty() {
        lines.push("   (none)".into());
    } else {
        for item in detected {
            lines.push(format!(
                "   {} — fired in {}s (rule {})",
                item["technique"].as_str().unwrap_or(""),
                item["mttd_seconds"],
                item["rule_id"].as_str().unwrap_or("")
            ));
        }
    }
    lines.push(String::new());
    lines.push("Detection gaps:".into());
    let gaps = brief["detection_gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if gaps.is_empty() {
        lines.push("   (none — full coverage)".into());
    } else {
        for gap in gaps {
            let techniques = gap["techniques"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "no technique mapped".into());
            lines.push(format!(
                "   {} [{}] — no detection fired",
                gap["finding"].as_str().unwrap_or(""),
                techniques
            ));
        }
    }
    let rules = brief["deployed_rules"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !rules.is_empty() {
        lines.push(String::new());
        lines.push("Deployed detections:".into());
        for rule in rules {
            let target = rule["siem_target"].as_str().unwrap_or("");
            let status = rule["status"].as_str().unwrap_or("");
            lines.push(format!(
                "   {} -> {} ({})",
                rule["rule_id"].as_str().unwrap_or(""),
                if target.is_empty() { "unsent" } else { target },
                if status.is_empty() { "?" } else { status }
            ));
        }
    }
    lines.join("\n")
}

fn props<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn python_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

fn json_f64(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_i64().map(|n| n as f64))
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    let mid = ordered.len() / 2;
    if ordered.len() % 2 == 1 {
        Some(ordered[mid])
    } else {
        Some((ordered[mid - 1] + ordered[mid]) / 2.0)
    }
}

fn percentile(values: &[f64], q: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    if ordered.len() == 1 {
        return ordered[0];
    }
    let idx = q * (ordered.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = (lo + 1).min(ordered.len() - 1);
    ordered[lo] + (ordered[hi] - ordered[lo]) * (idx - lo as f64)
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round_ties_even() / 100.0
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round_ties_even() / 10.0
}

fn unix_now() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blue;
    use crate::roles;
    use quantum_agent_harness::prelude::{BackendRef, StateBackend};
    use std::{fs, sync::Arc};

    fn finding(label: &str, technique: &str) -> Node {
        Node::make(
            "Finding",
            label,
            label,
            props([
                ("technique_id", json!(technique)),
                ("severity", json!("high")),
            ]),
        )
    }

    #[test]
    fn scan_records_idempotent_detections_and_brief_lists_gaps() {
        let workspace = tempfile::tempdir().unwrap();
        let sessions = workspace.path().join(".sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::write(
            sessions.join("pane.log"),
            "2026-01-02T03:04:05Z GetUserSPNs.py -request\n",
        )
        .unwrap();
        let mut graph = KnowledgeGraph::default();
        let caught = finding("Kerberoast SPN", "T1558.003");
        let missed = finding("Open redirect", "T601");
        graph.nodes.insert(caught.id.clone(), caught);
        graph.nodes.insert(missed.id.clone(), missed);

        let first = scan_and_record(
            &mut graph,
            workspace.path().to_str().unwrap(),
            "",
            1_767_322_000.0,
        );
        assert_eq!(first["rules_loaded"], 10);
        assert_eq!(first["events_scanned"], 1);
        assert_eq!(first["detections"], 1);
        assert_eq!(first["findings_detected"], 1);
        assert_eq!(first["detection_gaps"], json!(["Open redirect"]));
        let fired = graph.by_kind("DetectionFired");
        assert_eq!(fired.len(), 1);
        let first_ts = fired[0].props["detection_ts"].clone();

        let second = scan_and_record(
            &mut graph,
            workspace.path().to_str().unwrap(),
            "",
            1_767_322_050.0,
        );
        assert_eq!(second["detections"], 1);
        let fired = graph.by_kind("DetectionFired");
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].props["detection_ts"], first_ts);

        let brief = build_defense_brief(&graph, "acme");
        assert_eq!(brief["coverage"]["detected_pct"], 50.0);
        assert_eq!(brief["detection_gaps"][0]["finding"], "Open redirect");
        let markdown = render_brief_markdown(&brief);
        assert!(markdown.contains("Engagement: acme"));
        assert!(markdown.contains("Open redirect"));
        assert!(markdown.contains("T1558.003"));
    }

    #[test]
    fn tools_stay_unattached_and_autobot_keeps_five_sensors() {
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_owned()).collect();
        assert_eq!(names, ["blue_cell_scan", "defense_brief"]);
        let sensors: Vec<_> = blue::tools::tools()
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        assert_eq!(
            sensors,
            [
                "blue_sensor_scan",
                "blue_sensor_events",
                "blue_sensor_search",
                "blue_sensor_timeline",
                "blue_sensor_body",
            ]
        );
        let backend: BackendRef = Arc::new(StateBackend);
        for spec in roles::builtin_roster().specs {
            for inventory in [
                roles::standard_tools(&spec.name, &[], &[], &[], &backend),
                roles::tools_for_role(&spec.name, &[], &[], &[], &backend),
            ] {
                assert!(
                    inventory.iter().all(|tool| {
                        tool.name() != "blue_cell_scan" && tool.name() != "defense_brief"
                    }),
                    "{} attached a defense coverage tool",
                    spec.name
                );
            }
        }
    }

    #[tokio::test]
    async fn scan_and_brief_fail_closed_without_neo4j() {
        if persist::neo4j_missing_vars().is_empty() {
            return;
        }
        let state = json!({"engagement_name": "acme"});
        let scan = run_scan(&state, "/tmp", "", 1.0).await.unwrap_err();
        assert!(scan.contains("KGStore missing required env vars"));
        let brief = run_brief(&state, "acme").await.unwrap_err();
        assert!(brief.contains("KGStore missing required env vars"));
    }

    #[tokio::test]
    #[ignore = "needs a live Neo4j and DECEPTICON_NEO4J_*"]
    async fn live_scan_persists_then_brief_reads_coverage() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir_all(workspace.path().join(".sessions")).unwrap();
        fs::write(
            workspace.path().join(".sessions/pane.log"),
            "2026-01-02T03:04:05Z GetUserSPNs.py -request\n",
        )
        .unwrap();
        let state = json!({
            "engagement_name": std::env::var("DECEPTICON_ENGAGEMENT").unwrap_or_else(|_| "blue-defense-live".into()),
            "workspace_path": workspace.path().to_str().unwrap(),
        });
        let summary = run_scan(
            &state,
            workspace.path().to_str().unwrap(),
            "",
            1_767_324_000.0,
        )
        .await
        .expect("live scan");
        assert_eq!(summary["detections"], 1);
        let again = run_scan(
            &state,
            workspace.path().to_str().unwrap(),
            "",
            1_767_322_090.0,
        )
        .await
        .expect("repeat scan");
        assert_eq!(again["detections"], 1);
        let brief = run_brief(&state, "acme").await.expect("brief");
        assert!(
            brief["markdown"]
                .as_str()
                .unwrap()
                .contains("Engagement: acme")
        );
        assert_eq!(brief["detected_techniques"][0]["technique"], "T1558.003");

        let scan_text = invoke_tool(
            "blue_cell_scan",
            json!({"workspace_path": workspace.path().to_str().unwrap()}),
            &state,
        )
        .await;
        let scan_json = tool_json(&scan_text);
        assert_eq!(scan_json["detections"], 1);
        let brief_text =
            invoke_tool("defense_brief", json!({"engagement_name": "acme"}), &state).await;
        let brief_json = tool_json(&brief_text);
        assert_eq!(
            brief_json["detected_techniques"][0]["technique"],
            "T1558.003"
        );
        assert!(
            brief_json["detection_gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap["finding"] == "Open redirect")
        );
    }

    async fn invoke_tool(name: &str, args: Value, state: &Value) -> String {
        use crate::{AgentBuild, build_agent};
        use quantum_agent_harness::prelude::{
            BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
        };
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "call-1")]),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use the tool.".into(),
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
        let mut invoke_state = state.clone();
        invoke_state["messages"] = json!([{"role":"user","content":"go"}]);
        let output = Arc::new(graph)
            .invoke(invoke_state)
            .await
            .expect("invoke")
            .value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["tool_call_id"] == "call-1")
            .expect("tool message");
        messages::content_text(message)
    }

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        let body = trimmed
            .strip_prefix("<untrusted_tool_output>")
            .and_then(|inner| inner.strip_suffix("</untrusted_tool_output>"))
            .unwrap_or(trimmed)
            .trim();
        serde_json::from_str(body).unwrap_or_else(|error| panic!("tool json {error}: {text}"))
    }
}
