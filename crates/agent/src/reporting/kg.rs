use std::collections::BTreeMap;

use indexmap::IndexMap;
use neo4rs::{ConfigBuilder, Graph, Row, query};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

const NODE_KINDS: &[&str] = &[
    "Host",
    "Network",
    "Domain",
    "Service",
    "URL",
    "CloudResource",
    "Container",
    "User",
    "Group",
    "Credential",
    "Secret",
    "Session",
    "Vulnerability",
    "CVE",
    "Misconfiguration",
    "Weakness",
    "Repository",
    "SourceFile",
    "CodeLocation",
    "Contract",
    "Technique",
    "Entrypoint",
    "CrownJewel",
    "AttackPath",
    "Finding",
    "Candidate",
    "Hypothesis",
    "Patch",
    "DetectionFired",
    "DefenseAction",
    "ADUser",
    "ADComputer",
    "ADGroup",
    "ADDomain",
    "ADGPO",
    "ADOU",
    "ADContainer",
    "ADCertTemplate",
    "ADEnterpriseCA",
    "ADRootCA",
    "ADAIACA",
    "ADNTAuthStore",
    "ADIssuancePolicy",
    "ADLocalGroup",
    "Function",
    "StateVar",
    "Event",
    "CustomError",
    "Enum",
    "Struct",
    "Pragma",
    "Technology",
];

const EDGE_KINDS: &[&str] = &[
    "HOSTS",
    "RESOLVES_TO",
    "CONTAINS",
    "EXPOSES",
    "ROUTES_TO",
    "PART_OF",
    "MANAGES",
    "RUNS",
    "AUTHENTICATES_TO",
    "HAS_SESSION",
    "MEMBER_OF",
    "CAN_ACCESS",
    "ADMIN_TO",
    "OWNS",
    "GRANTS",
    "AFFECTS",
    "HAS_VULN",
    "EXPLOITS",
    "ENABLES",
    "LEAKS",
    "LEADS_TO",
    "DEFINED_IN",
    "INSTANCE_OF",
    "PIVOTS_TO",
    "ESCALATES_TO",
    "REACHES",
    "STARTS_AT",
    "STEP",
    "USES",
    "VALIDATES",
    "DERIVED_FROM",
    "PATCHES",
    "MAPS_TO",
    "DETECTED",
    "USES_RULE",
    "ALLOWED_TO_DELEGATE",
    "ALLOWED_TO_ACT",
    "HAS_SID_HISTORY",
    "GP_LINK",
    "PUBLISHED_TO",
    "HOSTS_CA_SERVICE",
    "OID_GROUP_LINK",
    "ROOT_CA_FOR",
    "ISSUED_SIGNED_BY",
    "TRUSTED_FOR_NTAUTH",
    "DUMP_SMSA_PASSWORD",
    "MEMBER_OF_LOCAL_GROUP",
    "SAME_FOREST_TRUST",
    "CROSS_FOREST_TRUST",
    "ABUSE_TGT_DELEGATION",
    "SPOOF_SID_HISTORY",
    "ADCS_ESC1",
    "ADCS_ESC2",
    "ADCS_ESC3",
    "ADCS_ESC4",
    "ADCS_ESC5",
    "ADCS_ESC6A",
    "ADCS_ESC6B",
    "ADCS_ESC7",
    "ADCS_ESC8",
    "ADCS_ESC9A",
    "ADCS_ESC9B",
    "ADCS_ESC10A",
    "ADCS_ESC10B",
    "ADCS_ESC11",
    "ADCS_ESC12",
    "ADCS_ESC13",
    "ADCS_ESC14",
    "ADCS_ESC15",
    "ADCS_ESC16",
    "GOLDEN_CERT",
    "SYNC_LAPS_PASSWORD",
    "DCSYNC",
    "COERCE_AND_RELAY_NTLM_TO_ADCS",
    "COERCE_AND_RELAY_NTLM_TO_LDAP",
    "COERCE_AND_RELAY_NTLM_TO_LDAPS",
    "COERCE_AND_RELAY_NTLM_TO_SMB",
    "COERCE_TO_TGT",
    "HAS_TRUST_KEYS",
    "SYNCED_TO_ENTRA_USER",
    "SYNCED_TO_AD_USER",
    "WRITE_SPN",
    "READ_LAPS_PASSWORD",
    "READ_GMSA_PASSWORD",
    "ADD_KEY_CREDENTIAL_LINK",
    "ALL_EXTENDED_RIGHTS",
    "FORCE_CHANGE_PASSWORD",
    "MANAGE_CA",
    "MANAGE_CERTIFICATES",
    "GET_CHANGES",
    "GET_CHANGES_ALL",
    "OWNS_LIMITED_RIGHTS",
    "WRITE_OWNER_LIMITED_RIGHTS",
    "WRITE_DACL",
    "WRITE_OWNER",
    "GENERIC_ALL",
    "GENERIC_WRITE",
    "ADD_MEMBER",
    "ADD_SELF",
    "WRITE_GP_LINK",
    "WRITE_ACCOUNT_RESTRICTIONS",
    "CALLS",
];

