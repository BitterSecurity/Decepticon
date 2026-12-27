//! Atomic, engagement-scoped observation recording for Quantum agents.

use std::sync::Arc;

use indexmap::IndexMap;
use neo4rs::{BoltType, ConfigBuilder, Graph, Txn, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use super::kg_candidate::engagement;

const REVISION: &str = "MATCH (n) WHERE n.engagement = $engagement \
RETURN coalesce(max(n.lastupdated), 0) AS rev";

pub(super) const CANONICAL_KINDS: &[&str] = &[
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
    "ADAIACA",
    "ADCertTemplate",
    "ADComputer",
    "ADContainer",
    "ADDomain",
    "ADEnterpriseCA",
    "ADGPO",
    "ADGroup",
    "ADIssuancePolicy",
    "ADLocalGroup",
    "ADNTAuthStore",
    "ADOU",
    "ADRootCA",
    "ADUser",
    "Function",
    "StateVar",
    "Event",
    "CustomError",
    "Enum",
    "Struct",
    "Pragma",
    "Technology",
];

pub(super) const CANONICAL_EDGE_KINDS: &[&str] = &[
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

#[derive(Clone, Debug, Serialize, PartialEq)]
struct NodeRow {
    key: String,
    label: String,
    legacy_id: String,
    props: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
struct EdgeRow {
    src_key: String,
    dst_key: String,
    weight: f64,
    props: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ObservationBatch {
    nodes: IndexMap<String, Vec<NodeRow>>,
    edges: IndexMap<String, Vec<EdgeRow>>,
}

fn safe_node_kind(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_uppercase()
        && bytes[1..].iter().all(u8::is_ascii_alphanumeric)
}

fn safe_edge_kind(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
}

pub(super) fn legacy_id(kind: &str, key: &str) -> String {
    let digest = Sha1::digest(format!("{kind}::{key}").as_bytes());
    let mut id = String::with_capacity(16);
    for byte in &digest[..8] {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

fn primitive(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn python_label(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        _ => value.to_string(),
    }
}

pub(super) fn flatten_props(raw: Option<&Value>, edge: bool) -> Map<String, Value> {
    let mut props = Map::new();
    let Some(Value::Object(values)) = raw else {
        return props;
    };
    for (key, value) in values {
        if matches!(
            key.as_str(),
            "engagement" | "firstseen" | "lastupdated" | "created_by" | "source_episode_id"
        ) || (!edge && matches!(key.as_str(), "key" | "_legacy_id" | "_jc"))
            || (edge && key == "weight")
        {
            continue;
        }
        let flattened = match value {
            Value::Array(items) if items.iter().all(primitive) => value.clone(),
            Value::Array(_) | Value::Object(_) => Value::String(value.to_string()),
            _ => value.clone(),
        };
        props.insert(key.clone(), flattened);
    }
    props
}

impl ObservationBatch {
    fn parse(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|error| format!("observations must be valid JSON list: {error}"))?;
        let items = value
            .as_array()
            .ok_or("observations must be a JSON list of observation dicts")?;
        Self::from_items(items)
    }

    fn from_items(items: &[Value]) -> Result<Self, String> {
        let mut batch = Self::default();
        for item in items {
            let Some(obs) = item.as_object() else {
                continue;
            };
            let kind = obs.get("kind").and_then(Value::as_str).unwrap_or_default();
            if !safe_node_kind(kind) {
                return Err(format!("invalid node label {kind:?}"));
            }
            let key = obs.get("key").and_then(Value::as_str).unwrap_or_default();
            if key.is_empty() {
                return Err(format!("observation kind={kind:?} missing mandatory 'key'"));
            }
            let label = obs
                .get("label")
                .filter(|value| truthy(value))
                .map(python_label)
                .unwrap_or_else(|| key.to_owned());
            batch
                .nodes
                .entry(kind.to_owned())
                .or_default()
                .push(NodeRow {
                    key: key.to_owned(),
                    label,
                    legacy_id: legacy_id(kind, key),
                    props: flatten_props(obs.get("props"), false),
                });
            if let Some(Value::Array(edges)) = obs.get("edges_out") {
                for edge in edges {
                    let Some(edge) = edge.as_object() else {
                        continue;
                    };
                    let Some(to_key) = edge
                        .get("to_key")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                    else {
                        continue;
                    };
                    let rel_kind = edge.get("kind").and_then(Value::as_str).unwrap_or_default();
                    if !safe_edge_kind(rel_kind) {
                        return Err(format!("invalid edge type {rel_kind:?}"));
                    }
                    let weight = match edge.get("weight") {
                        None => 1.0,
                        Some(Value::Number(number)) => number.as_f64().unwrap_or(1.0),
                        Some(Value::Bool(value)) => f64::from(u8::from(*value)),
                        Some(Value::String(value)) => value.parse::<f64>().unwrap_or(1.0),
                        _ => 1.0,
                    };
                    batch
                        .edges
                        .entry(rel_kind.to_owned())
                        .or_default()
                        .push(EdgeRow {
                            src_key: key.to_owned(),
                            dst_key: to_key.to_owned(),
                            weight: if weight.is_finite() { weight } else { 1.0 },
                            props: flatten_props(edge.get("props"), true),
                        });
                }
            }
        }
        Ok(batch)
    }

    fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
struct RecordResult {
    created: i64,
    merged: i64,
    edges: i64,
    revision: String,
}

trait ObservationStore: Send + Sync {
    fn record<'a>(
        &'a self,
        batch: &'a ObservationBatch,
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<RecordResult, String>>;
}

/// Internal bridge for parser results. The Neo4j store still owns batch
/// validation and the single transaction; callers cannot supply provenance.
pub(crate) trait IngestWriter: Send + Sync {
    fn record_parsed<'a>(
        &'a self,
        observations: &'a [Value],
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<Value, String>>;
}

pub struct Neo4jObservationStore {
    graph: Graph,
}

impl IngestWriter for Neo4jObservationStore {
    fn record_parsed<'a>(
        &'a self,
        observations: &'a [Value],
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(record_parsed_with_store(
            self,
            observations,
            engagement,
            created_by,
            episode,
        ))
    }
}

/// Start of the error for an unset Neo4j connection, as `KGStoreConfigError`
/// words it.
pub(crate) const MISSING_ENV: &str = "KGStore missing required env vars: ";

/// Start of the error for a server that cannot be reached.
pub(crate) const CONNECT_FAILED: &str = "Neo4j connection failed: ";

/// Connects on the first write, so tools can be built before Neo4j is up.
#[derive(Default)]
pub(crate) struct LazyObservationStore {
    inner: tokio::sync::OnceCell<Neo4jObservationStore>,
}

impl IngestWriter for LazyObservationStore {
    fn record_parsed<'a>(
        &'a self,
        observations: &'a [Value],
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            let missing: Vec<_> = [
                "DECEPTICON_NEO4J_URI",
                "DECEPTICON_NEO4J_USER",
                "DECEPTICON_NEO4J_PASSWORD",
            ]
            .into_iter()
            .filter(|key| std::env::var(key).map_or(true, |value| value.trim().is_empty()))
            .collect();
            if !missing.is_empty() {
                return Err(format!("{MISSING_ENV}{}", missing.join(", ")));
            }
            let store = self
                .inner
                .get_or_try_init(Neo4jObservationStore::from_env)
                .await?;
            store
                .record_parsed(observations, engagement, created_by, episode)
                .await
        })
    }
}

/// The node and edge rows the store would write for `observations`.
#[cfg(test)]
pub(crate) fn rows_for_test(observations: &[Value]) -> Value {
    let batch = ObservationBatch::from_items(observations).expect("valid batch");
    Neo4jObservationStore::check_kinds(&batch).expect("canonical kinds");
    json!({"nodes": batch.nodes, "edges": batch.edges})
}

async fn record_parsed_with_store(
    store: &dyn ObservationStore,
    observations: &[Value],
    engagement: &str,
    created_by: &str,
    episode: &str,
) -> Result<Value, String> {
    let batch = ObservationBatch::from_items(observations)?;
    let result = store
        .record(&batch, engagement, created_by, episode)
        .await?;
    serde_json::to_value(result).map_err(|error| format!("KG result serialization failed: {error}"))
}

impl Neo4jObservationStore {
    pub async fn from_env() -> Result<Self, String> {
        let required = |key: &str| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("missing required {key}"))
        };
        let config = ConfigBuilder::default()
            .uri(required("DECEPTICON_NEO4J_URI")?)
            .user(required("DECEPTICON_NEO4J_USER")?)
            .password(required("DECEPTICON_NEO4J_PASSWORD")?)
            .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "neo4j".into()))
            .build()
            .map_err(|error| error.to_string())?;
        let graph = Graph::connect(config)
            .await
            .map_err(|error| format!("{CONNECT_FAILED}{error}"))?;
        Self::from_graph(graph).await
    }

    /// Install the fixed V001–V004 data-label schema before exposing the store.
    pub async fn from_graph(graph: Graph) -> Result<Self, String> {
        for kind in CANONICAL_KINDS {
            let statement = format!(
                "CREATE CONSTRAINT kg_record_{kind}_key_engagement IF NOT EXISTS \
                 FOR (n:{kind}) REQUIRE (n.key, n.engagement) IS UNIQUE"
            );
            graph
                .run(query(&statement))
                .await
                .map_err(|error| format!("KG schema for {kind} failed: {error}"))?;
        }
        Ok(Self { graph })
    }

    fn check_kinds(batch: &ObservationBatch) -> Result<(), String> {
        for kind in batch.nodes.keys() {
            if !CANONICAL_KINDS.contains(&kind.as_str()) {
                return Err(format!(
                    "KG node label {kind:?} requires a host schema migration"
                ));
            }
        }
        for kind in batch.edges.keys() {
            if !CANONICAL_EDGE_KINDS.contains(&kind.as_str()) {
                return Err(format!("KG edge type {kind:?} requires host registration"));
            }
        }
        Ok(())
    }

    async fn revision(&self, engagement: &str) -> Result<i64, String> {
        let mut stream = self
            .graph
            .execute(query(REVISION).param("engagement", engagement))
            .await
            .map_err(|error| format!("KG revision failed: {error}"))?;
        let row = stream
            .next()
            .await
            .map_err(|error| format!("KG revision failed: {error}"))?
            .ok_or("KG revision returned no row")?;
        let revision: Value = row.get("rev").map_err(|error| error.to_string())?;
        revision
            .as_i64()
            .or_else(|| revision.as_f64().map(|value| value as i64))
            .ok_or("KG revision was not numeric".into())
    }
}

