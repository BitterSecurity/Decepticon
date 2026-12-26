//! Unattached Quantum port of Python `kg_dedupe_findings`.
//!
//! Role inventories do not register this tool. The report is read-only.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use neo4rs::{ConfigBuilder, Graph, Row, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use super::kg_candidate::engagement;
use super::kg_record::{CANONICAL_KINDS, legacy_id};

const DEDUPE_DOC: &str = "Report likely-duplicate finding/vulnerability clusters (read-only).\n\nWHEN TO USE: Before writing a report, to surface findings that describe\nthe SAME underlying bug but were recorded as separate nodes by\ndifferent agents (recon / exploit / analyst / vulnresearch). Decepticon\nalready dedups byte-identical writes by node id; this catches semantic\nduplicates — same host/endpoint/CWE, different wording.\n\nHOW IT WORKS: walks Finding and Vulnerability nodes and groups them with\na cheap deterministic pre-filter (same kind plus overlapping CWE,\nnormalized host, or normalized endpoint). It is REPORT-ONLY: no nodes\nare deleted or mutated. Merging duplicates is a deliberate follow-up.\n\nArgs:\n    min_cluster_size: Minimum members for a cluster to be reported\n        (default 2; values below 2 are clamped to 2).\n\nReturns:\n    JSON with the number of finding nodes scanned, the duplicate\n    clusters found, and how many nodes are involved in duplicates.";

const HOST_PROP_KEYS: &[&str] = &["host", "hostname", "target", "ip"];
const ENDPOINT_PROP_KEYS: &[&str] = &["endpoint", "url", "matched_at", "message", "file"];
const LEGACY_ENGAGEMENT: &str = "legacy";

#[derive(Clone, Debug)]
struct FindingNode {
    id: String,
    kind: String,
    label: String,
    props: Map<String, Value>,
}

#[derive(Clone, Debug)]
struct Signature {
    kind: String,
    host: String,
    endpoint: String,
    cwes: BTreeSet<String>,
}

trait GraphStore: Send + Sync {
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<Vec<FindingNode>, String>>;
}

fn is_finding_kind(kind: &str) -> bool {
    kind == "Finding" || kind == "Vulnerability"
}

fn first_str_prop(node: &FindingNode, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(value)) = node.props.get(*key)
            && !value.trim().is_empty()
        {
            return value.trim().to_lowercase();
        }
    }
    String::new()
}

fn strip_scheme(value: &str) -> String {
    static SCHEME: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let scheme = SCHEME.get_or_init(|| Regex::new(r"^[a-z][a-z0-9+.\-]*://").expect("scheme"));
    scheme.replace(value, "").into_owned()
}

fn normalize_host(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut value = strip_scheme(&raw.trim().to_lowercase());
    if let Some((_, rest)) = value.rsplit_once('@') {
        value = rest.to_owned();
    }
    value = value.split('/').next().unwrap_or("").to_owned();
    value = value.split('?').next().unwrap_or("").to_owned();
    if value.matches(':').count() == 1 {
        value = value.split(':').next().unwrap_or("").to_owned();
    }
    value.trim_end_matches('.').to_owned()
}