const NODE_RESERVED: &[&str] = &[
    "engagement",
    "key",
    "label",
    "firstseen",
    "lastupdated",
    "created_by",
    "source_episode_id",
    "_legacy_id",
];

const EDGE_RESERVED: &[&str] = &[
    "engagement",
    "key",
    "firstseen",
    "lastupdated",
    "created_by",
    "source_episode_id",
    "weight",
];

const NODE_QUERY: &str = "MATCH (n) WHERE n.engagement = $engagement \
RETURN labels(n)[0] AS kind, \
       n.key AS key, \
       n.label AS label, \
       properties(n) AS props, \
       coalesce(n.firstseen, 0.0) AS created_at, \
       coalesce(n.lastupdated, 0.0) AS updated_at";

const EDGE_QUERY: &str = "MATCH (a)-[r]->(b) \
WHERE a.engagement = $engagement AND r.engagement = $engagement \
  AND b.engagement = $engagement \
RETURN labels(a)[0] AS src_kind, \
       a.key AS src_key, \
       labels(b)[0] AS dst_kind, \
       b.key AS dst_key, \
       type(r) AS kind, \
       coalesce(r.weight, 1.0) AS weight, \
       properties(r) AS props, \
       coalesce(r.firstseen, 0.0) AS created_at";

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub props: Map<String, Value>,
    pub created_at: f64,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub id: String,
    pub src: String,
    pub dst: String,
    pub kind: String,
    pub weight: f64,
    pub props: Map<String, Value>,
    pub created_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeGraph {
    pub nodes: IndexMap<String, Node>,
    pub edges: IndexMap<String, Edge>,
}

impl Node {
    pub fn make(kind: &str, label: &str, key: &str, props: Map<String, Value>) -> Self {
        let mut props = props;
        props.insert("key".into(), Value::String(key.to_owned()));
        Self {
            id: node_id(kind, key),
            kind: kind.to_owned(),
            label: label.to_owned(),
            props,
            created_at: 0.0,
            updated_at: 0.0,
        }
    }
}

impl Edge {
    pub fn make(src: &str, dst: &str, kind: &str, weight: f64, props: Map<String, Value>) -> Self {
        Self {
            id: edge_id(src, dst, kind, ""),
            src: src.to_owned(),
            dst: dst.to_owned(),
            kind: kind.to_owned(),
            weight,
            props,
            created_at: 0.0,
        }
    }
}

impl KnowledgeGraph {
    pub fn by_kind(&self, kind: &str) -> Vec<&Node> {
        let mut nodes: Vec<_> = self
            .nodes
            .values()
            .filter(|node| node.kind == kind)
            .collect();
        nodes.sort_by(|left, right| left.created_at.total_cmp(&right.created_at));
        nodes
    }

    pub fn stats(&self) -> BTreeMap<String, i64> {
        let mut counts = BTreeMap::new();
        counts.insert("nodes".into(), self.nodes.len() as i64);
        counts.insert("edges".into(), self.edges.len() as i64);
        for node in self.nodes.values() {
            *counts.entry(format!("node.{}", node.kind)).or_insert(0) += 1;
        }
        for edge in self.edges.values() {
            *counts.entry(format!("edge.{}", edge.kind)).or_insert(0) += 1;
        }
        counts
    }
}