fn node_query(kind: &str) -> String {
    format!(
        "UNWIND $rows AS row \
         MERGE (n:{kind} {{key: row.key, engagement: $engagement}}) \
         ON CREATE SET n.firstseen = $now, n._jc = true \
         ON MATCH SET n._jc = false \
         SET n.label = row.label, n.lastupdated = $now, \
             n.created_by = $created_by, n.source_episode_id = $episode, \
             n += row.props, n._legacy_id = row.legacy_id \
         WITH n, n._jc AS just_created REMOVE n._jc \
         RETURN sum(CASE WHEN just_created THEN 1 ELSE 0 END) AS created, \
                sum(CASE WHEN just_created THEN 0 ELSE 1 END) AS merged"
    )
}

fn edge_query(kind: &str) -> String {
    format!(
        "UNWIND $rows AS row \
         MATCH (s {{key: row.src_key, engagement: $engagement}}) \
         MATCH (d {{key: row.dst_key, engagement: $engagement}}) \
         MERGE (s)-[r:{kind}]->(d) \
         ON CREATE SET r.firstseen = $now, r.engagement = $engagement \
         SET r.lastupdated = $now, r.engagement = $engagement, \
             r.created_by = $created_by, r.source_episode_id = $episode, \
             r.weight = row.weight, r += row.props \
         RETURN count(r) AS written"
    )
}