fn normalize_endpoint(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut value = strip_scheme(&raw.trim().to_lowercase());
    if let Some((_, rest)) = value.rsplit_once('@') {
        value = rest.to_owned();
    }
    value = value.split('?').next().unwrap_or("").to_owned();
    value = value.split('#').next().unwrap_or("").to_owned();
    if let Some((authority, path)) = value.split_once('/') {
        let mut authority = authority.to_owned();
        if authority.matches(':').count() == 1 {
            authority = authority.split(':').next().unwrap_or("").to_owned();
        }
        value = format!("{authority}/{path}");
    } else if value.matches(':').count() == 1 {
        value = value.split(':').next().unwrap_or("").to_owned();
    }
    value.trim_end_matches('/').to_owned()
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

fn extract_cwes(node: &FindingNode) -> BTreeSet<String> {
    static CWE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let pattern = CWE.get_or_init(|| Regex::new(r"(?i)cwe[-_ ]?(\d+)").expect("cwe"));
    let mut candidates = Vec::new();
    match node.props.get("cwe") {
        Some(Value::String(text)) => candidates.push(text.clone()),
        Some(Value::Array(items)) => {
            candidates.extend(items.iter().map(python_str));
        }
        _ => {}
    }
    let message = match node.props.get("message") {
        Some(value) if !matches!(value, Value::Null) => python_str(value),
        _ => String::new(),
    };
    let haystack = format!("{} {} {}", candidates.join(" "), node.label, message);
    let mut found = BTreeSet::new();
    for capture in pattern.captures_iter(&haystack) {
        if let Ok(number) = capture[1].parse::<u64>() {
            found.insert(format!("CWE-{number}"));
        }
    }
    found
}

fn signature(node: &FindingNode) -> Signature {
    let mut host = normalize_host(&first_str_prop(node, HOST_PROP_KEYS));
    let endpoint = normalize_endpoint(&first_str_prop(node, ENDPOINT_PROP_KEYS));
    if host.is_empty() && !endpoint.is_empty() {
        host = normalize_host(&endpoint);
    }
    Signature {
        kind: node.kind.clone(),
        host,
        endpoint,
        cwes: extract_cwes(node),
    }
}

fn prefilter(candidate: &FindingNode, other: &FindingNode) -> bool {
    if candidate.id == other.id {
        return false;
    }
    let left = signature(candidate);
    let right = signature(other);
    if left.kind != right.kind || !is_finding_kind(&left.kind) {
        return false;
    }
    if !left.cwes.is_empty()
        && !right.cwes.is_empty()
        && left.cwes.intersection(&right.cwes).next().is_some()
    {
        return true;
    }
    if !left.host.is_empty() && left.host == right.host {
        return true;
    }
    if !left.endpoint.is_empty() && left.endpoint == right.endpoint {
        return true;
    }
    false
}

fn find_root(parent: &mut HashMap<String, String>, node_id: &str) -> String {
    let mut root = node_id.to_owned();
    while parent.get(&root).map(String::as_str) != Some(root.as_str()) {
        root = parent.get(&root).cloned().unwrap_or_else(|| root.clone());
    }
    let mut current = node_id.to_owned();
    while current != root {
        let next = parent
            .get(&current)
            .cloned()
            .unwrap_or_else(|| current.clone());
        parent.insert(current, root.clone());
        current = next;
    }
    root
}

fn cluster_by_prefilter(nodes: &[FindingNode]) -> Vec<Vec<FindingNode>> {
    let finding_nodes: Vec<FindingNode> = nodes
        .iter()
        .filter(|node| is_finding_kind(&node.kind))
        .cloned()
        .collect();
    let mut parent: HashMap<String, String> = finding_nodes
        .iter()
        .map(|node| (node.id.clone(), node.id.clone()))
        .collect();
    for (index, left) in finding_nodes.iter().enumerate() {
        for right in finding_nodes.iter().skip(index + 1) {
            if prefilter(left, right) {
                let left_root = find_root(&mut parent, &left.id);
                let right_root = find_root(&mut parent, &right.id);
                if left_root != right_root {
                    parent.insert(left_root, right_root);
                }
            }
        }
    }
    let mut grouped: HashMap<String, Vec<FindingNode>> = HashMap::new();
    for node in finding_nodes {
        let root = find_root(&mut parent, &node.id);
        grouped.entry(root).or_default().push(node);
    }
    grouped
        .into_values()
        .filter(|members| members.len() > 1)
        .collect()
}

fn cluster_summary(members: &[FindingNode]) -> Value {
    let mut ordered = members.to_vec();
    ordered.sort_by(|left, right| left.id.cmp(&right.id));
    let canonical = &ordered[0];
    let sig = signature(canonical);
    json!({
        "canonical_id": canonical.id,
        "kind": canonical.kind,
        "host": sig.host,
        "endpoint": sig.endpoint,
        "cwes": sig.cwes.iter().cloned().collect::<Vec<_>>(),
        "size": ordered.len(),
        "members": ordered.iter().map(|node| json!({
            "id": node.id,
            "kind": node.kind,
            "label": node.label,
            "severity": node.props.get("severity").cloned().unwrap_or(Value::Null),
        })).collect::<Vec<_>>(),
    })
}

fn dedupe_report(nodes: &[FindingNode], threshold: i64) -> Value {
    let finding_nodes: Vec<&FindingNode> = nodes
        .iter()
        .filter(|node| is_finding_kind(&node.kind))
        .collect();
    let mut summaries: Vec<Value> = cluster_by_prefilter(nodes)
        .into_iter()
        .filter(|cluster| cluster.len() as i64 >= threshold)
        .map(|cluster| cluster_summary(&cluster))
        .collect();
    summaries.sort_by(|left, right| {
        let left_size = left["size"].as_u64().unwrap_or(0);
        let right_size = right["size"].as_u64().unwrap_or(0);
        right_size.cmp(&left_size).then_with(|| {
            left["canonical_id"]
                .as_str()
                .unwrap_or("")
                .cmp(right["canonical_id"].as_str().unwrap_or(""))
        })
    });
    let duplicate_nodes: u64 = summaries
        .iter()
        .map(|summary| summary["size"].as_u64().unwrap_or(0))
        .sum();
    json!({
        "scanned_findings": finding_nodes.len(),
        "duplicate_clusters": summaries.len(),
        "duplicate_nodes": duplicate_nodes,
        "clusters": summaries,
    })
}

fn dump_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn clamp_threshold(min_cluster_size: i64) -> i64 {
    min_cluster_size.max(2)
}

fn parse_min_cluster_size(args: &Map<String, Value>) -> Result<i64, Fail> {
    match args.get("min_cluster_size") {
        None => Ok(2),
        Some(Value::Number(number)) => number.as_i64().ok_or_else(|| {
            Fail::Py(
                "ValidationError",
                "1 validation error for kg_dedupe_findings\nmin_cluster_size\n  Input should be a valid integer [type=int_type]".into(),
            )
        }),
        Some(_) => Err(Fail::Py(
            "ValidationError",
            "1 validation error for kg_dedupe_findings\nmin_cluster_size\n  Input should be a valid integer [type=int_type]".into(),
        )),
    }
}

fn graph_fail(error: String) -> Fail {
    if error.starts_with("KGStore missing required env vars") {
        Fail::Py("KGStoreConfigError", error)
    } else {
        Fail::Py("KGStoreUnavailableError", error)
    }
}

fn engagement_label(state: &Value) -> Result<String, Fail> {
    match engagement(state) {
        Ok(label) => Ok(label.to_owned()),
        Err(_)
            if state
                .get("kg_engagement")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
                && state
                    .get("engagement_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .is_empty() =>
        {
            Ok(LEGACY_ENGAGEMENT.to_owned())
        }
        Err(error) => Err(Fail::Py("ValueError", error)),
    }
}

async fn run_tool(
    args: Map<String, Value>,
    state: Value,
    store: Arc<dyn GraphStore>,
) -> Result<String, Fail> {
    let threshold = clamp_threshold(parse_min_cluster_size(&args)?);
    let engagement = engagement_label(&state)?;
    let nodes = store.load(&engagement).await.map_err(graph_fail)?;
    Ok(dump_json(&dedupe_report(&nodes, threshold)))
}

fn tool_with_store(store: Arc<dyn GraphStore>) -> ToolRef {
    tool_fn(
        "kg_dedupe_findings",
        DEDUPE_DOC,
        json!({
            "type": "object",
            "properties": {
                "min_cluster_size": {"type": "integer", "default": 2}
            }
        }),
        move |args, runtime| {
            let store = store.clone();
            async move {
                run_tool(args, runtime.state.clone(), store)
                    .await
                    .map(Value::String)
            }
        },
    )
    .into_ref()
}

/// Unattached production constructor.
pub fn tools() -> Vec<ToolRef> {
    vec![tool_with_store(Arc::new(Neo4jGraphStore::default()))]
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

fn strip_reserved(map: &mut Map<String, Value>) {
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
}

impl GraphStore for Neo4jGraphStore {
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<Vec<FindingNode>, String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let mut nodes = Vec::new();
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
                let kind: String = field(&row, "kind").unwrap_or_default();
                if !CANONICAL_KINDS.contains(&kind.as_str()) {
                    continue;
                }
                let key: String = field(&row, "key").unwrap_or_default();
                let stored: Option<String> = field(&row, "id").ok();
                let id = stored
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&kind, &key));
                let label_raw: String = field(&row, "label").unwrap_or_default();
                let label = if !label_raw.is_empty() {
                    label_raw
                } else if !key.is_empty() {
                    key.clone()
                } else {
                    kind.clone()
                };
                let mut props: Value = field(&row, "props")?;
                let map = props
                    .as_object_mut()
                    .ok_or("KG node properties were not an object")?;
                let legacy = map
                    .get("_legacy_id")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                strip_reserved(map);
                if !key.is_empty() {
                    map.insert("key".into(), Value::String(key));
                }
                nodes.push(FindingNode {
                    id: legacy.unwrap_or(id),
                    kind,
                    label,
                    props: map.clone(),
                });
            }
            Ok(nodes)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::const_new(());

    fn node(id: &str, kind: &str, label: &str, props: Value) -> FindingNode {
        FindingNode {
            id: id.into(),
            kind: kind.into(),
            label: label.into(),
            props: props.as_object().cloned().unwrap_or_default(),
        }
    }

    fn same_bug() -> Vec<FindingNode> {
        vec![
            node(
                "704149fcebfd869d",
                "Vulnerability",
                "SQL injection in login form",
                json!({"host":"api.example.com","cwe":["CWE-89"],"severity":"high","message":"error-based SQLi on /login id param"}),
            ),
            node(
                "1f8296522ecd96e6",
                "Vulnerability",
                "Database injection via authentication endpoint",
                json!({"host":"https://API.example.com:443/login","cwe":["CWE-89"],"severity":"high","message":"union-based injection reachable from auth flow"}),
            ),
        ]
    }

    #[test]
    fn same_bug_forms_one_cluster() {
        let report = dedupe_report(&same_bug(), 2);
        assert_eq!(report["scanned_findings"], 2);
        assert_eq!(report["duplicate_clusters"], 1);
        assert_eq!(report["duplicate_nodes"], 2);
        assert_eq!(report["clusters"][0]["canonical_id"], "1f8296522ecd96e6");
        assert_eq!(report["clusters"][0]["host"], "api.example.com");
        assert_eq!(
            report["clusters"][0]["endpoint"],
            "union-based injection reachable from auth flow"
        );
        assert_eq!(report["clusters"][0]["cwes"], json!(["CWE-89"]));
    }

    #[test]
    fn distinct_findings_report_no_cluster() {
        let nodes = vec![
            node(
                "a",
                "Vulnerability",
                "SQL injection in login form",
                json!({"host":"api.example.com","cwe":["CWE-89"],"severity":"high"}),
            ),
            node(
                "b",
                "Vulnerability",
                "Reflected XSS in search box",
                json!({"host":"shop.other-site.net","cwe":["CWE-79"],"severity":"medium"}),
            ),
        ];
        let report = dedupe_report(&nodes, 2);
        assert_eq!(report["scanned_findings"], 2);
        assert_eq!(report["duplicate_clusters"], 0);
        assert_eq!(report["clusters"], json!([]));
    }

    #[test]
    fn endpoint_overlap_clusters_without_explicit_host() {
        let nodes = vec![
            node(
                "37a14462800701b2",
                "Finding",
                "IDOR on order endpoint",
                json!({"url":"https://shop.example.com/api/orders/1?token=aaa"}),
            ),
            node(
                "dc3240763d36bf59",
                "Finding",
                "Broken access control reading orders",
                json!({"url":"http://shop.example.com/api/orders/1?token=bbb"}),
            ),
        ];
        let report = dedupe_report(&nodes, 2);
        assert_eq!(report["duplicate_clusters"], 1);
        assert_eq!(report["clusters"][0]["host"], "shop.example.com");
        assert_eq!(
            report["clusters"][0]["endpoint"],
            "shop.example.com/api/orders/1"
        );
        assert_eq!(report["clusters"][0]["members"][0]["severity"], Value::Null);
    }

    #[test]
    fn min_cluster_size_below_two_is_clamped() {
        assert_eq!(clamp_threshold(1), 2);
        assert_eq!(clamp_threshold(0), 2);
        assert_eq!(clamp_threshold(-4), 2);
        let report = dedupe_report(&same_bug(), clamp_threshold(1));
        assert_eq!(report["duplicate_clusters"], 1);
        let dropped = dedupe_report(&same_bug(), clamp_threshold(3));
        assert_eq!(dropped["duplicate_clusters"], 0);
    }

    #[test]
    fn empty_graph_dumps_python_json() {
        let dump = dump_json(&dedupe_report(&[], 2));
        assert_eq!(
            dump,
            "{\n  \"scanned_findings\": 0,\n  \"duplicate_clusters\": 0,\n  \"duplicate_nodes\": 0,\n  \"clusters\": []\n}"
        );
    }

    #[test]
    fn cwe_leading_zeros_collapse() {
        let nodes = vec![
            node("a", "Finding", "one", json!({"cwe":"CWE-089","host":"h"})),
            node(
                "b",
                "Finding",
                "two",
                json!({"cwe":["cwe 89"],"host":"other"}),
            ),
        ];
        let report = dedupe_report(&nodes, 2);
        assert_eq!(report["duplicate_clusters"], 1);
        assert_eq!(report["clusters"][0]["cwes"], json!(["CWE-89"]));
    }

    struct FailingStore {
        error: String,
    }

    impl GraphStore for FailingStore {
        fn load<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<Vec<FindingNode>, String>> {
            let error = self.error.clone();
            Box::pin(async move { Err(error) })
        }
    }

    #[tokio::test]
    async fn missing_env_is_kgstore_config_error() {
        let error = run_tool(
            Map::new(),
            json!({}),
            Arc::new(FailingStore {
                error: "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD".into(),
            }),
        )
        .await
        .expect_err("config error");
        let Fail::Py(kind, message) = error else {
            panic!("expected python fail");
        };
        assert_eq!(kind, "KGStoreConfigError");
        assert_eq!(
            message,
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
        );
    }

    #[tokio::test]
    async fn unset_neo4j_env_raises_config_error() {
        let _guard = ENV_LOCK.lock().await;
        let keys = [
            "DECEPTICON_NEO4J_URI",
            "DECEPTICON_NEO4J_USER",
            "DECEPTICON_NEO4J_PASSWORD",
        ];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| (*key, std::env::var(key).ok()))
            .collect();
        for key in keys {
            unsafe { std::env::remove_var(key) };
        }
        let error = run_tool(Map::new(), json!({}), Arc::new(Neo4jGraphStore::default()))
            .await
            .expect_err("unset neo4j");
        for (key, value) in saved {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
        let Fail::Py(kind, message) = error else {
            panic!("expected python fail");
        };
        assert_eq!(kind, "KGStoreConfigError");
        assert_eq!(
            message,
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
        );
    }

    #[test]
    fn tools_registers_unattached_name() {
        let registered = tools();
        assert_eq!(registered.len(), 1);
        assert_eq!(registered[0].name(), "kg_dedupe_findings");
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        use crate::roles;
        use quantum_agent_harness::prelude::{BackendRef, StateBackend};
        let backend: BackendRef = Arc::new(StateBackend);
        for role in [
            "analyst",
            "recon",
            "exploit",
            "finding_reporter",
            "finding_verifier",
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
                assert!(
                    !names
                        .iter()
                        .any(|attached| attached == "kg_dedupe_findings"),
                    "{role} attached kg_dedupe_findings"
                );
            }
        }
    }

    async fn invoke_live(engagement: &str, args: Value) -> Result<String, String> {
        use crate::{AgentBuild, build_agent};
        use quantum_agent_harness::prelude::{
            BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
        };
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_dedupe_findings",
                        args,
                        "dedupe-1",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use research tools as data.".into(),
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
        let output = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Dedupe"}],
                "engagement_name": engagement
            }))
            .await
            .map_err(|error| format!("{error:?}"))?
            .value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("dedupe-1"))
            .unwrap();
        let text = messages::content_text(message);
        Ok(text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(&text)
            .to_owned())
    }

    #[tokio::test]
    #[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
    async fn live_tool_dumps_match_seeded_engagements() {
        for key in [
            "DECEPTICON_NEO4J_URI",
            "DECEPTICON_NEO4J_USER",
            "DECEPTICON_NEO4J_PASSWORD",
        ] {
            assert!(
                std::env::var(key)
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .is_some(),
                "{key} must be set"
            );
        }
        let dir = std::env::var("KG_DEDUPE_DUMP_DIR").expect("KG_DEDUPE_DUMP_DIR");
        std::fs::create_dir_all(&dir).expect("dump dir");
        let cases = [
            ("empty", "dedupe-empty", json!({})),
            ("dup", "dedupe-dup", json!({})),
            ("clamp", "dedupe-dup", json!({"min_cluster_size": 1})),
            ("size3", "dedupe-dup", json!({"min_cluster_size": 3})),
            ("distinct", "dedupe-distinct", json!({})),
            ("endpoint", "dedupe-endpoint", json!({})),
            ("unicode", "dedupe-unicode", json!({})),
        ];
        for (name, engagement, args) in cases {
            let dump = invoke_live(engagement, args).await.expect(name);
            std::fs::write(format!("{dir}/quantum-{name}.json"), dump.as_bytes())
                .expect("write dump");
        }
    }

    #[tokio::test]
    async fn unset_neo4j_tool_invoke_raises_config_error() {
        let _guard = ENV_LOCK.lock().await;
        let keys = [
            "DECEPTICON_NEO4J_URI",
            "DECEPTICON_NEO4J_USER",
            "DECEPTICON_NEO4J_PASSWORD",
        ];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| (*key, std::env::var(key).ok()))
            .collect();
        for key in keys {
            unsafe { std::env::remove_var(key) };
        }
        let result = invoke_live("dedupe-empty", json!({})).await;
        for (key, value) in saved {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
        let text = result.expect_err("unset neo4j invoke");
        assert!(text.contains("KGStoreConfigError"), "{text}");
        assert!(
            text.contains(
                "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
            ),
            "{text}"
        );
    }
}