pub fn node_id(kind: &str, key: &str) -> String {
    sha1_16(&format!("{kind}::{key}"))
}

fn edge_id(src: &str, dst: &str, kind: &str, key: &str) -> String {
    sha1_16(&format!("{src}->{kind}->{dst}::{key}"))
}

fn sha1_16(input: &str) -> String {
    let digest = Sha1::digest(input.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("JSON value")
}

pub fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Bool(true) => true,
    }
}

pub fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(value) => value.clone(),
        Value::Number(number) => python_number(number),
        Value::Array(_) | Value::Object(_) => python_repr(value),
    }
}

fn python_number(number: &serde_json::Number) -> String {
    if let Some(integer) = number.as_i64() {
        return integer.to_string();
    }
    if let Some(unsigned) = number.as_u64() {
        return unsigned.to_string();
    }
    match number.as_f64() {
        Some(float) if float.is_finite() && float.fract() == 0.0 => format!("{float:.1}"),
        Some(float) => float.to_string(),
        None => number.to_string(),
    }
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::String(value) => python_quote(value),
        Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(python_repr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("{}: {}", python_quote(key), python_repr(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => python_str(other),
    }
}

fn python_quote(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::from(quote);
    for character in value.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            character if character == quote => {
                result.push('\\');
                result.push(character);
            }
            character => result.push(character),
        }
    }
    result.push(quote);
    result
}

pub fn prop_or_empty<'a>(props: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    props.get(key).filter(|value| python_truthy(value))
}