fn rows_param<T: Serialize>(rows: &[T]) -> Result<BoltType, String> {
    let value = serde_json::to_value(rows).map_err(|error| error.to_string())?;
    BoltType::try_from(value).map_err(|error| format!("invalid Neo4j row value: {error}"))
}

async fn one_count(txn: &mut Txn, statement: neo4rs::Query, key: &str) -> Result<i64, String> {
    let mut stream = txn
        .execute(statement)
        .await
        .map_err(|error| error.to_string())?;
    let row = stream
        .next(txn.handle())
        .await
        .map_err(|error| error.to_string())?
        .ok_or("KG write returned no row")?;
    let count: i64 = row.get(key).map_err(|error| error.to_string())?;
    if stream
        .next(txn.handle())
        .await
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err("KG write returned multiple rows".into());
    }
    Ok(count)
}

fn is_deadlock(error: &str) -> bool {
    error.contains("Neo.TransientError.Transaction.DeadlockDetected")
}

impl ObservationStore for Neo4jObservationStore {
    fn record<'a>(
        &'a self,
        batch: &'a ObservationBatch,
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<RecordResult, String>> {
        Box::pin(async move {
            if batch.is_empty() {
                let rev = self.revision(engagement).await?;
                return Ok(RecordResult {
                    created: 0,
                    merged: 0,
                    edges: 0,
                    revision: format!("rev-{engagement}-{rev}"),
                });
            }
            Self::check_kinds(batch)?;
            let mut retries = 0u32;
            loop {
                let now = chrono::Utc::now().timestamp();
                let mut txn = self
                    .graph
                    .start_txn()
                    .await
                    .map_err(|error| format!("KG transaction failed: {error}"))?;
                let writes: Result<(i64, i64, i64), String> = async {
                    let mut created = 0;
                    let mut merged = 0;
                    let mut edges = 0;
                    for (kind, rows) in &batch.nodes {
                        let params = rows_param(rows)?;
                        let statement = query(&node_query(kind))
                            .param("rows", params)
                            .param("engagement", engagement)
                            .param("now", now)
                            .param("created_by", created_by)
                            .param("episode", episode);
                        let mut stream = txn
                            .execute(statement)
                            .await
                            .map_err(|error| error.to_string())?;
                        let row = stream
                            .next(txn.handle())
                            .await
                            .map_err(|error| error.to_string())?
                            .ok_or("KG node write returned no row")?;
                        created += row
                            .get::<i64>("created")
                            .map_err(|error| error.to_string())?;
                        merged += row
                            .get::<i64>("merged")
                            .map_err(|error| error.to_string())?;
                        if stream
                            .next(txn.handle())
                            .await
                            .map_err(|error| error.to_string())?
                            .is_some()
                        {
                            return Err("KG node write returned multiple rows".into());
                        }
                    }
                    for (kind, rows) in &batch.edges {
                        let params = rows_param(rows)?;
                        let statement = query(&edge_query(kind))
                            .param("rows", params)
                            .param("engagement", engagement)
                            .param("now", now)
                            .param("created_by", created_by)
                            .param("episode", episode);
                        edges += one_count(&mut txn, statement, "written").await?;
                    }
                    Ok((created, merged, edges))
                }
                .await;
                let (created, merged, edges) = match writes {
                    Ok(value) => value,
                    Err(error) => {
                        let rollback = txn.rollback().await;
                        if rollback.is_ok() && is_deadlock(&error) && retries < 6 {
                            let delay_ms = 25u64 << retries;
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            retries += 1;
                            continue;
                        }
                        return Err(match rollback {
                            Ok(()) => error,
                            Err(rollback) => format!("{error}; rollback failed: {rollback}"),
                        });
                    }
                };
                match txn.commit().await {
                    Ok(()) => {
                        return Ok(RecordResult {
                            created,
                            merged,
                            edges,
                            revision: format!("rev-{engagement}-{now}"),
                        });
                    }
                    Err(error) if is_deadlock(&error.to_string()) && retries < 6 => {
                        let delay_ms = 25u64 << retries;
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        retries += 1;
                    }
                    Err(error) => return Err(format!("KG commit failed: {error}")),
                }
            }
        })
    }
}

fn tool_with_store(
    store: Arc<dyn ObservationStore>,
    created_by: String,
) -> Result<ToolRef, String> {
    if created_by.trim().is_empty() {
        return Err("created_by must be a non-empty trusted role".into());
    }
    Ok(tool_fn(
        "kg_record",
        "Record a JSON list of engagement-scoped graph observations atomically.",
        json!({"type":"object","properties":{"observations":{"type":"string"}},"required":["observations"]}),
        move |args, runtime| {
            let store = store.clone();
            let created_by = created_by.clone();
            async move {
                let output = async {
                    let engagement = engagement(&runtime.state)?;
                    let raw = args.get("observations").and_then(Value::as_str)
                        .ok_or("observations must be a JSON list string")?;
                    let batch = ObservationBatch::parse(raw)?;
                    let episode = if runtime.tool_call_id.is_empty() {
                        "no-tool-call-id"
                    } else {
                        &runtime.tool_call_id
                    };
                    store.record(&batch, engagement, &created_by, episode).await
                }.await;
                let value = match output {
                    Ok(result) => serde_json::to_value(result).unwrap_or_else(|_| json!({"error":"KG result serialization failed"})),
                    Err(error) => json!({"error":error}),
                };
                Ok::<_, Fail>(Value::String(value.to_string()))
            }
        },
    ).into_ref())
}