pub fn chars_prefix(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

pub fn active_engagement() -> Option<String> {
    let label = std::env::var("DECEPTICON_ENGAGEMENT").unwrap_or_default();
    let label = label.trim();
    valid_engagement(label).then(|| label.to_owned())
}

pub fn valid_engagement(label: &str) -> bool {
    let bytes = label.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Run state wins over the process env, as with Python's engagement contextvar.
pub fn run_engagement(state: &Value) -> Result<Option<String>, String> {
    let in_state = ["engagement_name", "kg_engagement"].iter().any(|key| {
        state
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|label| !label.is_empty())
    });
    if in_state {
        crate::research::kg_candidate::engagement(state).map(|label| Some(label.to_owned()))
    } else {
        Ok(active_engagement())
    }
}

pub async fn load_for_reporting(state: &Value) -> Result<KnowledgeGraph, String> {
    match run_engagement(state)? {
        Some(engagement) => load_engagement_graph(&engagement).await,
        None => Ok(KnowledgeGraph::default()),
    }
}

pub async fn load_engagement_graph(engagement: &str) -> Result<KnowledgeGraph, String> {
    let Some(config) = neo4j_config() else {
        return Ok(KnowledgeGraph::default());
    };
    if !valid_engagement(engagement) {
        return Err(format!(
            "invalid engagement label {engagement:?}; must match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}"
        ));
    }
    let graph = connect(config).await?;
    let mut loaded = KnowledgeGraph::default();
    load_nodes(&graph, engagement, &mut loaded).await?;
    load_edges(&graph, engagement, &mut loaded).await?;
    Ok(loaded)
}

struct Neo4jConfig {
    uri: String,
    user: String,
    password: String,
    database: String,
}

fn neo4j_config() -> Option<Neo4jConfig> {
    let required = |key: &str| {
        std::env::var(key)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    Some(Neo4jConfig {
        uri: required("DECEPTICON_NEO4J_URI")?,
        user: required("DECEPTICON_NEO4J_USER")?,
        password: required("DECEPTICON_NEO4J_PASSWORD")?,
        database: required("DECEPTICON_NEO4J_DATABASE").unwrap_or_else(|| "neo4j".into()),
    })
}

async fn connect(config: Neo4jConfig) -> Result<Graph, String> {
    let built = ConfigBuilder::default()
        .uri(config.uri)
        .user(config.user)
        .password(config.password)
        .db(config.database)
        .build()
        .map_err(|error| error.to_string())?;
    Graph::connect(built)
        .await
        .map_err(|error| format!("Neo4j connection failed: {error}"))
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

async fn load_nodes(
    graph: &Graph,
    engagement: &str,
    loaded: &mut KnowledgeGraph,
) -> Result<(), String> {
    for row in rows(graph, query(NODE_QUERY).param("engagement", engagement)).await? {
        if let Some(node) = node_from_row(&row)? {
            loaded.nodes.insert(node.id.clone(), node);
        }
    }
    Ok(())
}

async fn load_edges(
    graph: &Graph,
    engagement: &str,
    loaded: &mut KnowledgeGraph,
) -> Result<(), String> {
    for row in rows(graph, query(EDGE_QUERY).param("engagement", engagement)).await? {
        if let Some(edge) = edge_from_row(&row)? {
            loaded.edges.insert(edge.id.clone(), edge);
        }
    }
    Ok(())
}

fn node_from_row(row: &Row) -> Result<Option<Node>, String> {
    let kind: Value = field(row, "kind")?;
    let Some(kind) = kind.as_str() else {
        return Ok(None);
    };
    if !NODE_KINDS.contains(&kind) {
        return Ok(None);
    }
    let key = python_or_empty_string(&field::<Value>(row, "key")?);
    let label_raw = field::<Value>(row, "label")?;
    let label = if python_truthy(&label_raw) {
        python_str(&label_raw)
    } else if !key.is_empty() {
        key.clone()
    } else {
        kind.to_owned()
    };
    let raw_props = object_or_empty(field::<Value>(row, "props")?);
    let mut props = strip_reserved(&raw_props, NODE_RESERVED);
    let mut node = Node::make(kind, &label, &key, std::mem::take(&mut props));
    if let Some(Value::String(legacy)) = raw_props.get("_legacy_id")
        && !legacy.is_empty()
    {
        node.id = legacy.clone();
    }
    node.created_at = python_float_or_zero(&field::<Value>(row, "created_at")?);
    node.updated_at = python_float_or_zero(&field::<Value>(row, "updated_at")?);
    Ok(Some(node))
}

fn edge_from_row(row: &Row) -> Result<Option<Edge>, String> {
    let kind = field::<Value>(row, "kind")?;
    let src_kind = field::<Value>(row, "src_kind")?;
    let dst_kind = field::<Value>(row, "dst_kind")?;
    let src_key = field::<Value>(row, "src_key")?;
    let dst_key = field::<Value>(row, "dst_key")?;
    let (Some(kind), Some(src_kind), Some(dst_kind), Some(src_key), Some(dst_key)) = (
        kind.as_str(),
        src_kind.as_str(),
        dst_kind.as_str(),
        src_key.as_str(),
        dst_key.as_str(),
    ) else {
        return Ok(None);
    };
    if !EDGE_KINDS.contains(&kind)
        || !NODE_KINDS.contains(&src_kind)
        || !NODE_KINDS.contains(&dst_kind)
    {
        return Ok(None);
    }
    let src = node_id(src_kind, src_key);
    let dst = node_id(dst_kind, dst_key);
    let weight = python_float_or_one(&field::<Value>(row, "weight")?);
    let raw_props = object_or_empty(field::<Value>(row, "props")?);
    let props = strip_reserved(&raw_props, EDGE_RESERVED);
    let mut edge = Edge::make(&src, &dst, kind, weight, props);
    edge.created_at = python_float_or_zero(&field::<Value>(row, "created_at")?);
    Ok(Some(edge))
}

fn object_or_empty(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn strip_reserved(raw: &Map<String, Value>, reserved: &[&str]) -> Map<String, Value> {
    raw.iter()
        .filter(|(key, _)| !reserved.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn python_or_empty_string(value: &Value) -> String {
    if python_truthy(value) {
        python_str(value)
    } else {
        String::new()
    }
}

fn python_float_or_zero(value: &Value) -> f64 {
    if python_truthy(value) {
        value.as_f64().unwrap_or(0.0)
    } else {
        0.0
    }
}

fn python_float_or_one(value: &Value) -> f64 {
    if python_truthy(value) {
        value.as_f64().unwrap_or(1.0)
    } else {
        1.0
    }
}

pub fn json_markdown(markdown: String) -> String {
    python_json(&json!({"markdown": markdown}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    const REPORT_ENV_KEYS: [&str; 6] = [
        "DECEPTICON_ENGAGEMENT",
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
        "DECEPTICON_NEO4J_DATABASE",
        "DECEPTICON_WORKSPACE_PATH",
    ];

    pub struct ReportEnvGuard {
        _guard: MutexGuard<'static, ()>,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl Drop for ReportEnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => unsafe { std::env::set_var(key, value) },
                    None => unsafe { std::env::remove_var(key) },
                }
            }
        }
    }

    pub fn env_lock() -> ReportEnvGuard {
        let guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let saved = REPORT_ENV_KEYS
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        ReportEnvGuard {
            _guard: guard,
            saved,
        }
    }

    pub fn clear_report_env() {
        for key in REPORT_ENV_KEYS
            .iter()
            .filter(|key| **key != "DECEPTICON_WORKSPACE_PATH")
        {
            unsafe { std::env::remove_var(key) };
        }
    }

    #[test]
    fn node_id_matches_python_sha1() {
        assert_eq!(node_id("Finding", "finding-1"), "ce904eb0b11295b9");
        assert_eq!(node_id("Finding", "F"), "f2f6330dc24b27be");
    }

    #[test]
    fn json_keeps_hangul_and_indent() {
        assert_eq!(
            python_json(&json!({"markdown": "한글"})),
            "{\n  \"markdown\": \"한글\"\n}"
        );
    }

    #[test]
    fn run_state_engagement_is_used_without_the_env_var() {
        assert_eq!(
            run_engagement(&json!({"engagement_name": "acme"})),
            Ok(Some("acme".into()))
        );
        assert!(
            run_engagement(&json!({"engagement_name": "acme", "kg_engagement": "other"})).is_err()
        );
    }

    #[tokio::test]
    async fn no_engagement_returns_empty_graph() {
        let _guard = env_lock();
        clear_report_env();
        unsafe { std::env::set_var("DECEPTICON_NEO4J_URI", "bolt://127.0.0.1:1") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_USER", "neo4j") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_PASSWORD", "x") };
        let graph = load_for_reporting(&Value::Null).await.expect("empty graph");
        assert!(graph.nodes.is_empty() && graph.edges.is_empty());
        clear_report_env();
    }

    #[tokio::test]
    async fn missing_neo4j_env_returns_empty_graph() {
        let _guard = env_lock();
        clear_report_env();
        unsafe { std::env::set_var("DECEPTICON_ENGAGEMENT", "eng-ok") };
        let graph = load_for_reporting(&Value::Null).await.expect("empty graph");
        assert!(graph.nodes.is_empty());
        let graph = load_engagement_graph("bad label")
            .await
            .expect("missing env skips label check");
        assert!(graph.nodes.is_empty());
        clear_report_env();
    }

    #[tokio::test]
    async fn invalid_label_raises_when_store_is_configured() {
        let _guard = env_lock();
        clear_report_env();
        unsafe { std::env::set_var("DECEPTICON_NEO4J_URI", "bolt://127.0.0.1:1") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_USER", "neo4j") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_PASSWORD", "x") };
        let error = load_engagement_graph("bad label")
            .await
            .expect_err("invalid label");
        assert!(error.contains("invalid engagement label"), "{error}");
        clear_report_env();
    }

    #[tokio::test]
    async fn configured_unreachable_query_raises() {
        let _guard = env_lock();
        clear_report_env();
        unsafe { std::env::set_var("DECEPTICON_ENGAGEMENT", "eng-ok") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_URI", "bolt://127.0.0.1:1") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_USER", "neo4j") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_PASSWORD", "x") };
        let error = load_for_reporting(&Value::Null)
            .await
            .expect_err("unreachable Neo4j must raise");
        assert!(!error.is_empty(), "{error}");
        clear_report_env();
    }

    #[tokio::test]
    #[ignore = "requires a seeded Neo4j from the live reporting verification"]
    async fn live_seeded_engagement_matches_python_exporters() {
        let _guard = env_lock();
        clear_report_env();
        unsafe { std::env::set_var("DECEPTICON_ENGAGEMENT", "eng-ok") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_URI", "bolt://127.0.0.1:17687") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_USER", "neo4j") };
        unsafe { std::env::set_var("DECEPTICON_NEO4J_PASSWORD", "decepticon-graph") };
        let graph = load_for_reporting(&Value::Null).await.expect("live graph");
        assert_eq!(graph.nodes.len(), 3);
        assert!(graph.nodes.contains_key("legacyllegacy01"));
        assert!(!graph.nodes.contains_key("ce904eb0b11295b9"));
        let edge = graph.edges.values().next().expect("seeded edge");
        assert_eq!(edge.id, "311e61956dadd5c9");
        assert_eq!(edge.dst, "ce904eb0b11295b9");
        let missing =
            crate::reporting::hackerone::report_hackerone("ce904eb0b11295b9", &Value::Null)
                .await
                .expect("missing computed id");
        assert_eq!(
            missing,
            "{\n  \"error\": \"no node ce904eb0b11295b9 in graph\"\n}"
        );
        let found = crate::reporting::hackerone::report_hackerone("legacyllegacy01", &Value::Null)
            .await
            .expect("legacy id");
        assert_eq!(
            found,
            "{\n  \"id\": \"legacyllegacy01\",\n  \"markdown\": \"# Props title\\n\\n**Severity:** HIGH\\n\\n## Summary\\n_(pending)_\\n\\n## Steps to Reproduce\\n1. Run the PoC: ``curl x``\\n2. Observe the response matches the success patterns described above.\\n\\n## Impact\\nSignificant unauthorised access or integrity impact.\\n\\n## Proof of Concept\\n```\\ncurl x\\n```\\n\\n## Remediation\\n_(pending)_\\n\"\n}"
        );
        let csv = crate::reporting::bugcrowd::report_bugcrowd_csv("medium", &Value::Null)
            .await
            .expect("csv");
        assert_eq!(
            csv,
            "{\n  \"rows\": 2,\n  \"csv\": \"title,severity,cwe,url,description,recommendation,poc,cvss_vector,cvss_score\\r\\nSQL injection in login,high,,,,,curl x,,\\r\\nLabel title for csv,critical,,,,,,,\\r\\n\"\n}"
        );
        let executive = crate::reporting::executive::report_executive("Acme", &Value::Null)
            .await
            .expect("executive");
        assert_eq!(
            executive,
            "{\n  \"markdown\": \"# Acme — Executive Summary\\n\\n## Headline\\n1 total findings across the engagement:\\n- **CRITICAL**: 1\\n\\n## Top Critical Chains\\n- `chain-a` — cost 1.32, 4 hops\\n\\n## Validated Findings (1)\\n- [CRITICAL] Label title for csv\\n\\n## Graph Stats\\n- edge.STEP: 1\\n- edges: 1\\n- node.AttackPath: 1\\n- node.Finding: 1\\n- node.Vulnerability: 1\\n- nodes: 3\\n\"\n}"
        );
        let timeline = crate::reporting::timeline::report_timeline(&Value::Null)
            .await
            .expect("timeline");
        assert_eq!(
            timeline,
            "{\n  \"count\": 5,\n  \"events\": [\n    {\n      \"ts\": 1.0,\n      \"kind\": \"node\",\n      \"type_name\": \"Finding\",\n      \"label\": \"SQL injection in login\",\n      \"severity\": \"high\",\n      \"validated\": null\n    },\n    {\n      \"ts\": 1.2,\n      \"kind\": \"edge\",\n      \"type_name\": \"STEP\",\n      \"label\": \"1bf416b1→ce904eb0\",\n      \"severity\": null,\n      \"validated\": null\n    },\n    {\n      \"ts\": 1.6,\n      \"kind\": \"node\",\n      \"type_name\": \"Finding:update\",\n      \"label\": \"SQL injection in login\",\n      \"severity\": \"high\",\n      \"validated\": null\n    },\n    {\n      \"ts\": 2.0,\n      \"kind\": \"node\",\n      \"type_name\": \"Vulnerability\",\n      \"label\": \"Label title for csv\",\n      \"severity\": \"critical\",\n      \"validated\": true\n    },\n    {\n      \"ts\": 3.0,\n      \"kind\": \"node\",\n      \"type_name\": \"AttackPath\",\n      \"label\": \"chain-a\",\n      \"severity\": null,\n      \"validated\": null\n    }\n  ]\n}"
        );
        clear_report_env();
    }
}