/// Build a KG writer with a trusted role supplied by the host.
pub fn neo4j_tool(store: Arc<Neo4jObservationStore>, role: String) -> Result<ToolRef, String> {
    tool_with_store(store, role)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    use super::*;
    use crate::{AgentBuild, build_agent};

    #[test]
    fn writer_rejects_foreign_kg_scope_before_database_access() {
        assert!(engagement(&json!({"engagement_name":"owned","kg_engagement":"foreign"})).is_err());
        assert_eq!(
            engagement(&json!({"kg_engagement":"standalone"})),
            Ok("standalone")
        );
    }

    #[derive(Default)]
    struct RecordingStore(Mutex<Vec<(ObservationBatch, String, String, String)>>);

    impl ObservationStore for RecordingStore {
        fn record<'a>(
            &'a self,
            batch: &'a ObservationBatch,
            engagement: &'a str,
            created_by: &'a str,
            episode: &'a str,
        ) -> Fut<'a, Result<RecordResult, String>> {
            Box::pin(async move {
                self.0.lock().unwrap().push((
                    batch.clone(),
                    engagement.into(),
                    created_by.into(),
                    episode.into(),
                ));
                Ok(RecordResult {
                    created: 1,
                    merged: 0,
                    edges: 0,
                    revision: format!("rev-{engagement}-10"),
                })
            })
        }
    }

    #[tokio::test]
    async fn ingest_bridge_validates_batch_and_preserves_trusted_provenance() {
        let store = RecordingStore::default();
        let observations = vec![json!({
            "kind":"Host","key":"host::1","props":{
                "created_by":"forged","engagement":"foreign"
            }
        })];
        let result = record_parsed_with_store(
            &store,
            &observations,
            "eng-a",
            "trusted-analyst",
            "ingest-1",
        )
        .await
        .unwrap();
        assert_eq!(result["created"], 1);
        {
            let calls = store.0.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1, "eng-a");
            assert_eq!(calls[0].2, "trusted-analyst");
            assert_eq!(calls[0].3, "ingest-1");
            assert!(!calls[0].0.nodes["Host"][0].props.contains_key("created_by"));
            assert!(!calls[0].0.nodes["Host"][0].props.contains_key("engagement"));
        }
        assert!(
            record_parsed_with_store(
                &store,
                &[json!({"kind":"invalid","key":"bad"})],
                "eng-a",
                "trusted-analyst",
                "ingest-2",
            )
            .await
            .is_err()
        );
        assert_eq!(store.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn validates_entire_batch_and_strips_spoofed_provenance() {
        let raw = json!([{"kind":"Host","key":"host::1","props":{
            "engagement":"foreign","firstseen":0,"created_by":"spoofed",
            "source_episode_id":"spoofed","lastupdated":0,"key":"override","_jc":true,
            "nested":{"x":1},"list":[1,"x"],"null_list":[null]
        },"edges_out":[{"kind":"HOSTS","to_key":"service::1", "props":{
            "engagement":"foreign","weight":9,"nested":{"y":2}
        }}]}])
        .to_string();
        let batch = ObservationBatch::parse(&raw).unwrap();
        let host = &batch.nodes["Host"][0];
        assert_eq!(host.key, "host::1");
        assert_eq!(host.label, "host::1");
        assert_eq!(host.legacy_id, legacy_id("Host", "host::1"));
        assert_eq!(host.props["nested"], json!("{\"x\":1}"));
        assert_eq!(host.props["list"], json!([1, "x"]));
        assert_eq!(host.props["null_list"], json!("[null]"));
        for field in [
            "engagement",
            "firstseen",
            "lastupdated",
            "created_by",
            "source_episode_id",
            "key",
            "_jc",
        ] {
            assert!(!host.props.contains_key(field));
        }
        let edge = &batch.edges["HOSTS"][0];
        assert_eq!(edge.weight, 1.0);
        assert_eq!(edge.props["nested"], json!("{\"y\":2}"));
        assert!(!edge.props.contains_key("engagement"));
        assert!(!edge.props.contains_key("weight"));
        assert!(
            ObservationBatch::parse(
                &json!([{"kind":"Host","key":"ok"},{"kind":"lower","key":"bad"}]).to_string()
            )
            .is_err()
        );
        assert!(
            ObservationBatch::parse(
                &json!([{"kind":"Host","key":"ok","edges_out":[{"to_key":"x","kind":"bad"}]}])
                    .to_string()
            )
            .is_err()
        );
    }

    #[test]
    fn cypher_requires_engagement_for_nodes_and_both_edge_endpoints() {
        let node = node_query("Host");
        let edge = edge_query("HOSTS");
        assert!(node.contains("{key: row.key, engagement: $engagement}"));
        assert!(edge.contains("{key: row.src_key, engagement: $engagement}"));
        assert!(edge.contains("{key: row.dst_key, engagement: $engagement}"));
        assert!(edge.contains("r.engagement = $engagement"));
    }

    #[test]
    fn model_cannot_trigger_schema_for_unregistered_kind() {
        let known =
            ObservationBatch::parse(&json!([{"kind":"Host","key":"h"}]).to_string()).unwrap();
        assert!(Neo4jObservationStore::check_kinds(&known).is_ok());
        for kind in ["ADCertTemplate", "Function", "Technology"] {
            let built_in =
                ObservationBatch::parse(&json!([{"kind":kind,"key":"built-in"}]).to_string())
                    .unwrap();
            assert!(Neo4jObservationStore::check_kinds(&built_in).is_ok());
        }
        let custom =
            ObservationBatch::parse(&json!([{"kind":"PluginSpecific","key":"p"}]).to_string())
                .unwrap();
        assert!(Neo4jObservationStore::check_kinds(&custom).is_err());
        let custom_edge = ObservationBatch::parse(
            &json!([{"kind":"Host","key":"h","edges_out":[
                {"kind":"MODEL_INVENTED","to_key":"s"}
            ]}])
            .to_string(),
        )
        .unwrap();
        assert!(Neo4jObservationStore::check_kinds(&custom_edge).is_err());
        assert_eq!(CANONICAL_EDGE_KINDS.len(), 102);
    }

    #[tokio::test]
    async fn quantum_tool_binds_scope_role_and_episode_outside_model_arguments() {
        let store = Arc::new(RecordingStore::default());
        let obs = json!([{"kind":"Host","key":"host::1"}]).to_string();
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[
                        messages::ToolCall::new(
                            "kg_record",
                            json!({
                                "observations":obs,"engagement":"foreign","created_by":"forged"
                            }),
                            "kg-1",
                        ),
                        messages::ToolCall::new(
                            "kg_record",
                            json!({"observations":"not valid JSON"}),
                            "kg-invalid",
                        ),
                    ],
                ),
                json!("Saved."),
            ])),
            role: "analyst".into(),
            system_prompt: "Record.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool_with_store(store.clone(), "trusted-analyst".into()).unwrap()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Save"}],
                "kg_engagement":"eng-1","engagement_name":"eng-1"
            }))
            .await
            .unwrap()
            .value;
        let calls = store.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "eng-1");
        assert_eq!(calls[0].2, "trusted-analyst");
        assert_eq!(calls[0].3, "kg-1");
        let replies = result["messages"].as_array().unwrap();
        let success = replies
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("kg-1"))
            .unwrap();
        let success_text = messages::content_text(success);
        assert!(success_text.contains("<UNTRUSTED_TOOL_OUTPUT origin=\"kg_record\""));
        assert!(success_text.contains("rev-eng-1-10"));
        let invalid = replies
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("kg-invalid")
            })
            .unwrap();
        let invalid_text = messages::content_text(invalid);
        assert!(invalid_text.contains("\"error\""));
        assert!(invalid_text.contains("JSON"));
    }

    #[tokio::test]
    async fn quantum_tool_rejects_foreign_kg_scope_before_recording() {
        let store = Arc::new(RecordingStore::default());
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_record",
                        json!({"observations":"[{\"kind\":\"Host\",\"key\":\"host::1\"}]"}),
                        "kg-foreign",
                    )],
                ),
                json!("done"),
            ])),
            role: "analyst".into(),
            system_prompt: "Record.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool_with_store(store.clone(), "trusted-analyst".into()).unwrap()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Save"}],
                "engagement_name":"owned","kg_engagement":"foreign"
            }))
            .await
            .unwrap()
            .value;
        assert!(store.0.lock().unwrap().is_empty());
        assert!(
            result["messages"]
                .to_string()
                .contains("kg_engagement does not match engagement_name")
        );
    }

    #[tokio::test]
    #[ignore = "requires DECEPTICON_KG_RECORD_LIVE_TEST=1 and a disposable loopback Neo4j"]
    async fn live_neo4j_batch_is_atomic_scoped_and_deduplicated() {
        assert!(
            matches!(
                std::env::var("DECEPTICON_KG_RECORD_LIVE_TEST").as_deref(),
                Ok("1")
            ),
            "set DECEPTICON_KG_RECORD_LIVE_TEST=1 for an explicit live run"
        );
        let uri = std::env::var("DECEPTICON_NEO4J_URI").unwrap();
        let port = uri
            .strip_prefix("bolt://127.0.0.1:")
            .or_else(|| uri.strip_prefix("bolt://localhost:"))
            .and_then(|port| port.parse::<u16>().ok());
        assert!(
            port.is_some_and(|port| port > 0),
            "live KG test requires a disposable loopback Neo4j"
        );
        let store = Arc::new(Neo4jObservationStore::from_env().await.unwrap());
        let id = uuid::Uuid::new_v4().simple().to_string();
        let engagement = format!("kg-record-{id}");
        let foreign = format!("kg-foreign-{id}");
        let source = format!("source::{id}");
        let target = format!("target::{id}");
        let foreign_key = format!("foreign::{id}");

        let batch = ObservationBatch::parse(
            &json!([
                {"kind":"Host","key":source,"props":{"created_by":"forged","_jc":true,"value":"safe"},
                    "edges_out":[{"kind":"HOSTS","to_key":target}]},
                {"kind":"Service","key":target}
            ])
            .to_string(),
        )
        .unwrap();
        let first = store
            .record(&batch, &engagement, "analyst", "live-1")
            .await
            .unwrap();
        assert_eq!((first.created, first.merged, first.edges), (2, 0, 1));
        let again = store
            .record(&batch, &engagement, "analyst", "live-2")
            .await
            .unwrap();
        assert_eq!((again.created, again.merged, again.edges), (0, 2, 1));

        let foreign_batch =
            ObservationBatch::parse(&json!([{"kind":"Service","key":foreign_key}]).to_string())
                .unwrap();
        store
            .record(&foreign_batch, &foreign, "analyst", "foreign")
            .await
            .unwrap();
        let no_cross_edge = ObservationBatch::parse(
            &json!([{"kind":"Host","key":source,
                "edges_out":[{"kind":"HOSTS","to_key":foreign_key}]}])
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            store
                .record(&no_cross_edge, &engagement, "analyst", "cross")
                .await
                .unwrap()
                .edges,
            0
        );

        let rollback_key = format!("rollback::{id}");
        let mut invalid_batch = ObservationBatch::default();
        invalid_batch.nodes.insert(
            "Host".into(),
            vec![NodeRow {
                key: rollback_key.clone(),
                label: "rollback".into(),
                legacy_id: legacy_id("Host", &rollback_key),
                props: Map::new(),
            }],
        );
        invalid_batch.nodes.insert(
            "Domain".into(),
            vec![NodeRow {
                key: format!("invalid::{id}"),
                label: "invalid".into(),
                legacy_id: legacy_id("Domain", &id),
                props: Map::from_iter([("nested".into(), json!({"cannot":"store as property"}))]),
            }],
        );
        assert!(
            store
                .record(&invalid_batch, &engagement, "analyst", "rollback")
                .await
                .is_err()
        );
        let mut rollback_check = store
            .graph
            .execute(
                query(
                    "MATCH (n:Host {key: $key, engagement: $engagement}) RETURN count(n) AS count",
                )
                .param("key", rollback_key.as_str())
                .param("engagement", engagement.as_str()),
            )
            .await
            .unwrap();
        assert_eq!(
            rollback_check
                .next()
                .await
                .unwrap()
                .unwrap()
                .get::<i64>("count")
                .unwrap(),
            0
        );

        let concurrent = ObservationBatch::parse(
            &json!([
            {"kind":"Host","key":format!("parallel::{id}")}
            ])
            .to_string(),
        )
        .unwrap();
        let mut tasks = Vec::new();
        for index in 0..8 {
            let store = store.clone();
            let engagement = engagement.clone();
            let batch = concurrent.clone();
            tasks.push(tokio::spawn(async move {
                store
                    .record(&batch, &engagement, "analyst", &format!("parallel-{index}"))
                    .await
            }));
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        let mut parallel_check = store
            .graph
            .execute(
                query(
                    "MATCH (n:Host {key: $key, engagement: $engagement}) RETURN count(n) AS count",
                )
                .param("key", format!("parallel::{id}"))
                .param("engagement", engagement.as_str()),
            )
            .await
            .unwrap();
        assert_eq!(
            parallel_check
                .next()
                .await
                .unwrap()
                .unwrap()
                .get::<i64>("count")
                .unwrap(),
            1
        );

        store.graph.run(query(
            "MATCH (n) WHERE n.engagement = $engagement OR n.engagement = $foreign DETACH DELETE n"
        ).param("engagement", engagement.as_str()).param("foreign", foreign.as_str()))
            .await.unwrap();
    }
}
