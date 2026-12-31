//! Offline identity-preserving migration of a stopped Python `.langgraph_api` store.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use base64::Engine;
use quantum_agent_api::meta::MetaStore;
use quantum_agent_api::model::{
    Assistant, AssistantVersion, Cron, Run, RunStatus, Thread, ThreadStatus,
};
use quantum_agent_api::pg::PgMeta;
use quantum_agent_checkpoint::base::id::new_ckpt_id;
use quantum_agent_checkpoint::base::{
    Checkpoint, CheckpointConfig, CheckpointTuple, Saver, version_of,
};
use quantum_agent_checkpoint::indexmap::IndexMap;
use quantum_agent_checkpoint::serde::Typed;
use quantum_agent_checkpoint::store::base::{Store, validate_namespace};
use quantum_agent_checkpoint::value::{CVal, version_n, version_str};
use quantum_agent_checkpoint_postgres::{PgSaver, PostgresStore};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

mod reentry;
mod retained;
mod target_schema;

// Published Decepticon v2.2.2 image sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb,
// /app/langgraph.json and langgraph_api/graph.py. This is the historical SOURCE roster,
// not the destination runtime's evolving graph selection.
const V2_2_2_DEFAULT_GRAPH_IDS: &[&str] = &[
    "decepticon",
    "recon",
    "autohunt",
    "soundwave",
    "exploit",
    "finding_verifier",
    "finding_reporter",
    "postexploit",
    "analyst",
    "reverser",
    "contract_auditor",
    "cloud_hunter",
    "ad_operator",
    "phisher",
    "mobile_operator",
    "wireless_operator",
    "osint_operator",
    "iot_operator",
    "ics_operator",
    "forensicator",
    "supply_chain_operator",
];
const V2_2_2_GRAPH_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0x6ba7b821_9dad_11d1_80b4_00c04fd430c8);

fn v2_2_2_default_assistant_id(graph_id: &str) -> String {
    uuid::Uuid::new_v5(&V2_2_2_GRAPH_NAMESPACE, graph_id.as_bytes()).to_string()
}

#[derive(Clone, Debug, PartialEq)]
enum PickleValue {
    None,
    Bool(bool),
    I64(i64),
    Int(String),
    F64(f64),
    Bytes(Vec<u8>),
    String(String),
    Uuid(u128),
    List(Vec<PickleValue>),
    Tuple(Vec<PickleValue>),
    Set(BTreeSet<HashableValue>),
    FrozenSet(BTreeSet<HashableValue>),
    Dict(BTreeMap<HashableValue, PickleValue>),
    Item(BTreeMap<HashableValue, PickleValue>),
    UnbuiltItem(usize),
    Global(String, String),
    Instance(String, String, usize),
}

#[derive(Clone, Debug)]
enum HashableValue {
    None,
    Bool(bool),
    I64(i64),
    Int(String),
    F64(f64),
    Bytes(Vec<u8>),
    String(String),
    Uuid(u128),
    Tuple(Vec<HashableValue>),
    FrozenSet(BTreeSet<HashableValue>),
}

impl PartialEq for HashableValue {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for HashableValue {}
impl PartialOrd for HashableValue {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HashableValue {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        fn rank(value: &HashableValue) -> u8 {
            match value {
                HashableValue::None => 0,
                HashableValue::Bool(_) => 1,
                HashableValue::I64(_) | HashableValue::Int(_) => 2,
                HashableValue::F64(_) => 3,
                HashableValue::Bytes(_) => 4,
                HashableValue::String(_) => 5,
                HashableValue::Uuid(_) => 6,
                HashableValue::Tuple(_) => 7,
                HashableValue::FrozenSet(_) => 8,
            }
        }
        match (self, other) {
            (Self::None, Self::None) => std::cmp::Ordering::Equal,
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::I64(a), Self::I64(b)) => a.cmp(b),
            (Self::I64(a), Self::Int(b)) => a.to_string().cmp(b),
            (Self::Int(a), Self::I64(b)) => a.cmp(&b.to_string()),
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::F64(a), Self::F64(b)) => a.total_cmp(b),
            (Self::Bytes(a), Self::Bytes(b)) => a.cmp(b),
            (Self::String(a), Self::String(b)) => a.cmp(b),
            (Self::Uuid(a), Self::Uuid(b)) => a.cmp(b),
            (Self::Tuple(a), Self::Tuple(b)) => a.cmp(b),
            (Self::FrozenSet(a), Self::FrozenSet(b)) => a.cmp(b),
            _ => rank(self).cmp(&rank(other)),
        }
    }
}

const USAGE: &str = "usage: python_checkpoint_migrate [-h] {inspect,catalog,run-catalog,preflight,migrate,verify} SOURCE [TARGET]\n       python_checkpoint_migrate {plan-reentry,check-retry-recovery} BASELINE SOURCE TARGET\n       python_checkpoint_migrate stage-retry-recovery BASELINE SOURCE TARGET OUTPUT_PARENT\n       python_checkpoint_migrate check-retained-chat TARGET < REFERENCE.json";
const OPS: &str = ".langgraph_ops.pckl";

const QUANTUM_KEYS: &[&str] = &[
    "messages",
    "engagement_name",
    "workspace_path",
    "kg_engagement",
    "language",
    "target_type",
    "target_value",
    "authorization_confirmed",
    "target_url",
    "target_extra_ports",
    "vulnerability_tags",
    "flag_format",
    "mission_brief",
    "artifact_registry",
    "search_state",
    "search_turn_active",
    "search_receipt",
    "search_last_review",
    "search_task_events",
    "search_recovery_events",
    "workflow_snapshot",
    "objectives",
    "threat_profile",
    "plan_revision",
    "plan_facts",
    "model_override",
    "model_overrides",
    "proxy_api_key",
    "subagent_transcripts",
    "run_controls",
    "pinned_skills",
    "skills_metadata",
    "kg_revision",
    "kg_summary",
    "jump_to",
];

// Source-row-only keys proven to be registered on the pinned default
// `decepticon` coordinator. Other graph builds must not receive an inferred
// channel during migration.
const DECEPTICON_BRIDGE_CHANNELS: &[&str] = &[
    "engagement_name",
    "workspace_path",
    "kg_engagement",
    "language",
    "target_type",
    "target_value",
    "authorization_confirmed",
    "target_url",
    "target_extra_ports",
    "vulnerability_tags",
    "flag_format",
    "mission_brief",
    "model_override",
    "model_overrides",
    "proxy_api_key",
    "run_controls",
    "search_task_events",
    "search_recovery_events",
    "subagent_transcripts",
];

enum Action {
    Inspect(OsString),
    Catalog(OsString),
    RunCatalog(OsString),
    Preflight(OsString),
    RetainedChat(OsString),
    Migrate(OsString, OsString),
    Verify(OsString, OsString),
    CheckRetryRecovery(OsString, OsString, OsString, Option<OsString>),
    PlanReentry(OsString, OsString, OsString),
}

struct SourceStore {
    dir: PathBuf,
    files: Vec<SourceFile>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct SourceFile {
    name: String,
    bytes: u64,
    sha256: String,
}

struct MigrationReceipt {
    files: Vec<SourceFile>,
    /// Digest-only on new imports. Early unmerged receipts may contain full
    /// rows; #2090 receipts without this column use legacy live checks.
    assistant_baseline: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct DecodedStore {
    threads: Vec<DecodedThread>,
    assistants: Vec<DecodedAssistant>,
    items: Vec<DecodedItem>,
    crons: Vec<Cron>,
    #[serde(default)]
    runs: Vec<Run>,
}

#[derive(Deserialize, Serialize)]
struct DecodedItem {
    namespace: Vec<String>,
    key: String,
    value: Map<String, Value>,
    created_at: String,
    updated_at: String,
}

#[derive(Deserialize, Serialize)]
struct DecodedAssistant {
    id: String,
    record: Value,
    versions: Vec<DecodedAssistantVersion>,
}

#[derive(Deserialize, Serialize)]
struct DecodedAssistantVersion {
    version: i32,
    /// Zero-based index in the whole v2 `assistant_versions` list, not a
    /// per-assistant or per-version sequence.
    source_ordinal: i64,
    record: Value,
}

#[derive(Deserialize, Serialize)]
struct DecodedThread {
    thread_id: String,
    status: String,
    created_at: String,
    updated_at: String,
    state_updated_at: String,
    metadata: Map<String, Value>,
    config: Value,
    values: Option<Value>,
    interrupts: Option<Value>,
    error: Option<Value>,
    checkpoints: Vec<DecodedCheckpoint>,
    pending_leaf_writes: bool,
    messages_readable: bool,
}

#[derive(Deserialize, Serialize)]
struct DecodedCheckpoint {
    ns: String,
    checkpoint_id: String,
    parent_checkpoint_id: Option<String>,
    checkpoint: Value,
    metadata: Value,
    blobs: BTreeMap<String, DecodedBlob>,
    writes: Vec<DecodedWrite>,
}

struct BridgePlan {
    parent_id: String,
    checkpoint: Checkpoint,
    metadata: Value,
    new_versions: IndexMap<String, Value>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CurrentLineage {
    Original,
    BridgeDescendant,
    HistoricalFork,
}

#[derive(Deserialize, Serialize)]
struct DecodedWrite {
    task_id: String,
    idx: i32,
    task_path: String,
    channel: String,
    kind: String,
    data_b64: String,
}

#[derive(Deserialize, Serialize)]
struct DecodedBlob {
    version: String,
    kind: String,
    data_b64: String,
}

enum ThreadDisposition {
    MigratedReadable,
    EmptyWritten,
    Unsupported { reason: String },
}

struct TargetDb {
    uri: String,
    name: String,
}

#[derive(Clone, Debug, PartialEq)]
struct TargetIdentity {
    cluster_system_id: String,
    database_oid: String,
    database_name: String,
}

#[derive(Clone, Debug)]
struct MigrationIntent {
    operation_id: String,
    source_sha256: String,
    source_files: Vec<SourceFile>,
    target: TargetIdentity,
    completed: bool,
}

fn main() -> std::process::ExitCode {
    match parse_args() {
        Ok(None) => {
            println!("{USAGE}\n  -h, --help  Show this help");
            std::process::ExitCode::SUCCESS
        }
        Ok(Some(action)) => match run(action) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("python_checkpoint_migrate: {error}");
                std::process::ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{USAGE}\npython_checkpoint_migrate: {error}");
            2.into()
        }
    }
}

fn parse_args() -> Result<Option<Action>, String> {
    let mut operands = Vec::new();
    let mut options = true;
    for arg in std::env::args_os().skip(1) {
        if options {
            match arg.as_encoded_bytes() {
                b"-h" | b"--help" => return Ok(None),
                b"--" => {
                    options = false;
                    continue;
                }
                bytes if bytes.len() > 1 && bytes.starts_with(b"-") => {
                    return Err(format!("unrecognized option {arg:?}"));
                }
                _ => {}
            }
        }
        operands.push(arg);
    }
    match operands.as_slice() {
        [a, s] if a == "inspect" => Ok(Some(Action::Inspect(s.clone()))),
        [a, s] if a == "catalog" => Ok(Some(Action::Catalog(s.clone()))),
        [a, s] if a == "run-catalog" => Ok(Some(Action::RunCatalog(s.clone()))),
        [a, t] if a == "check-retained-chat" => Ok(Some(Action::RetainedChat(t.clone()))),
        [a, s] if a == "preflight" => Ok(Some(Action::Preflight(s.clone()))),
        [a, s, t] if a == "migrate" => Ok(Some(Action::Migrate(s.clone(), t.clone()))),
        [a, s, t] if a == "verify" => Ok(Some(Action::Verify(s.clone(), t.clone()))),
        [a, b, s, t] if a == "check-retry-recovery" => Ok(Some(Action::CheckRetryRecovery(
            b.clone(),
            s.clone(),
            t.clone(),
            None,
        ))),
        [a, b, s, t, parent] if a == "stage-retry-recovery" => Ok(Some(
            Action::CheckRetryRecovery(b.clone(), s.clone(), t.clone(), Some(parent.clone())),
        )),
        [a, b, s, t] if a == "plan-reentry" => {
            Ok(Some(Action::PlanReentry(b.clone(), s.clone(), t.clone())))
        }
        [] => Err("expected ACTION SOURCE [TARGET]".to_owned()),
        [a, ..] => Err(format!("invalid operands for {a:?}")),
    }
}

fn run(action: Action) -> io::Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = action;
        return Err(io::Error::other("requires Linux"));
    }
    #[cfg(target_os = "linux")]
    match action {
        Action::RetainedChat(target) => retained::check(&uri(&target)?),
        Action::Inspect(source) => inspect(Path::new(&source)),
        Action::Catalog(source) => catalog(Path::new(&source)),
        Action::RunCatalog(source) => run_catalog(Path::new(&source)),
        Action::Preflight(source) => preflight(Path::new(&source)),
        Action::Migrate(source, target) => migrate(Path::new(&source), &uri(&target)?),
        Action::Verify(source, target) => verify(Path::new(&source), &uri(&target)?),
        Action::CheckRetryRecovery(baseline, source, target, parent) => {
            reentry::check_retry_recovery(
                Path::new(&baseline),
                Path::new(&source),
                &uri(&target)?,
                parent.as_deref().map(Path::new),
            )
        }
        Action::PlanReentry(baseline, source, target) => {
            reentry::plan_reentry(Path::new(&baseline), Path::new(&source), &uri(&target)?)
        }
    }
}

fn uri(value: &OsString) -> io::Result<TargetDb> {
    let text = value
        .to_str()
        .ok_or_else(|| io::Error::other("Postgres URI must be UTF-8"))?;
    if text.starts_with("postgres://") || text.starts_with("postgresql://") {
        Ok(TargetDb {
            uri: text.to_owned(),
            name: database_name(text)?,
        })
    } else {
        Err(io::Error::other(
            "expected a postgres:// or postgresql:// URI",
        ))
    }
}

fn database_name(uri: &str) -> io::Result<String> {
    let path = uri.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let name = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("");
    if name.is_empty() || name.contains('@') {
        Err(io::Error::other("Postgres URI must name a database"))
    } else {
        Ok(name.to_owned())
    }
}

fn inspect(source: &Path) -> io::Result<()> {
    let store = open_source(source)?;
    refuse_missing(&store)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "files": store.files.iter().map(|file| json!({
                "name": file.name,
                "bytes": file.bytes,
                "sha256": file.sha256,
            })).collect::<Vec<_>>(),
        }))
        .map_err(io::Error::other)?
    );
    Ok(())
}

/// Report source list ordinals without selecting a Quantum representation.
/// The seven-file inventory SHA, ops-file SHA, and ordinal locate a row;
/// the normalized field SHA is only a comparison aid, not a raw row digest.
fn catalog(source: &Path) -> io::Result<()> {
    let store = open_source(source)?;
    refuse_missing(&store)?;
    refuse_live(&store)?;
    let expected = [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        ".langgraph_ops.pckl",
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ]
    .into_iter()
    .collect::<BTreeSet<_>>();
    let actual = store
        .files
        .iter()
        .map(|file| file.name.as_str())
        .collect::<BTreeSet<_>>();
    if actual != expected {
        return Err(decode_error(
            "catalog requires exactly seven v2.2.2 source files",
        ));
    }
    let before = hashes(&store);
    let work = WorkDir::create()?;
    copy_store(&store.dir, &work.source)?;
    if open_source(&work.source)?.files != store.files
        || hashes(&open_source(&store.dir)?) != before
    {
        return Err(decode_error("catalog source changed during snapshot"));
    }
    let ops = load_pickle(&work.source.join(OPS))?;
    let report = assistant_version_catalog(&store.files, &ops)?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(decode_error("catalog source changed during decode"));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(io::Error::other)?
    );
    Ok(())
}

/// Inventory v2 run attempts without selecting a Quantum execution mapping.
/// Include counters whose run rows were deleted by the old API.
fn run_catalog(source: &Path) -> io::Result<()> {
    let store = open_source(source)?;
    refuse_missing(&store)?;
    refuse_live(&store)?;
    let expected = [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        OPS,
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ]
    .into_iter()
    .collect::<BTreeSet<_>>();
    let actual = store
        .files
        .iter()
        .map(|file| file.name.as_str())
        .collect::<BTreeSet<_>>();
    if actual != expected {
        return Err(decode_error(
            "run-catalog requires exactly seven v2.2.2 source files",
        ));
    }
    let before = hashes(&store);
    let work = WorkDir::create()?;
    copy_store(&store.dir, &work.source)?;
    if open_source(&work.source)?.files != store.files
        || hashes(&open_source(&store.dir)?) != before
    {
        return Err(decode_error("run-catalog source changed during snapshot"));
    }
    let ops = load_pickle(&work.source.join(OPS))?;
    let retry = load_pickle(&work.source.join(".langgraph_retry_counter.pckl"))?;
    let report = run_inventory(&store.files, &ops, &retry)?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(decode_error("run-catalog source changed during decode"));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(io::Error::other)?
    );
    Ok(())
}

fn run_uuid(value: &PickleValue) -> io::Result<uuid::Uuid> {
    let text = uuid_text(value).or_else(|| match value {
        PickleValue::String(text) => Some(text.clone()),
        _ => None,
    });
    text.as_deref()
        .and_then(|text| uuid::Uuid::parse_str(text).ok())
        .ok_or_else(|| decode_error("run-catalog run UUID is malformed"))
}

fn run_inventory(
    files: &[SourceFile],
    ops: &PickleValue,
    retry: &PickleValue,
) -> io::Result<Value> {
    let ops = pickle_dict(ops).ok_or_else(|| decode_error("run-catalog ops is not a dict"))?;
    let expected = [
        "runs",
        "threads",
        "assistants",
        "assistant_versions",
        "crons",
    ];
    if ops.len() != expected.len()
        || ops.keys().any(|key| match key {
            HashableValue::String(name) => !expected.contains(&name.as_str()),
            _ => true,
        })
        || ["threads", "assistants", "assistant_versions", "crons"]
            .into_iter()
            .any(|name| !matches!(dict_get(ops, name), Some(PickleValue::List(_))))
    {
        return Err(decode_error(
            "run-catalog ops collections have an unknown shape",
        ));
    }
    let runs = match dict_get(ops, "runs") {
        Some(PickleValue::List(rows)) => rows,
        _ => return Err(decode_error("run-catalog runs is not a list")),
    };
    let retry = pickle_dict(retry)
        .ok_or_else(|| decode_error("run-catalog retry counter is not a dict"))?;
    let mut counts = BTreeMap::new();
    for (key, value) in retry {
        let HashableValue::Uuid(bits) = key else {
            return Err(decode_error("run-catalog retry key is not a UUID"));
        };
        let Some(count) = pickle_i64(value).filter(|count| *count >= 0) else {
            return Err(decode_error("run-catalog retry count is invalid"));
        };
        counts.insert(uuid::Uuid::from_u128(*bits), count);
    }
    let mut seen = BTreeSet::new();
    let mut run_rows = Vec::with_capacity(runs.len());
    let mut non_json_shapes = BTreeSet::new();
    for (source_index, record) in runs.iter().enumerate() {
        let row =
            pickle_dict(record).ok_or_else(|| decode_error("run-catalog run row is not a dict"))?;
        // These fields are required by the pinned langgraph-api 0.10.0 Run
        // schema. A partial record must not look like a valid run inventory.
        if [
            "run_id",
            "thread_id",
            "assistant_id",
            "created_at",
            "updated_at",
            "status",
            "metadata",
            "kwargs",
            "multitask_strategy",
        ]
        .into_iter()
        .any(|field| dict_get(row, field).is_none())
        {
            return Err(decode_error("run-catalog run row is incomplete"));
        }
        let run_id = run_uuid(
            dict_get(row, "run_id").ok_or_else(|| decode_error("run-catalog run ID is missing"))?,
        )?;
        let thread_id = run_uuid(
            dict_get(row, "thread_id")
                .ok_or_else(|| decode_error("run-catalog thread ID is missing"))?,
        )?;
        // The published langgraph-api 0.10.0 RunStatus literal has these six
        // values. Never echo an arbitrary source string as a status.
        let status = match dict_get(row, "status") {
            Some(PickleValue::String(status))
                if matches!(
                    status.as_str(),
                    "pending" | "running" | "error" | "success" | "timeout" | "interrupted"
                ) =>
            {
                status
            }
            _ => return Err(decode_error("run-catalog run status is invalid")),
        };
        if !seen.insert(run_id) {
            return Err(decode_error("run-catalog duplicate run ID"));
        }
        for field in ["metadata", "kwargs"] {
            if let Some(value) = dict_get(row, field) {
                collect_non_json_shapes(value, field, &mut non_json_shapes);
            }
        }
        run_rows.push(json!({
            "source_index": source_index,
            "run_id": run_id.to_string(),
            "thread_id": thread_id.to_string(),
            "status": status,
            "claimed_attempts": counts.get(&run_id),
        }));
    }
    let counter_rows = counts
        .iter()
        .map(|(run_id, claimed_attempts)| {
            json!({
                "run_id": run_id.to_string(),
                "claimed_attempts": claimed_attempts,
                "present_in_runs": seen.contains(run_id),
            })
        })
        .collect::<Vec<_>>();
    let file_sha = |name| -> io::Result<String> {
        files
            .iter()
            .find(|file| file.name == name)
            .map(|file| file.sha256.clone())
            .ok_or_else(|| decode_error("run-catalog source file is missing"))
    };
    Ok(json!({
        "format": "decepticon-v2.2.2-run-inventory-v1",
        "source_files": files,
        "source_inventory_sha256": hex(&Sha256::digest(serde_json::to_vec(files).map_err(io::Error::other)?)),
        "source_ops_sha256": file_sha(OPS)?,
        "source_retry_sha256": file_sha(".langgraph_retry_counter.pckl")?,
        "run_rows": run_rows,
        "counter_rows": counter_rows,
        "non_json_shapes": non_json_shapes,
    }))
}

fn catalog_row(record: &PickleValue, current: bool, source_index: usize) -> io::Result<Value> {
    let mut fields = assistant_fields(record, current)?;
    let id = fields
        .get("assistant_id")
        .and_then(Value::as_str)
        .ok_or_else(|| decode_error("catalog assistant ID is missing"))?;
    let id = uuid::Uuid::parse_str(id)
        .map_err(|_| decode_error("catalog assistant ID is malformed"))?
        .to_string();
    // The v2 API serializes assistant IDs as canonical UUID text even when a
    // source representation used a different case. Keep catalog grouping and
    // its normalized-field digest aligned with that API representation.
    fields["assistant_id"] = json!(id);
    let version = fields
        .get("version")
        .and_then(Value::as_i64)
        .ok_or_else(|| decode_error("catalog version is malformed"))?;
    let normalized_sha256 = hex(&Sha256::digest(
        serde_json::to_vec(&fields).map_err(io::Error::other)?,
    ));
    Ok(json!({
        "source_index": source_index,
        "assistant_id": id,
        "version": version,
        "created_at": fields["created_at"],
        "updated_at": fields.get("updated_at"),
        "normalized_fields_sha256": normalized_sha256,
    }))
}

fn assistant_version_catalog(files: &[SourceFile], ops: &PickleValue) -> io::Result<Value> {
    let ops = pickle_dict(ops).ok_or_else(|| decode_error("catalog ops is not a dict"))?;
    let expected = [
        "runs",
        "threads",
        "assistants",
        "assistant_versions",
        "crons",
    ];
    if ops.len() != expected.len()
        || ops.keys().any(|key| match key {
            HashableValue::String(name) => !expected.contains(&name.as_str()),
            _ => true,
        })
        || ["runs", "threads", "crons"]
            .into_iter()
            .any(|name| !matches!(dict_get(ops, name), Some(PickleValue::List(_))))
    {
        return Err(decode_error(
            "catalog ops collections have an unknown shape",
        ));
    }
    let assistants = match dict_get(ops, "assistants") {
        Some(PickleValue::List(rows)) => rows,
        _ => return Err(decode_error("catalog assistants is not a list")),
    };
    let versions = match dict_get(ops, "assistant_versions") {
        Some(PickleValue::List(rows)) => rows,
        _ => return Err(decode_error("catalog assistant_versions is not a list")),
    };
    let mut assistant_rows = assistants
        .iter()
        .enumerate()
        .map(|(index, row)| catalog_row(row, true, index))
        .collect::<io::Result<Vec<_>>>()?;
    let mut version_rows = versions
        .iter()
        .enumerate()
        .map(|(index, row)| catalog_row(row, false, index))
        .collect::<io::Result<Vec<_>>>()?;

    let mut first_assistant_ids = BTreeSet::new();
    for row in &mut assistant_rows {
        let id = row["assistant_id"].as_str().unwrap_or_default().to_owned();
        row["old_api_first_assistant"] = json!(first_assistant_ids.insert(id));
    }
    let mut grouped: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut first_versions = BTreeSet::new();
    for (index, row) in version_rows.iter_mut().enumerate() {
        let id = row["assistant_id"].as_str().unwrap_or_default().to_owned();
        let version = row["version"].as_i64().unwrap_or_default();
        let visible = first_assistant_ids.contains(&id);
        row["old_api_set_latest_first_match"] =
            json!(visible && first_versions.insert((id.clone(), version)));
        row["old_api_get_versions_rank_unfiltered"] = Value::Null;
        if visible {
            grouped.entry(id).or_default().push(index);
        }
    }
    for indices in grouped.values_mut() {
        // Python's stable descending version sort keeps equal-version rows in
        // original list order. The index tie-break states that rule explicitly.
        indices.sort_by_key(|index| {
            (
                std::cmp::Reverse(version_rows[*index]["version"].as_i64().unwrap_or_default()),
                *index,
            )
        });
        for (rank, index) in indices.iter().enumerate() {
            version_rows[*index]["old_api_get_versions_rank_unfiltered"] = json!(rank);
        }
    }
    let ops_sha256 = files
        .iter()
        .find(|file| file.name == OPS)
        .ok_or_else(|| decode_error("catalog ops file is missing"))?
        .sha256
        .clone();
    // SourceFile's field order is name, bytes, sha256, and open_source sorts
    // files by name. This digest is distinct from #2075's mode-bearing manifest.
    let source_inventory_sha256 = hex(&Sha256::digest(
        serde_json::to_vec(files).map_err(io::Error::other)?,
    ));
    Ok(json!({
        "format": "decepticon-v2.2.2-assistant-version-catalog-v1",
        "source_files": files,
        "source_inventory_sha256": source_inventory_sha256,
        "source_ops_sha256": ops_sha256,
        "assistant_rows": assistant_rows,
        "assistant_version_rows": version_rows,
    }))
}

struct PreparedSource {
    store: SourceStore,
    decoded: DecodedStore,
    before: BTreeMap<String, String>,
}

// The launcher runs this same decode path before it creates the target DB.
// migrate repeats it because the stopped source may change between commands.
fn prepare_source(source: &Path) -> io::Result<PreparedSource> {
    prepare_with_baseline(source, None)
}

fn prepare_with_baseline(
    source: &Path,
    baseline: Option<&PreparedSource>,
) -> io::Result<PreparedSource> {
    let store = open_source(source)?;
    refuse_missing(&store)?;
    refuse_live(&store)?;
    let before = hashes(&store);
    let work = WorkDir::create()?;
    copy_store(&store.dir, &work.source)?;
    if open_source(&work.source)?.files != store.files {
        return Err(io::Error::other(
            "copied SOURCE differs from original files",
        ));
    }
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other("SOURCE hashes changed during copy"));
    }
    refuse_live(&open_source(&store.dir)?)?;
    let decoded = decode_copy(&work, baseline)?;
    let unsupported = decoded
        .threads
        .iter()
        .filter_map(|thread| match classify(thread) {
            ThreadDisposition::Unsupported { reason } => Some((thread.thread_id.clone(), reason)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !unsupported.is_empty() {
        let details = unsupported
            .iter()
            .take(10)
            .map(|(thread_id, reason)| format!("{thread_id}: {reason}"))
            .collect::<Vec<_>>()
            .join("; ");
        let more = if unsupported.len() > 10 {
            "; more omitted"
        } else {
            ""
        };
        return Err(io::Error::other(format!(
            "{} unsupported thread(s) ({details}{more}); migration refused before target writes",
            unsupported.len()
        )));
    }
    for thread in &decoded.threads {
        if matches!(classify(thread), ThreadDisposition::MigratedReadable)
            && let Some(bridge) = bridge_plan(thread)?
            && bridge.checkpoint.id >= new_ckpt_id(0)
        {
            return Err(io::Error::other(
                "SOURCE checkpoint is newer than the target checkpoint clock",
            ));
        }
    }
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other("SOURCE hashes changed during preflight"));
    }
    Ok(PreparedSource {
        store,
        decoded,
        before,
    })
}

fn preflight(source: &Path) -> io::Result<()> {
    prepare_source(source)?;
    println!("SOURCE is decodable and eligible; target was not contacted");
    Ok(())
}

fn migrate(source: &Path, target: &TargetDb) -> io::Result<()> {
    let PreparedSource {
        store,
        decoded,
        before,
    } = prepare_source(source)?;
    require_assistant_journal_key()?;
    require_store_journal_key()?;
    require_cron_auth_key()?;
    require_empty_target(target)?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other(
            "SOURCE hashes changed before target intent",
        ));
    }
    let intent = write_intent(target, &store.files)?;
    write_target(target, &decoded)?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other("SOURCE hashes changed during migrate"));
    }
    verify_target(target, &decoded, true)?;
    require_stopped(&target.uri, "target")?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other(
            "SOURCE hashes changed before receipt commit",
        ));
    }
    seal_assistant_import(target, &intent.source_sha256)?;
    seal_cron_import(target, &intent.source_sha256, &decoded.crons)?;
    write_receipt(target, &intent, &decoded.assistants, &decoded.items)?;
    seal_store_journal(target, &source_manifest_sha256(&store.files)?)?;
    // The seal authenticates target history, but cannot infer SOURCE rows from its digest.
    // Recheck the live target after sealing so a write between the first check and
    // the seal cannot become an authenticated, source-divergent baseline.
    verify_target(target, &decoded, true)?;
    verify(source, target)?;
    let mut readable = 0usize;
    let mut empty = 0usize;
    let mut unsupported = 0usize;
    for thread in &decoded.threads {
        match classify(thread) {
            ThreadDisposition::MigratedReadable => readable += 1,
            ThreadDisposition::EmptyWritten => empty += 1,
            ThreadDisposition::Unsupported { reason } => {
                unsupported += 1;
                println!("unsupported {} {reason}", thread.thread_id);
            }
        }
    }
    println!("migrated database {}", target.name);
    println!("migrated-readable {readable}");
    println!("empty-written {empty}");
    println!("unsupported {unsupported}");
    println!("SOURCE not modified");
    println!("default Compose not switched");
    println!("resume uses Quantum POST /threads/{{thread_id}}/runs");
    Ok(())
}

fn verify(source: &Path, target: &TargetDb) -> io::Result<()> {
    verify_with_report(source, target, true).map(|_| ())
}

fn verify_with_report(
    source: &Path,
    target: &TargetDb,
    report_success: bool,
) -> io::Result<Vec<SourceFile>> {
    require_assistant_journal_key()?;
    require_store_journal_key()?;
    let store = open_source(source)?;
    refuse_missing(&store)?;
    refuse_live(&store)?;
    require_public_search_path(&target.uri)?;
    let intent = read_intent(target)?;
    if intent.as_ref().is_some_and(|intent| !intent.completed) {
        return Err(io::Error::other(
            "migration intent is incomplete; preserve the original and partial target",
        ));
    }
    target_schema::require_meta_schema_current(target)?;
    let recorded = read_receipt(target)?;
    if recorded.files != store.files {
        return Err(io::Error::other("SOURCE differs from migration receipt"));
    }
    if let Some(intent) = intent {
        verify_intent(target, &store.files, &intent)?;
    }
    let work = WorkDir::create()?;
    copy_store(&store.dir, &work.source)?;
    if open_source(&work.source)?.files != recorded.files {
        return Err(io::Error::other(
            "copied SOURCE differs from migration receipt",
        ));
    }
    if open_source(&store.dir)?.files != recorded.files {
        return Err(io::Error::other("SOURCE changed during verification"));
    }
    let decoded = decode_copy(&work, None)?;
    let baseline = recorded.assistant_baseline.as_ref().ok_or_else(|| {
        io::Error::other("assistant import baseline is missing; live integrity cannot be verified")
    })?;
    if !assistant_baseline_matches(baseline, &decoded.assistants)? {
        return Err(io::Error::other(
            "imported assistant baseline differs from SOURCE; preserve SOURCE and target, then inspect the receipt digests",
        ));
    }
    verify_assistant_import_anchor(target, &source_manifest_sha256(&store.files)?)?;
    verify_cron_auth(target, &source_manifest_sha256(&store.files)?)?;
    verify_target(target, &decoded, false)?;
    verify_store_journal(target, &source_manifest_sha256(&store.files)?)?;
    if open_source(&store.dir)?.files != recorded.files {
        return Err(io::Error::other("SOURCE changed during verification"));
    }
    if report_success {
        println!("migration receipt verified; live assistant and cron state authenticated");
    }
    Ok(recorded.files)
}

fn seal_assistant_import(target: &TargetDb, source_sha256: &str) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let meta = PgMeta::connect(&target.uri, 1)
            .await
            .map_err(io::Error::other)?;
        meta.seal_assistant_import(source_sha256)
            .await
            .map_err(io::Error::other)
    })
}

fn verify_assistant_import_anchor(target: &TargetDb, source_sha256: &str) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let meta = PgMeta::connect_existing(&target.uri, 1)
            .await
            .map_err(io::Error::other)?;
        meta.verify_assistant_import_anchor_authenticated(source_sha256)
            .await
            .map_err(io::Error::other)
    })
}

fn seal_cron_import(target: &TargetDb, source_sha256: &str, expected: &[Cron]) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let meta = PgMeta::connect(&target.uri, 1)
            .await
            .map_err(io::Error::other)?;
        meta.seal_cron_import(source_sha256, expected)
            .await
            .map_err(io::Error::other)
    })
}

fn verify_cron_auth(target: &TargetDb, source_sha256: &str) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let meta = PgMeta::connect_existing(&target.uri, 1)
            .await
            .map_err(io::Error::other)?;
        meta.verify_cron_auth(source_sha256)
            .await
            .map_err(io::Error::other)
    })
}

fn require_assistant_journal_key() -> io::Result<()> {
    let key = std::env::var("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX")
        .map_err(|_| io::Error::other("assistant journal signing key is missing"))?;
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("assistant journal signing key is invalid"));
    }
    Ok(())
}

fn require_store_journal_key() -> io::Result<()> {
    let key = std::env::var("QUANTUM_STORE_JOURNAL_KEY_HEX")
        .map_err(|_| io::Error::other("Store journal signing key is missing"))?;
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("Store journal signing key is invalid"));
    }
    Ok(())
}

fn require_cron_auth_key() -> io::Result<()> {
    let key = std::env::var("QUANTUM_CRON_AUTH_KEY_HEX")
        .map_err(|_| io::Error::other("cron authentication key is missing"))?;
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("cron authentication key is invalid"));
    }
    Ok(())
}

fn checkpoint_readback_projection(mut checkpoint: Checkpoint) -> Checkpoint {
    // The pinned PgSaver stores an `empty` blob for the historical version,
    // but its `get_tuple` omits that marker from channel_values. Keep the raw
    // SOURCE blob in PostgreSQL and compare the framework's visible form here.
    checkpoint
        .channel_values
        .retain(|_, value| !value.is_empty_marker());
    checkpoint
}

fn checkpoint_difference_summary(
    stored: &Checkpoint,
    planned: &Checkpoint,
    metadata_differs: bool,
    parent_differs: bool,
) -> String {
    // Keep the diagnostic bounded to schema field names and counts. A source
    // checkpoint may contain private channel names, values, or metadata.
    let mut fields = Vec::new();
    if stored.v != planned.v {
        fields.push("v");
    }
    if stored.id != planned.id {
        fields.push("id");
    }
    if stored.ts != planned.ts {
        fields.push("ts");
    }
    if stored.channel_values != planned.channel_values {
        fields.push("channel_values");
    }
    if stored.channel_versions != planned.channel_versions {
        fields.push("channel_versions");
    }
    if stored.versions_seen != planned.versions_seen {
        fields.push("versions_seen");
    }
    if stored.updated_channels != planned.updated_channels {
        fields.push("updated_channels");
    }
    if stored.extra != planned.extra {
        fields.push("extra");
    }
    let missing_empty = planned
        .channel_values
        .iter()
        .filter(|(key, value)| value.is_empty_marker() && !stored.channel_values.contains_key(*key))
        .count();
    let missing_other = planned
        .channel_values
        .iter()
        .filter(|(key, value)| {
            !value.is_empty_marker() && !stored.channel_values.contains_key(*key)
        })
        .count();
    let changed = planned
        .channel_values
        .iter()
        .filter(|(key, value)| {
            stored
                .channel_values
                .get(*key)
                .is_some_and(|stored| stored != *value)
        })
        .count();
    let extra = stored
        .channel_values
        .keys()
        .filter(|key| !planned.channel_values.contains_key(*key))
        .count();
    format!(
        "checkpoint_fields={}; channels_missing_empty={missing_empty}; channels_missing_other={missing_other}; channels_changed={changed}; channels_extra={extra}; metadata={metadata_differs}; parent={parent_differs}",
        fields.join(",")
    )
}

fn verify_target(target: &TargetDb, decoded: &DecodedStore, initial: bool) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let meta = PgMeta::connect_existing(&target.uri, 1)
            .await
            .map_err(io::Error::other)?;
        let pg = PgSaver::connect(&target.uri, 1)
            .await
            .map_err(io::Error::other)?;
        let saver = Saver::new(pg);
        let (write_client, connection) =
            tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
                .await
                .map_err(io::Error::other)?;
        tokio::spawn(async move { let _ = connection.await; });
        if initial {
            verify_assistants(&write_client, &decoded.assistants, true).await?;
            verify_live_items(&write_client, &target.uri, &decoded.items).await?;
        } else {
            verify_imported_items(&write_client, &decoded.items).await?;
        }
        verify_crons(&write_client, &decoded.crons, initial).await?;
        if initial {
            for expected in &decoded.crons {
                let actual = meta.cron_get(&expected.cron_id).await.map_err(io::Error::other)?;
                if actual.as_ref().map(Cron::to_json) != Some(expected.to_json()) {
                    return Err(io::Error::other("migrated cron API readback differs from SOURCE"));
                }
            }
        }
        for expected in &decoded.runs {
            let actual = meta
                .run_of_thread(&expected.thread_id, &expected.run_id)
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("migrated terminal run is missing"))?;
            if serde_json::to_value(&actual).map_err(io::Error::other)?
                != serde_json::to_value(expected).map_err(io::Error::other)?
            {
                return Err(io::Error::other("migrated terminal run differs from SOURCE"));
            }
        }
        for thread in &decoded.threads {
            if matches!(classify(thread), ThreadDisposition::Unsupported { .. }) {
                return Err(io::Error::other("SOURCE has an unsupported thread"));
            }
            let stored_thread = meta
                .thread_get(&thread.thread_id)
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("migrated target thread is missing"))?;
            let bridge = bridge_plan(thread)?;
            if let Some(bridge) = &bridge {
                let expected_checkpoint =
                    checkpoint_readback_projection(bridge.checkpoint.clone());
                let stored = saver
                    .get_tuple(&CheckpointConfig::new(
                        &thread.thread_id,
                        "",
                        Some(&bridge.checkpoint.id),
                    ))
                    .await
                    .map_err(io::Error::other)?
                    .ok_or_else(|| io::Error::other("migration bridge checkpoint is missing"))?;
                let parent_matches = stored
                    .parent_config
                    .as_ref()
                    .and_then(|parent| parent.checkpoint_id.as_deref())
                    == Some(bridge.parent_id.as_str());
                if stored.checkpoint != expected_checkpoint
                    || stored.metadata != bridge.metadata
                    || !parent_matches
                {
                    return Err(io::Error::other(format!(
                        "migration bridge checkpoint differs from SOURCE plan ({})",
                        checkpoint_difference_summary(
                            &stored.checkpoint,
                            &expected_checkpoint,
                            stored.metadata != bridge.metadata,
                            !parent_matches,
                        )
                    )));
                }
            }
            let expected = quantum_thread(
                thread,
                matches!(classify(thread), ThreadDisposition::EmptyWritten),
            );
            if initial {
                if serde_json::to_value(&stored_thread).map_err(io::Error::other)?
                    != serde_json::to_value(&expected).map_err(io::Error::other)?
                {
                    return Err(io::Error::other(
                        "migrated target thread differs from SOURCE",
                    ));
                }
            } else {
                let latest = saver
                    .get_tuple(&CheckpointConfig::new(&thread.thread_id, "", None))
                    .await
                    .map_err(io::Error::other)?;
                let lineage = selected_root_lineage(
                    &write_client,
                    thread,
                    bridge.as_ref().map(|plan| plan.checkpoint.id.as_str()),
                    latest
                        .as_ref()
                        .and_then(|tuple| tuple.config.checkpoint_id.as_deref()),
                )
                .await?;
                if stored_thread.values != expected.values
                    && lineage == CurrentLineage::Original
                {
                    return Err(io::Error::other(
                        "migrated target thread values differ without a descendant checkpoint",
                    ));
                }
                if lineage != CurrentLineage::Original {
                    let latest = latest.as_ref().ok_or_else(|| {
                        io::Error::other("selected current checkpoint is missing")
                    })?;
                    verify_checkpoint_backed_values(
                        thread,
                        &stored_thread,
                        latest,
                        bridge.as_ref().is_some_and(|plan| {
                            latest.config.checkpoint_id.as_deref()
                                == Some(plan.checkpoint.id.as_str())
                        }),
                        lineage == CurrentLineage::HistoricalFork,
                    )?;
                }
            }
            if matches!(classify(thread), ThreadDisposition::EmptyWritten) {
                continue;
            }
            for item in &thread.checkpoints {
                let config =
                    CheckpointConfig::new(&thread.thread_id, &item.ns, Some(&item.checkpoint_id));
                let stored = saver
                    .get_tuple(&config)
                    .await
                    .map_err(io::Error::other)?
                    .ok_or_else(|| io::Error::other("migrated target checkpoint is missing"))?;
                let expected = checkpoint_readback_projection(checkpoint_from(item)?);
                let parent_matches = stored
                    .parent_config
                    .as_ref()
                    .and_then(|p| p.checkpoint_id.as_deref())
                    == item.parent_checkpoint_id.as_deref();
                if stored.checkpoint != expected
                    || stored.metadata != item.metadata
                    || !parent_matches
                {
                    return Err(io::Error::other(format!(
                        "migrated target checkpoint differs from SOURCE ({})",
                        checkpoint_difference_summary(
                            &stored.checkpoint,
                            &expected,
                            stored.metadata != item.metadata,
                            !parent_matches,
                        )
                    )));
                }
                for (channel, blob) in &item.blobs {
                    if blob.kind != "empty" {
                        continue;
                    }
                    let row = write_client
                        .query_opt(
                            "SELECT type, blob FROM checkpoint_blobs WHERE thread_id=$1 AND checkpoint_ns=$2 AND channel=$3 AND version=$4",
                            &[&thread.thread_id, &item.ns, channel, &blob.version],
                        )
                        .await
                        .map_err(io::Error::other)?
                        .ok_or_else(|| io::Error::other("migrated empty channel marker is missing"))?;
                    let original = base64::engine::general_purpose::STANDARD
                        .decode(&blob.data_b64)
                        .map_err(io::Error::other)?;
                    let kind: String = row.get(0);
                    let data: Vec<u8> = row.get(1);
                    if kind != blob.kind || data != original {
                        return Err(io::Error::other(
                            "migrated empty channel marker differs from SOURCE",
                        ));
                    }
                }
                for write in &item.writes {
                    let row = write_client
                        .query_opt(
                            "SELECT task_path, channel, type, blob FROM checkpoint_writes WHERE thread_id=$1 AND checkpoint_ns=$2 AND checkpoint_id=$3 AND task_id=$4 AND idx=$5",
                            &[&thread.thread_id, &item.ns, &item.checkpoint_id, &write.task_id, &write.idx],
                        )
                        .await
                        .map_err(io::Error::other)?
                        .ok_or_else(|| io::Error::other("migrated historical write is missing"))?;
                    let original = base64::engine::general_purpose::STANDARD
                        .decode(&write.data_b64)
                        .map_err(io::Error::other)?;
                    let path: String = row.get(0);
                    let channel: String = row.get(1);
                    let kind: Option<String> = row.get(2);
                    let data: Vec<u8> = row.get(3);
                    if path != write.task_path
                        || channel != write.channel
                        || kind.as_deref() != Some(write.kind.as_str())
                        || data != original
                    {
                        return Err(io::Error::other(
                            "migrated historical write differs from SOURCE",
                        ));
                    }
                }
                let count: i64 = write_client
                    .query_one(
                        "SELECT count(*) FROM checkpoint_writes WHERE thread_id=$1 AND checkpoint_ns=$2 AND checkpoint_id=$3",
                        &[&thread.thread_id, &item.ns, &item.checkpoint_id],
                    )
                    .await
                    .map_err(io::Error::other)?
                    .get(0);
                if count != i64::try_from(item.writes.len()).map_err(io::Error::other)? {
                    return Err(io::Error::other(
                        "migrated historical write set differs from SOURCE",
                    ));
                }
            }
        }
        Ok(())
    })
}

async fn selected_root_lineage(
    client: &tokio_postgres::Client,
    thread: &DecodedThread,
    bridge_id: Option<&str>,
    selected_id: Option<&str>,
) -> io::Result<CurrentLineage> {
    let Some(selected_id) = selected_id else {
        return Ok(CurrentLineage::Original);
    };
    let source = thread
        .checkpoints
        .iter()
        .filter(|item| item.ns.is_empty())
        .map(|item| item.checkpoint_id.clone())
        .collect::<BTreeSet<_>>();
    let rows = client
        .query(
            "SELECT checkpoint_id, parent_checkpoint_id FROM checkpoints WHERE thread_id=$1 AND checkpoint_ns=''",
            &[&thread.thread_id],
        )
        .await
        .map_err(io::Error::other)?;
    let target = rows
        .into_iter()
        .map(|row| (row.get::<_, String>(0), row.get::<_, Option<String>>(1)))
        .collect::<BTreeMap<_, _>>();
    if !target.contains_key(selected_id) {
        return Err(io::Error::other("selected current checkpoint is missing"));
    }
    if bridge_id == Some(selected_id) {
        return Ok(CurrentLineage::BridgeDescendant);
    }
    if source.contains(selected_id) && bridge_id.is_none() {
        return Ok(CurrentLineage::Original);
    }
    let mut current = selected_id.to_string();
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(current.clone()) {
            return Err(io::Error::other(
                "selected current checkpoint has cyclic ancestry",
            ));
        }
        let parent = target
            .get(&current)
            .ok_or_else(|| io::Error::other("selected current checkpoint has missing ancestry"))?;
        match parent {
            Some(parent) if bridge_id == Some(parent.as_str()) => {
                return Ok(CurrentLineage::BridgeDescendant);
            }
            Some(parent) if source.contains(parent) => {
                return Ok(CurrentLineage::HistoricalFork);
            }
            Some(parent) => current = parent.clone(),
            None if source.is_empty() => return Ok(CurrentLineage::HistoricalFork),
            None => {
                return Err(io::Error::other(
                    "selected current checkpoint has no SOURCE ancestry",
                ));
            }
        }
    }
}

fn normalized_channel_value(channel: &str, typed: &Typed) -> Value {
    let mut value = typed.to_value();
    if channel == "messages"
        && let Value::Array(messages) = &mut value
    {
        // Quantum's API materializes BaseMessage.name=None even when its
        // compact checkpoint encoding omits that optional field.
        for message in messages {
            if let Value::Object(fields) = message {
                fields.entry("name").or_insert(Value::Null);
            }
        }
    }
    value
}

fn verify_checkpoint_backed_values(
    thread: &DecodedThread,
    stored: &Thread,
    latest: &CheckpointTuple,
    bridge_selected: bool,
    historical_fork: bool,
) -> io::Result<()> {
    let values = stored
        .values
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(|| io::Error::other("migrated target thread has no current state values"))?;
    let mut checked = 0;
    for (channel, typed) in &latest.checkpoint.channel_values {
        if channel.starts_with("branch:") || channel.starts_with("__") || typed.is_empty_marker() {
            continue;
        }
        checked += 1;
        let checkpoint_value = normalized_channel_value(channel, typed);
        if values.get(channel) != Some(&checkpoint_value) {
            return Err(io::Error::other(format!(
                "migrated target thread {channel} differs from its current checkpoint"
            )));
        }
    }
    let source_values = if historical_fork {
        None
    } else {
        thread.values.as_ref().and_then(Value::as_object)
    };
    let checkpoint_backs = |key: &str| {
        latest
            .checkpoint
            .channel_values
            .get(key)
            .is_some_and(|typed| {
                !key.starts_with("branch:") && !key.starts_with("__") && !typed.is_empty_marker()
            })
    };
    if let Some(source_values) = source_values {
        for (key, source_value) in source_values {
            if !checkpoint_backs(key) && values.get(key) != Some(source_value) {
                return Err(io::Error::other(format!(
                    "migrated target thread {key} differs from SOURCE-only state"
                )));
            }
        }
    }
    for (key, value) in values {
        if checkpoint_backs(key) || source_values.and_then(|source| source.get(key)) == Some(value)
        {
            continue;
        }
        // These are graph defaults in the pinned Quantum runtime's state API.
        // A non-default value must have a checkpoint channel to prove its origin.
        if (key == "files" && value == &json!({}))
            || (key == "pinned_skills" && value == &json!([]))
        {
            continue;
        }
        return Err(io::Error::other(format!(
            "migrated target thread {key} has unverified current state"
        )));
    }
    for (key, default) in [("files", json!({})), ("pinned_skills", json!([]))] {
        if !checkpoint_backs(key)
            && (!bridge_selected || values.contains_key(key))
            && values.get(key)
                != source_values
                    .and_then(|source| source.get(key))
                    .or(Some(&default))
        {
            return Err(io::Error::other(format!(
                "migrated target thread {key} differs from its graph default"
            )));
        }
    }
    if checked == 0 {
        return Err(io::Error::other(
            "migrated target thread has no checkpoint-backed state values",
        ));
    }
    Ok(())
}

fn source_manifest_sha256(files: &[SourceFile]) -> io::Result<String> {
    let bytes = serde_json::to_vec(files).map_err(io::Error::other)?;
    Ok(hex(&Sha256::digest(bytes)))
}

fn new_operation_id() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex(&bytes))
}

async fn target_identity(client: &tokio_postgres::Client) -> io::Result<TargetIdentity> {
    let row = client
        .query_one(
            "SELECT s.system_identifier::text, d.oid::text, current_database()::text FROM pg_control_system() AS s CROSS JOIN pg_database AS d WHERE d.datname = current_database()",
            &[],
        )
        .await
        .map_err(|error| {
            io::Error::other(format!(
                "target identity unavailable before migration writes (pg_control_system() access required): {error}"
            ))
        })?;
    Ok(TargetIdentity {
        cluster_system_id: row.get(0),
        database_oid: row.get(1),
        database_name: row.get(2),
    })
}

async fn require_durable_commit(client: &tokio_postgres::Client) -> io::Result<()> {
    let fsync: String = client
        .query_one("SHOW fsync", &[])
        .await
        .map_err(io::Error::other)?
        .get(0);
    if fsync != "on" {
        return Err(io::Error::other(
            "target PostgreSQL fsync is off; migration intent cannot be durable",
        ));
    }
    Ok(())
}

fn write_intent(target: &TargetDb, files: &[SourceFile]) -> io::Result<MigrationIntent> {
    let body = serde_json::to_value(files).map_err(io::Error::other)?;
    let source_sha256 = source_manifest_sha256(files)?;
    let operation_id = new_operation_id()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (mut client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await.map_err(io::Error::other)?;
        tokio::spawn(async move { let _ = connection.await; });
        require_durable_commit(&client).await?;
        let identity = target_identity(&client).await?;
        if identity.database_name != target.name {
            return Err(io::Error::other("target database identity differs from URI"));
        }
        let transaction = client.transaction().await.map_err(io::Error::other)?;
        transaction.batch_execute("SET LOCAL synchronous_commit = on; CREATE TABLE public.decepticon_python_migration_intent (id integer PRIMARY KEY CHECK (id = 1), format_version integer NOT NULL CHECK (format_version = 1), operation_id text NOT NULL, source_sha256 text NOT NULL, source_files jsonb NOT NULL, cluster_system_id text NOT NULL, database_oid text NOT NULL, database_name text NOT NULL, completed boolean NOT NULL DEFAULT false)")
            .await.map_err(io::Error::other)?;
        transaction.execute("INSERT INTO public.decepticon_python_migration_intent (id, format_version, operation_id, source_sha256, source_files, cluster_system_id, database_oid, database_name) VALUES (1, 1, $1, $2, $3, $4, $5, $6)", &[&operation_id, &source_sha256, &body, &identity.cluster_system_id, &identity.database_oid, &identity.database_name])
            .await.map_err(io::Error::other)?;
        transaction.commit().await.map_err(io::Error::other)?;
        Ok(MigrationIntent {
            operation_id,
            source_sha256,
            source_files: files.to_vec(),
            target: identity,
            completed: false,
        })
    })
}

fn read_intent(target: &TargetDb) -> io::Result<Option<MigrationIntent>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await.map_err(io::Error::other)?;
        tokio::spawn(async move { let _ = connection.await; });
        let exists: bool = client.query_one("SELECT to_regclass('public.decepticon_python_migration_intent') IS NOT NULL", &[])
            .await.map_err(io::Error::other)?.get(0);
        if !exists {
            return Ok(None);
        }
        let rows = client.query("SELECT id, format_version, operation_id, source_sha256, source_files, cluster_system_id, database_oid, database_name, completed FROM public.decepticon_python_migration_intent", &[])
            .await.map_err(|_| io::Error::other("migration intent is unreadable"))?;
        if rows.len() != 1
            || rows[0].try_get::<_, i32>(0).ok() != Some(1)
            || rows[0].try_get::<_, i32>(1).ok() != Some(1)
        {
            return Err(io::Error::other("migration intent is missing or malformed"));
        }
        let row = &rows[0];
        let body: Value = row.try_get(4).map_err(io::Error::other)?;
        let source_files = serde_json::from_value(body)
            .map_err(|_| io::Error::other("migration intent source manifest is malformed"))?;
        Ok(Some(MigrationIntent {
            operation_id: row.try_get(2).map_err(io::Error::other)?,
            source_sha256: row.try_get(3).map_err(io::Error::other)?,
            source_files,
            target: TargetIdentity {
                cluster_system_id: row.try_get(5).map_err(io::Error::other)?,
                database_oid: row.try_get(6).map_err(io::Error::other)?,
                database_name: row.try_get(7).map_err(io::Error::other)?,
            },
            completed: row.try_get(8).map_err(io::Error::other)?,
        }))
    })
}

fn verify_intent(
    target: &TargetDb,
    files: &[SourceFile],
    intent: &MigrationIntent,
) -> io::Result<()> {
    if !intent.completed
        || intent.source_files != files
        || intent.source_sha256 != source_manifest_sha256(files)?
    {
        return Err(io::Error::other(
            "migration intent differs from SOURCE or is incomplete",
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let identity = target_identity(&client).await?;
        if identity != intent.target || identity.database_name != target.name {
            return Err(io::Error::other(
                "migration target identity differs from intent",
            ));
        }
        Ok(())
    })
}

fn canonical_json_sha256(value: &Value) -> io::Result<String> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            Value::Object(fields) => {
                let mut keys = fields.keys().collect::<Vec<_>>();
                keys.sort_unstable();
                let mut output = Map::new();
                for key in keys {
                    output.insert(key.clone(), sorted(&fields[key]));
                }
                Value::Object(output)
            }
            _ => value.clone(),
        }
    }
    let bytes = serde_json::to_vec(&sorted(value)).map_err(io::Error::other)?;
    Ok(hex(&Sha256::digest(bytes)))
}

/// Import-time evidence only. Keep assistant content in its original source
/// and live row, not a second copy in the long-lived migration receipt.
fn assistant_baseline(assistants: &[DecodedAssistant]) -> io::Result<Value> {
    let mut rows = Vec::with_capacity(assistants.len());
    for assistant in assistants {
        let mut versions = Vec::with_capacity(assistant.versions.len());
        for version in &assistant.versions {
            versions.push(json!({
                "version": version.version,
                "source_ordinal": version.source_ordinal,
                "payload_sha256": canonical_json_sha256(&version.record)?,
            }));
        }
        rows.push(json!({
            "assistant_id": assistant.id,
            "current_sha256": canonical_json_sha256(&assistant.record)?,
            "versions": versions,
        }));
    }
    Ok(json!({"format": "decepticon-assistant-digest-v1", "rows": rows}))
}

fn assistant_baseline_matches(
    baseline: &Value,
    assistants: &[DecodedAssistant],
) -> io::Result<bool> {
    // Early unmerged #2099 test receipts used the full decoded rows. Read them
    // without rewriting customer tables or retaining additional raw content.
    let expected = if baseline.is_array() {
        serde_json::to_value(assistants).map_err(io::Error::other)?
    } else {
        assistant_baseline(assistants)?
    };
    Ok(*baseline == expected)
}

fn write_receipt(
    target: &TargetDb,
    intent: &MigrationIntent,
    assistants: &[DecodedAssistant],
    items: &[DecodedItem],
) -> io::Result<()> {
    let body = serde_json::to_value(&intent.source_files).map_err(io::Error::other)?;
    let assistant_baseline = assistant_baseline(assistants)?;
    if intent.completed || intent.source_sha256 != source_manifest_sha256(&intent.source_files)? {
        return Err(io::Error::other(
            "migration intent is not pending or differs from SOURCE",
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (mut client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await.map_err(io::Error::other)?;
        tokio::spawn(async move { let _ = connection.await; });
        require_durable_commit(&client).await?;
        let identity = target_identity(&client).await?;
        if identity != intent.target || identity.database_name != target.name {
            return Err(io::Error::other("migration target identity differs from intent"));
        }
        let transaction = client.transaction().await.map_err(io::Error::other)?;
        transaction.batch_execute("SET LOCAL synchronous_commit = on; CREATE TABLE public.decepticon_python_migration_receipt (id integer PRIMARY KEY CHECK (id = 1), format_version integer NOT NULL CHECK (format_version = 1), source_files jsonb NOT NULL, assistant_baseline jsonb NOT NULL); CREATE TABLE public.decepticon_python_migration_store_item (prefix text NOT NULL, key text NOT NULL, value jsonb NOT NULL, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL, PRIMARY KEY (prefix, key))")
            .await.map_err(io::Error::other)?;
        for item in items {
            let prefix = item.namespace.join(".");
            transaction.execute("INSERT INTO public.decepticon_python_migration_store_item (prefix, key, value, created_at, updated_at) VALUES ($1, $2, $3, $4::text::timestamptz, $5::text::timestamptz)",
                &[&prefix, &item.key, &Value::Object(item.value.clone()), &item.created_at, &item.updated_at]).await.map_err(io::Error::other)?;
        }
        transaction.execute("INSERT INTO public.decepticon_python_migration_receipt (id, format_version, source_files, assistant_baseline) VALUES (1, 1, $1, $2)", &[&body, &assistant_baseline])
            .await.map_err(io::Error::other)?;
        let changed = transaction.execute("UPDATE public.decepticon_python_migration_intent SET completed = true WHERE id = 1 AND format_version = 1 AND completed = false AND operation_id = $1 AND source_sha256 = $2 AND source_files = $3 AND cluster_system_id = $4 AND database_oid = $5 AND database_name = $6", &[&intent.operation_id, &intent.source_sha256, &body, &identity.cluster_system_id, &identity.database_oid, &identity.database_name])
            .await.map_err(io::Error::other)?;
        if changed != 1 {
            return Err(io::Error::other("migration intent changed before receipt commit"));
        }
        transaction.commit().await.map_err(io::Error::other)
    })
}

fn read_receipt(target: &TargetDb) -> io::Result<MigrationReceipt> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await.map_err(io::Error::other)?;
        tokio::spawn(async move { let _ = connection.await; });
        let row = client.query_opt("SELECT source_files, to_jsonb(r)->'assistant_baseline' FROM public.decepticon_python_migration_receipt AS r WHERE id = 1 AND format_version = 1", &[])
            .await.map_err(|_| io::Error::other("migration receipt is missing or unreadable"))?
            .ok_or_else(|| io::Error::other("migration receipt is missing"))?;
        let body: Value = row.get(0);
        Ok(MigrationReceipt {
            files: serde_json::from_value(body).map_err(io::Error::other)?,
            assistant_baseline: row.get(1),
        })
    })
}

fn open_source(source: &Path) -> io::Result<SourceStore> {
    let dir = resolve_store(source)?;
    for ancestor in dir.ancestors() {
        if fs::symlink_metadata(ancestor)?.file_type().is_symlink() {
            return Err(io::Error::other("SOURCE path contains a symlink"));
        }
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() {
            return Err(io::Error::other("SOURCE contains a non-regular entry"));
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("SOURCE contains a non-UTF-8 file name"))?;
        let (sha256, bytes) = file_digest(&path)?;
        files.push(SourceFile {
            name,
            bytes,
            sha256,
        });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(SourceStore { dir, files })
}

fn resolve_store(source: &Path) -> io::Result<PathBuf> {
    let source = std::path::absolute(source)?;
    if fs::symlink_metadata(&source).is_ok_and(|entry| entry.file_type().is_symlink()) {
        return Err(io::Error::other("SOURCE directory is a symlink"));
    }
    if looks_like_store(&source) {
        return Ok(source);
    }
    let nested = source.join(".langgraph_api");
    if looks_like_store(&nested) {
        return Ok(nested);
    }
    Err(io::Error::other(
        "SOURCE is not a stopped .langgraph_api store",
    ))
}

fn looks_like_store(dir: &Path) -> bool {
    dir.is_dir()
        && dir.join(OPS).is_file()
        && checkpoint_shards(dir).map(|n| n > 0).unwrap_or(false)
}

fn checkpoint_shards(dir: &Path) -> io::Result<usize> {
    let mut count = 0usize;
    if !dir.is_dir() {
        return Ok(0);
    }
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".langgraph_checkpoint.") && name.ends_with(".pckl") {
            count += 1;
        }
    }
    Ok(count)
}

fn refuse_missing(store: &SourceStore) -> io::Result<()> {
    if !store.dir.join(OPS).is_file() {
        return Err(io::Error::other("missing ops file"));
    }
    if checkpoint_shards(&store.dir)? == 0 {
        return Err(io::Error::other("missing checkpoint shard"));
    }
    Ok(())
}

fn refuse_live(store: &SourceStore) -> io::Result<()> {
    for file in &store.files {
        if file.name.ends_with(".pckl.tmp") || file.name.ends_with(".tmp") {
            return Err(io::Error::other("SOURCE is live; stop writers first"));
        }
    }
    if store.dir.join(".langgraph_checkpoint.1.pckl.tmp").exists() {
        return Err(io::Error::other("SOURCE is live; stop writers first"));
    }
    if live_writer_present(&store.dir)? {
        return Err(io::Error::other("SOURCE is live; stop writers first"));
    }
    Ok(())
}

fn live_writer_present(store: &Path) -> io::Result<bool> {
    let store = fs::canonicalize(store)?;
    let parent = store
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| *name == ".langgraph_api")
        .and_then(|_| store.parent().map(Path::to_path_buf));
    let proc = Path::new("/proc");
    if !proc.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(proc)? {
        let entry = entry?;
        let pid = entry.file_name();
        let Some(pid) = pid.to_str() else {
            continue;
        };
        if !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let base = proc.join(pid);
        if let Ok(cwd) = fs::read_link(base.join("cwd"))
            && (cwd == store || parent.as_ref().is_some_and(|path| cwd == *path))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn hashes(store: &SourceStore) -> BTreeMap<String, String> {
    store
        .files
        .iter()
        .map(|file| (file.name.clone(), file.sha256.clone()))
        .collect()
}

fn copy_store(source: &Path, dest: &Path) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            return Err(io::Error::other("SOURCE contains a non-regular entry"));
        }
        let copied = dest.join(entry.file_name());
        fs::copy(entry.path(), &copied)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&copied, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

struct WorkDir {
    _root: tempfile::TempDir,
    source: PathBuf,
}

impl WorkDir {
    fn create() -> io::Result<Self> {
        Self::create_in(&std::env::temp_dir())
    }

    fn create_in(parent: &Path) -> io::Result<Self> {
        // Never delete a guessed path before creation or reuse an old copy.
        // On Unix, tempfile passes permissions to mkdir itself, so the root
        // is private from the instant it exists rather than after a chmod.
        let mut builder = tempfile::Builder::new();
        builder.prefix("python-checkpoint-migrate-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let root = builder.tempdir_in(parent)?;
        let source = root.path().join("source");
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut source_builder = fs::DirBuilder::new();
            source_builder.mode(0o700);
            source_builder.create(&source)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&source)?;
        Ok(Self {
            _root: root,
            source,
        })
    }
}

fn decode_copy(work: &WorkDir, baseline: Option<&PreparedSource>) -> io::Result<DecodedStore> {
    let (items, mut retry_counts) = preflight_auxiliary_files(&work.source)?;
    let storage = load_pickle(&work.source.join(".langgraph_checkpoint.1.pckl"))?;
    let writes = load_pickle(&work.source.join(".langgraph_checkpoint.2.pckl"))?;
    let blobs = load_pickle(&work.source.join(".langgraph_checkpoint.3.pckl"))?;
    let ops = load_pickle(&work.source.join(OPS))?;
    let storage =
        pickle_dict(&storage).ok_or_else(|| decode_error("store pickles have the wrong shape"))?;
    let ops =
        pickle_dict(&ops).ok_or_else(|| decode_error("store pickles have the wrong shape"))?;
    let assistants = decode_assistants(ops)?;
    let crons = decode_crons(ops, &assistants)?;
    let threads_in = match dict_get(ops, "threads") {
        None | Some(PickleValue::None) => &[][..],
        Some(PickleValue::List(items)) => items.as_slice(),
        Some(_) => return Err(decode_error("ops threads is not a list")),
    };
    let writes_map = pickle_dict(&writes)
        .ok_or_else(|| decode_error("checkpoint writes pickle is not a dict"))?;
    let blobs_map =
        pickle_dict(&blobs).ok_or_else(|| decode_error("checkpoint blobs pickle is not a dict"))?;
    if writes_map
        .values()
        .any(|value| pickle_dict(value).is_none())
    {
        return Err(decode_error("checkpoint writes map is not a dict"));
    }
    let mut threads = Vec::new();
    let mut thread_ids = BTreeSet::new();
    let mut consumed_writes = BTreeSet::new();
    let mut consumed_blobs = BTreeSet::new();
    for record in threads_in {
        let thread = decode_thread(
            record,
            storage,
            writes_map,
            blobs_map,
            &mut consumed_writes,
            &mut consumed_blobs,
        )?;
        if !thread_ids.insert(thread.thread_id.clone()) {
            return Err(decode_error("duplicate ops thread ID"));
        }
        threads.push(thread);
    }
    for key in storage.keys() {
        let HashableValue::String(thread_id) = key else {
            return Err(decode_error(
                "checkpoint storage has a non-string thread ID",
            ));
        };
        if !thread_ids.contains(thread_id) {
            return Err(decode_error("checkpoint storage has an unmatched thread"));
        }
    }
    if writes_map.keys().any(|key| !consumed_writes.contains(key)) {
        return Err(decode_error(
            "checkpoint writes have no matching checkpoint",
        ));
    }
    if blobs_map.keys().any(|key| !consumed_blobs.contains(key)) {
        return Err(decode_error("checkpoint blob has no matching version"));
    }
    if let Some(original) = baseline {
        reentry::compare_missing_counts(original, ops, &mut retry_counts)?;
    }
    let runs = decode_runs(ops, &thread_ids, &assistants, &retry_counts)?;
    Ok(DecodedStore {
        threads,
        assistants,
        items,
        crons,
        runs,
    })
}

fn preflight_auxiliary_files(
    source: &Path,
) -> io::Result<(Vec<DecodedItem>, BTreeMap<uuid::Uuid, u32>)> {
    const CHECKPOINT_FILES: &[&str] = &[
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        OPS,
    ];
    const AUXILIARY_FILES: &[&str] = &[
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ];
    let names = fs::read_dir(source)?
        .map(|entry| {
            entry?.file_name().into_string().map_err(|_| {
                decode_error("non-UTF-8 source file; migration refused before target writes")
            })
        })
        .collect::<io::Result<BTreeSet<_>>>()?;
    if names.len() != CHECKPOINT_FILES.len() + AUXILIARY_FILES.len()
        || CHECKPOINT_FILES
            .iter()
            .chain(AUXILIARY_FILES)
            .any(|name| !names.contains(*name))
    {
        return Err(decode_error(
            "unknown or missing source file; migration refused before target writes",
        ));
    }
    let mut items = Vec::new();
    let mut retry_counts = BTreeMap::new();
    for name in AUXILIARY_FILES {
        let value = load_pickle(&source.join(name))?;
        if *name == "store.pckl" {
            items = decode_store_items(&value)?;
        } else if *name == ".langgraph_retry_counter.pckl" {
            retry_counts = decode_run_retry_counts(&value)?;
        } else if !matches!(value, PickleValue::Dict(ref entries) if entries.is_empty()) {
            return Err(decode_error(format!(
                "{name} contains unmapped data; migration refused before target writes"
            )));
        }
    }
    Ok((items, retry_counts))
}

/// A v2 counter records claims already made. For a successful finished run,
/// that number is also its last attempt. Other statuses need a separate
/// recovery mapping, and a deleted run's counter has no target row.
fn decode_run_retry_counts(value: &PickleValue) -> io::Result<BTreeMap<uuid::Uuid, u32>> {
    let entries = pickle_dict(value)
        .ok_or_else(|| decode_error("retry counter is not a dict; migration refused"))?;
    let mut counts = BTreeMap::new();
    for (key, value) in entries {
        let HashableValue::Uuid(bits) = key else {
            return Err(decode_error(
                "retry counter key is not a UUID; migration refused",
            ));
        };
        let count = pickle_i64(value)
            .and_then(|count| u32::try_from(count).ok())
            .filter(|count| *count > 0)
            .ok_or_else(|| decode_error("retry counter value is invalid; migration refused"))?;
        counts.insert(uuid::Uuid::from_u128(*bits), count);
    }
    Ok(counts)
}

fn run_timestamp(value: Option<&PickleValue>) -> io::Result<String> {
    let Some(PickleValue::String(text)) = value else {
        return Err(decode_error("terminal run timestamp is malformed"));
    };
    quantum_agent_api::crons::parse_iso(text)
        .ok_or_else(|| decode_error("terminal run timestamp is malformed"))?;
    Ok(text.clone())
}

fn decode_runs(
    ops: &BTreeMap<HashableValue, PickleValue>,
    thread_ids: &BTreeSet<String>,
    assistants: &[DecodedAssistant],
    retry_counts: &BTreeMap<uuid::Uuid, u32>,
) -> io::Result<Vec<Run>> {
    let rows = match dict_get(ops, "runs") {
        Some(PickleValue::List(rows)) => rows,
        _ => return Err(decode_error("ops runs is not a list")),
    };
    let default_ids = V2_2_2_DEFAULT_GRAPH_IDS
        .iter()
        .map(|graph_id| v2_2_2_default_assistant_id(graph_id))
        .collect::<BTreeSet<_>>();
    let mut seen = BTreeSet::new();
    let mut runs = Vec::with_capacity(rows.len());
    for record in rows {
        let row =
            pickle_dict(record).ok_or_else(|| decode_error("terminal run row is not a dict"))?;
        const FIELDS: &[&str] = &[
            "run_id",
            "thread_id",
            "assistant_id",
            "created_at",
            "updated_at",
            "status",
            "metadata",
            "kwargs",
            "multitask_strategy",
        ];
        if row.len() != FIELDS.len()
            || row.keys().any(|key| match key {
                HashableValue::String(name) => !FIELDS.contains(&name.as_str()),
                _ => true,
            })
        {
            return Err(decode_error("terminal run has unknown or missing fields"));
        }
        let run_id = run_uuid(dict_get(row, "run_id").expect("checked field roster"))
            .map_err(|_| decode_error("terminal run ID is malformed"))?;
        if !seen.insert(run_id) {
            return Err(decode_error("duplicate terminal run ID"));
        }
        let thread_id = run_uuid(dict_get(row, "thread_id").expect("checked field roster"))
            .map_err(|_| decode_error("terminal run thread ID is malformed"))?
            .to_string();
        if !thread_ids.contains(&thread_id) {
            return Err(decode_error("terminal run thread is missing from SOURCE"));
        }
        let assistant_id = run_uuid(dict_get(row, "assistant_id").expect("checked field roster"))
            .map_err(|_| decode_error("terminal run assistant ID is malformed"))?
            .to_string();
        if !default_ids.contains(&assistant_id)
            && !assistants
                .iter()
                .any(|assistant| assistant.id == assistant_id)
        {
            return Err(decode_error(
                "terminal run assistant is missing from SOURCE",
            ));
        }
        let status = match dict_get(row, "status") {
            Some(PickleValue::String(status)) => RunStatus::parse(status),
            _ => None,
        }
        .filter(|status| *status == RunStatus::Success)
        .ok_or_else(|| {
            decode_error("non-success or unknown run needs a separate recovery mapping")
        })?;
        let attempt = *retry_counts
            .get(&run_id)
            .ok_or_else(|| decode_error("terminal run has no saved claim counter"))?;
        let metadata = dict_get(row, "metadata").expect("checked field roster");
        let kwargs = dict_get(row, "kwargs").expect("checked field roster");
        let kwargs = terminal_run_kwargs(kwargs)?;
        if !plain_json_pickle(metadata) || !plain_json_pickle(&kwargs) {
            return Err(decode_error(
                "terminal run metadata or kwargs is not plain JSON",
            ));
        }
        let Value::Object(metadata) = jsonable(metadata)? else {
            return Err(decode_error("terminal run metadata is not an object"));
        };
        let kwargs = jsonable(&kwargs)?;
        if !kwargs.is_object()
            || !jsonb_strings_compatible(&Value::Object(metadata.clone()))
            || !jsonb_strings_compatible(&kwargs)
        {
            return Err(decode_error(
                "terminal run JSON is not representable in target",
            ));
        }
        let multitask_strategy = match dict_get(row, "multitask_strategy") {
            Some(PickleValue::String(value))
                if matches!(
                    value.as_str(),
                    "reject" | "rollback" | "interrupt" | "enqueue"
                ) =>
            {
                value.clone()
            }
            _ => return Err(decode_error("terminal run multitask strategy is invalid")),
        };
        runs.push(Run {
            run_id: run_id.to_string(),
            thread_id,
            assistant_id,
            metadata,
            status,
            kwargs,
            multitask_strategy,
            created_at: run_timestamp(dict_get(row, "created_at"))?,
            updated_at: run_timestamp(dict_get(row, "updated_at"))?,
            cancel_reason: None,
            cancel_action: None,
            attempt,
            drains: 0,
            resume: false,
        });
    }
    if seen.len() != retry_counts.len() {
        return Err(decode_error(
            "orphan retry counter needs a separate preservation mapping",
        ));
    }
    Ok(runs)
}

fn decode_store_items(value: &PickleValue) -> io::Result<Vec<DecodedItem>> {
    let namespaces = pickle_dict(value).ok_or_else(|| decode_error("store.pckl is not a dict"))?;
    let mut decoded = Vec::new();
    for (namespace, items) in namespaces {
        let HashableValue::Tuple(parts) = namespace else {
            return Err(decode_error("store.pckl namespace is not a string tuple"));
        };
        let ns = parts
            .iter()
            .map(|part| match part {
                HashableValue::String(label) => Ok(label.clone()),
                _ => Err(decode_error("store.pckl namespace is not a string tuple")),
            })
            .collect::<io::Result<Vec<_>>>()?;
        validate_namespace(&ns)
            .map_err(|_| decode_error("store.pckl namespace is invalid for Quantum"))?;
        let items = pickle_dict(items)
            .ok_or_else(|| decode_error("store.pckl namespace value is not a dict"))?;
        if items.is_empty() {
            return Err(decode_error(
                "store.pckl contains an empty namespace bucket that Quantum cannot preserve",
            ));
        }
        for (key, item) in items {
            let HashableValue::String(key) = key else {
                return Err(decode_error("store.pckl item key is not a string"));
            };
            if key.is_empty() || key.contains('\0') {
                return Err(decode_error(
                    "store.pckl Item key is invalid for Quantum/PostgreSQL",
                ));
            }
            let PickleValue::Item(fields) = item else {
                return Err(decode_error("store.pckl record is not an Item"));
            };
            const FIELDS: [&str; 5] = ["value", "key", "namespace", "created_at", "updated_at"];
            let published_fields = fields.len() == FIELDS.len()
                && fields.keys().all(|field| {
                    matches!(field, HashableValue::String(name)
                    if FIELDS.contains(&name.as_str()))
                });
            if !published_fields {
                return Err(decode_error(
                    "store.pckl Item slots are not the published five fields",
                ));
            }
            let matching_key = matches!(dict_get(fields, "key"), Some(PickleValue::String(item_key))
                if item_key == key);
            if !matching_key {
                return Err(decode_error("store.pckl Item key differs from map key"));
            }
            let item_namespace = dict_get(fields, "namespace")
                .ok_or_else(|| decode_error("store.pckl Item namespace is missing"))?;
            if pickle_hashable(item_namespace.clone()).ok().as_ref() != Some(namespace) {
                return Err(decode_error(
                    "store.pckl Item namespace differs from map namespace",
                ));
            }
            let item_value = dict_get(fields, "value");
            if !matches!(item_value, Some(PickleValue::Dict(_)))
                || !item_value.is_some_and(plain_json_pickle)
            {
                return Err(decode_error("store.pckl Item value is not a JSON object"));
            }
            let Value::Object(value) = jsonable(item_value.unwrap())? else {
                unreachable!()
            };
            if !item_jsonb_representable(&Value::Object(value.clone())) {
                return Err(decode_error(
                    "store.pckl Item value contains a PostgreSQL JSONB-incompatible string",
                ));
            }
            let mut times = Vec::new();
            for timestamp in ["created_at", "updated_at"] {
                let Some(PickleValue::String(text)) = dict_get(fields, timestamp) else {
                    return Err(decode_error(format!(
                        "store.pckl Item {timestamp} is not an ISO timestamp"
                    )));
                };
                let parsed = quantum_agent_api::crons::parse_iso(text).ok_or_else(|| {
                    decode_error(format!(
                        "store.pckl Item {timestamp} is not an ISO timestamp"
                    ))
                })?;
                if parsed.timestamp_subsec_nanos() % 1000 != 0 {
                    return Err(decode_error(
                        "store.pckl Item timestamp exceeds PostgreSQL microsecond precision",
                    ));
                }
                let micros = u64::try_from(parsed.timestamp_micros()).map_err(|_| {
                    decode_error("store.pckl Item timestamp predates Quantum store range")
                })?;
                if *text != quantum_agent_checkpoint::time::iso_from_micros(micros) {
                    return Err(decode_error(
                        "store.pckl Item timestamp is not an exact Quantum UTC representation",
                    ));
                }
                times.push((text.clone(), parsed));
            }
            if times[0].1 > times[1].1 {
                return Err(decode_error("store.pckl Item timestamps are reversed"));
            }
            decoded.push(DecodedItem {
                namespace: ns.clone(),
                key: key.clone(),
                value,
                created_at: times[0].0.clone(),
                updated_at: times[1].0.clone(),
            });
        }
    }
    Ok(decoded)
}

fn item_jsonb_representable(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.contains('\0'),
        Value::Array(items) => items.iter().all(item_jsonb_representable),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, value)| !key.contains('\0') && item_jsonb_representable(value)),
        _ => true,
    }
}

/// Decode every visible v2.2.2 assistant row before touching the target.
fn decode_assistants(
    ops: &BTreeMap<HashableValue, PickleValue>,
) -> io::Result<Vec<DecodedAssistant>> {
    let expected_keys = [
        "runs",
        "threads",
        "assistants",
        "assistant_versions",
        "crons",
    ];
    if ops.len() != expected_keys.len()
        || ops.keys().any(|key| match key {
            HashableValue::String(name) => !expected_keys.contains(&name.as_str()),
            _ => true,
        })
    {
        return Err(decode_error(
            "unknown or missing ops collection; migration refused before target writes",
        ));
    }
    let assistants = match dict_get(ops, "assistants") {
        Some(PickleValue::List(items)) => items,
        _ => {
            return Err(decode_error(
                "ops assistants is not a list; migration refused before target writes",
            ));
        }
    };
    let versions = match dict_get(ops, "assistant_versions") {
        Some(PickleValue::List(items)) => items,
        _ => {
            return Err(decode_error(
                "ops assistant_versions is not a list; migration refused before target writes",
            ));
        }
    };
    if assistants.len() < V2_2_2_DEFAULT_GRAPH_IDS.len()
        || versions.len() < V2_2_2_DEFAULT_GRAPH_IDS.len()
    {
        return Err(decode_error(
            "ops assistants or versions differ from the v2.2.2 system seeds; migration refused before target writes",
        ));
    }
    let default_graphs = V2_2_2_DEFAULT_GRAPH_IDS
        .iter()
        .map(|graph_id| (v2_2_2_default_assistant_id(graph_id), *graph_id))
        .collect::<BTreeMap<_, _>>();
    let mut decoded = Vec::with_capacity(assistants.len());
    let mut positions = BTreeMap::new();
    for record in assistants {
        let mut fields = assistant_fields(record, true)?;
        require_jsonb_assistant(&fields)?;
        let id = canonical_assistant_id(&mut fields)?;
        let assistant: Assistant = serde_json::from_value(fields.clone())
            .map_err(|_| decode_error("malformed ops assistant"))?;
        if serde_json::to_value(&assistant).map_err(io::Error::other)? != fields
            || assistant.assistant_id != id
        {
            return Err(decode_error("malformed ops assistant"));
        }
        if let Some(graph_id) = default_graphs.get(&id) {
            if assistant.graph_id != *graph_id {
                return Err(decode_error(
                    "system assistant graph ID differs from SOURCE roster",
                ));
            }
        } else if uuid::Uuid::parse_str(&id)
            .ok()
            .map(|id| id.get_version_num())
            != Some(4)
            || assistant.graph_id != "decepticon"
        {
            return Err(decode_error(
                "unsupported custom assistant identity or graph",
            ));
        }
        if positions.insert(id.clone(), decoded.len()).is_some() {
            return Err(decode_error("duplicate current assistant ID"));
        }
        decoded.push(DecodedAssistant {
            id,
            record: fields,
            versions: Vec::new(),
        });
    }
    if default_graphs.keys().any(|id| !positions.contains_key(id)) {
        return Err(decode_error("missing v2.2.2 system assistant"));
    }
    for (source_index, record) in versions.iter().enumerate() {
        let mut fields = assistant_fields(record, false)?;
        require_jsonb_assistant(&fields)?;
        let id = canonical_assistant_id(&mut fields)?;
        fields
            .as_object_mut()
            .expect("assistant fields is an object")
            .remove("assistant_id");
        let version: AssistantVersion = serde_json::from_value(fields.clone())
            .map_err(|_| decode_error("malformed ops assistant version"))?;
        let version_number = i32::try_from(version.version)
            .map_err(|_| decode_error("assistant version exceeds target range"))?;
        let source_ordinal = i64::try_from(source_index)
            .map_err(|_| decode_error("assistant source ordinal exceeds target range"))?;
        let position = *positions
            .get(&id)
            .ok_or_else(|| decode_error("orphan assistant version"))?;
        let assistant = &mut decoded[position];
        let expected_graph = default_graphs.get(&id).copied().unwrap_or("decepticon");
        if version_number < 1
            || version.graph_id != expected_graph
            || serde_json::to_value(&version).map_err(io::Error::other)? != fields
        {
            return Err(decode_error("malformed or unsupported assistant version"));
        }
        assistant.versions.push(DecodedAssistantVersion {
            version: version_number,
            source_ordinal,
            record: fields,
        });
    }
    for assistant in &decoded {
        let current = assistant
            .record
            .get("version")
            .and_then(Value::as_i64)
            .ok_or_else(|| decode_error("assistant has no current version"))?;
        if !assistant
            .versions
            .iter()
            .any(|version| i64::from(version.version) == current)
        {
            return Err(decode_error(
                "assistant current version is missing from SOURCE",
            ));
        }
    }
    Ok(decoded)
}

fn canonical_assistant_id(fields: &mut Value) -> io::Result<String> {
    let id = fields
        .get("assistant_id")
        .and_then(Value::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or_else(|| decode_error("malformed ops assistant ID"))?
        .to_string();
    fields["assistant_id"] = json!(id);
    Ok(id)
}

fn require_jsonb_assistant(value: &Value) -> io::Result<()> {
    fn contains_nul(value: &Value) -> bool {
        match value {
            Value::String(text) => text.contains('\0'),
            Value::Array(items) => items.iter().any(contains_nul),
            Value::Object(fields) => fields
                .iter()
                .any(|(key, item)| key.contains('\0') || contains_nul(item)),
            _ => false,
        }
    }
    if contains_nul(value) {
        return Err(decode_error(
            "assistant JSON contains NUL unsupported by PostgreSQL JSONB; migration refused before target writes",
        ));
    }
    Ok(())
}

/// A later Quantum version may extend a source version's tie group only at
/// its end. Inserting before or between source ordinals changes both the old
/// API's stable order and `set_latest`'s first matching row.
fn preserves_source_version_order(
    source: &[DecodedAssistantVersion],
    version: i32,
    ordinal: i64,
) -> bool {
    source
        .iter()
        .filter(|row| row.version == version)
        .all(|row| row.source_ordinal < ordinal)
}

/// Preserve only stopped, threadless, disabled crons whose custom assistant is
/// copied in the same migration. An enabled cron or a system-seed reference
/// needs an execution and startup-seeding proof before it can be admitted.
fn decode_crons(
    ops: &BTreeMap<HashableValue, PickleValue>,
    assistants: &[DecodedAssistant],
) -> io::Result<Vec<Cron>> {
    let rows = match dict_get(ops, "crons") {
        Some(PickleValue::List(rows)) => rows,
        _ => return Err(decode_error("ops crons is not a list")),
    };
    const FIELDS: [&str; 14] = [
        "cron_id",
        "assistant_id",
        "thread_id",
        "user_id",
        "end_time",
        "schedule",
        "timezone",
        "payload",
        "next_run_date",
        "metadata",
        "on_run_completed",
        "enabled",
        "created_at",
        "updated_at",
    ];
    let mut ids = BTreeSet::new();
    let mut crons = Vec::with_capacity(rows.len());
    for row in rows {
        let fields = pickle_dict(row).ok_or_else(|| decode_error("ops cron is not a dict"))?;
        if fields.len() != FIELDS.len()
            || fields.keys().any(|key| match key {
                HashableValue::String(name) => !FIELDS.contains(&name.as_str()),
                _ => true,
            })
            || !["payload", "metadata"]
                .into_iter()
                .all(|field| dict_get(fields, field).is_some_and(plain_json_pickle))
        {
            return Err(decode_error("ops cron has unknown or non-JSON fields"));
        }
        let record = jsonable(row)?;
        if !jsonb_strings_compatible(&record) {
            return Err(decode_error(
                "ops cron contains a NUL string that PostgreSQL JSONB cannot store",
            ));
        }
        let cron: Cron = serde_json::from_value(record.clone())
            .map_err(|_| decode_error("ops cron differs from Quantum Cron shape"))?;
        if cron.to_json() != record
            || !ids.insert(cron.cron_id.clone())
            || uuid::Uuid::parse_str(&cron.cron_id)
                .ok()
                .as_ref()
                .map(ToString::to_string)
                != Some(cron.cron_id.clone())
            || uuid::Uuid::parse_str(&cron.assistant_id)
                .ok()
                .as_ref()
                .map(ToString::to_string)
                != Some(cron.assistant_id.clone())
        {
            return Err(decode_error(
                "ops cron ID or fields are malformed or duplicated",
            ));
        }
        if cron.enabled || cron.thread_id.is_some() {
            return Err(decode_error(
                "enabled or thread-bound cron needs a separate execution proof; migration refused before target writes",
            ));
        }
        if !assistants
            .iter()
            .any(|assistant| assistant.id == cron.assistant_id)
        {
            return Err(decode_error(
                "cron assistant is not a migrated custom assistant; migration refused before target writes",
            ));
        }
        if cron.payload.get("assistant_id").and_then(Value::as_str)
            != Some(cron.assistant_id.as_str())
            || cron
                .payload
                .get("config")
                .and_then(|config| config.pointer("/configurable/cron_id"))
                .and_then(Value::as_str)
                != Some(cron.cron_id.as_str())
            || !matches!(cron.on_run_completed.as_deref(), Some("delete" | "keep"))
            || cron
                .schedule
                .parse::<quantum_agent_api::crons::Schedule>()
                .is_err()
            || quantum_agent_api::crons::parse_tz(cron.timezone.as_deref()).is_err()
            || [
                cron.created_at.as_str(),
                cron.updated_at.as_str(),
                cron.next_run_date.as_str(),
            ]
            .into_iter()
            .any(|value| quantum_agent_api::crons::parse_iso(value).is_none())
            || cron
                .end_time
                .as_deref()
                .is_some_and(|value| quantum_agent_api::crons::parse_iso(value).is_none())
        {
            return Err(decode_error(
                "ops cron schedule, payload, or timestamp is malformed",
            ));
        }
        crons.push(cron);
    }
    Ok(crons)
}

fn jsonb_strings_compatible(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.contains('\0'),
        Value::Array(items) => items.iter().all(jsonb_strings_compatible),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, value)| !key.contains('\0') && jsonb_strings_compatible(value)),
        _ => true,
    }
}

fn assistant_fields(record: &PickleValue, current: bool) -> io::Result<Value> {
    let map =
        pickle_dict(record).ok_or_else(|| decode_error("malformed custom assistant record"))?;
    let expected = if current {
        [
            "assistant_id",
            "graph_id",
            "config",
            "context",
            "metadata",
            "name",
            "description",
            "version",
            "created_at",
            "updated_at",
        ]
        .as_slice()
    } else {
        [
            "assistant_id",
            "graph_id",
            "config",
            "context",
            "metadata",
            "name",
            "description",
            "version",
            "created_at",
        ]
        .as_slice()
    };
    if map.len() != expected.len()
        || map.keys().any(|key| match key {
            HashableValue::String(name) => !expected.contains(&name.as_str()),
            _ => true,
        })
    {
        return Err(decode_error(
            "custom assistant has unknown or missing fields",
        ));
    }
    seed_timestamp(dict_get(map, "created_at"), "created_at")?;
    if current {
        seed_timestamp(dict_get(map, "updated_at"), "updated_at")?;
    }
    for key in ["config", "context", "metadata"] {
        if !dict_get(map, key).is_some_and(plain_json_pickle) {
            return Err(decode_error(
                "custom assistant has non-JSON config, context or metadata",
            ));
        }
    }
    let fields = jsonable(record)?;
    if !fields.get("config").is_some_and(Value::is_object)
        || !fields.get("context").is_some_and(Value::is_object)
        || !fields.get("metadata").is_some_and(Value::is_object)
    {
        return Err(decode_error(
            "custom assistant config, context or metadata is malformed",
        ));
    }
    Ok(fields)
}

fn plain_json_pickle(value: &PickleValue) -> bool {
    match value {
        PickleValue::None | PickleValue::Bool(_) | PickleValue::I64(_) | PickleValue::String(_) => {
            true
        }
        PickleValue::Int(number) => number.parse::<i64>().is_ok(),
        PickleValue::F64(number) => number.is_finite(),
        PickleValue::List(items) => items.iter().all(plain_json_pickle),
        PickleValue::Dict(items) => items.iter().all(|(key, value)| {
            matches!(key, HashableValue::String(_)) && plain_json_pickle(value)
        }),
        _ => false,
    }
}

// langgraph_api 0.10.0 stream.py attaches this process-local callback to the
// run's mutable config when executing a local graph. In the 0.30.0 in-memory
// store the same kwargs object is retained after the run succeeds. A completed
// run cannot call it again, and a function pointer has no JSON representation.
// Drop only the exact framework hook at its exact framework path; all other
// non-JSON values still fail the terminal-run preflight.
fn terminal_run_kwargs(value: &PickleValue) -> io::Result<PickleValue> {
    let mut kwargs = value.clone();
    let PickleValue::Dict(kwargs_map) = &mut kwargs else {
        return Err(decode_error("terminal run kwargs is not an object"));
    };
    if let Some(PickleValue::Dict(config_map)) =
        kwargs_map.get_mut(&HashableValue::String("config".into()))
        && let Some(PickleValue::Dict(configurable_map)) =
            config_map.get_mut(&HashableValue::String("configurable".into()))
    {
        let hook = HashableValue::String("__pregel_node_finished".into());
        if matches!(
            configurable_map.get(&hook),
            Some(PickleValue::Global(module, name))
                if module == "langgraph_api.metadata" && name == "incr_nodes"
        ) {
            configurable_map.remove(&hook);
        }
    }
    Ok(kwargs)
}

// Report only schema paths and pickle kinds. Source keys outside the pinned
// run schema are deliberately hidden; this inventory must never reveal user
// metadata, authentication context, values, or IDs in a public CI artifact.
fn collect_non_json_shapes(value: &PickleValue, path: &str, shapes: &mut BTreeSet<String>) {
    if shapes.len() >= 32 || path.len() > 160 {
        return;
    }
    match value {
        PickleValue::List(items) | PickleValue::Tuple(items) => {
            if matches!(value, PickleValue::Tuple(_)) {
                shapes.insert(format!("{path}: tuple"));
            }
            for item in items {
                collect_non_json_shapes(item, &format!("{path}[]"), shapes);
            }
        }
        PickleValue::Dict(items) => {
            for (key, item) in items {
                let segment = match key {
                    HashableValue::String(name)
                        if matches!(
                            name.as_str(),
                            "config"
                                | "configurable"
                                | "context"
                                | "metadata"
                                | "input"
                                | "command"
                                | "stream_mode"
                                | "interrupt_before"
                                | "interrupt_after"
                                | "webhook"
                                | "feedback_keys"
                                | "temporary"
                                | "subgraphs"
                                | "resumable"
                                | "checkpoint_during"
                                | "durability"
                                | "tags"
                                | "checkpoint_id"
                                | "run_id"
                                | "thread_id"
                                | "graph_id"
                                | "assistant_id"
                                | "user_id"
                                | "langgraph_auth_user"
                                | "langgraph_auth_user_id"
                                | "langgraph_auth_permissions"
                                | "langgraph_request_id"
                                | "__langsmith_project__"
                                | "__langsmith_example_id__"
                                | "__request_start_time_ms__"
                                | "__after_seconds__"
                        ) =>
                    {
                        name.as_str()
                    }
                    HashableValue::String(_) => "<key>",
                    _ => {
                        shapes.insert(format!("{path}: non-string-key"));
                        "<key>"
                    }
                };
                collect_non_json_shapes(item, &format!("{path}.{segment}"), shapes);
            }
        }
        _ if !plain_json_pickle(value) => {
            let kind = match value {
                PickleValue::Int(_) => "large-int",
                PickleValue::F64(_) => "non-finite-float",
                PickleValue::Bytes(_) => "bytes",
                PickleValue::Uuid(_) => "uuid",
                PickleValue::Set(_) => "set",
                PickleValue::FrozenSet(_) => "frozenset",
                PickleValue::Item(_) => "item",
                PickleValue::UnbuiltItem(_) => "unbuilt-item",
                PickleValue::Global(module, name) => {
                    shapes.insert(format!(
                        "{path}: {}",
                        known_global_kind(module, name, "global")
                    ));
                    return;
                }
                PickleValue::Instance(module, name, _) => {
                    shapes.insert(format!(
                        "{path}: {}",
                        known_global_kind(module, name, "instance")
                    ));
                    return;
                }
                _ => "other",
            };
            shapes.insert(format!("{path}: {kind}"));
        }
        _ => {}
    }
}

fn known_global_kind(module: &str, name: &str, kind: &str) -> String {
    // The qualification fixture is synthetic, but run-catalog is also a
    // general CLI. Only qualified names in public dependency namespaces are
    // disclosed; arbitrary application classes remain hidden.
    let public_module = matches!(
        module,
        "builtins"
            | "__builtin__"
            | "uuid"
            | "datetime"
            | "typing"
            | "types"
            | "collections"
            | "functools"
            | "pathlib"
    ) || [
        "langgraph",
        "langgraph_api",
        "langgraph_sdk",
        "langgraph_runtime",
        "langgraph_checkpoint",
        "langchain",
        "langchain_core",
        "pydantic",
        "pydantic_core",
        "decepticon",
    ]
    .iter()
    .any(|prefix| {
        module == *prefix
            || module
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    });
    let identifier = |part: &str| {
        !part.is_empty()
            && part.len() <= 64
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    };
    if public_module && module.split('.').all(identifier) && identifier(name) {
        format!("{kind} {module}.{name}")
    } else {
        kind.to_owned()
    }
}

fn seed_timestamp(value: Option<&PickleValue>, name: &str) -> io::Result<String> {
    // The bounded pickle reader normalizes datetime REDUCE to an ISO string.
    let Some(PickleValue::String(text)) = value else {
        return Err(decode_error(format!(
            "malformed ops system assistant {name}"
        )));
    };
    quantum_agent_api::crons::parse_iso(text)
        .ok_or_else(|| decode_error(format!("malformed ops system assistant {name}")))?;
    Ok(text.clone())
}

fn decode_thread(
    record: &PickleValue,
    storage: &BTreeMap<HashableValue, PickleValue>,
    writes_map: &BTreeMap<HashableValue, PickleValue>,
    blobs_map: &BTreeMap<HashableValue, PickleValue>,
    consumed_writes: &mut BTreeSet<HashableValue>,
    consumed_blobs: &mut BTreeSet<HashableValue>,
) -> io::Result<DecodedThread> {
    let Some(record) = pickle_dict(record) else {
        return Ok(malformed_thread());
    };
    let Some(thread_id) = dict_get(record, "thread_id").and_then(pickle_truthy_string) else {
        return Ok(malformed_thread());
    };
    let mut checkpoints = Vec::new();
    let mut messages_readable = false;
    if let Some(ns_map) = dict_get_value(storage, &thread_id) {
        let ns_map = pickle_dict(ns_map)
            .ok_or_else(|| decode_error("checkpoint namespace map is not a dict"))?;
        for (ns, ck_map) in ns_map {
            if !matches!(ns, HashableValue::String(_)) {
                return Err(decode_error("checkpoint namespace is not a string"));
            }
            let ck_map = pickle_dict(ck_map)
                .ok_or_else(|| decode_error("checkpoint ID map is not a dict"))?;
            for (checkpoint_id, packed) in ck_map {
                if !matches!(checkpoint_id, HashableValue::String(_)) {
                    return Err(decode_error("checkpoint ID is not a string"));
                }
                let PickleValue::Tuple(parts) = packed else {
                    return Err(decode_error("checkpoint record is not a tuple"));
                };
                if parts.len() != 3 {
                    return Err(decode_error("checkpoint record is not a 3-tuple"));
                }
                let checkpoint = loads_typed(&parts[0])?;
                let metadata = loads_typed(&parts[1])?;
                if !checkpoint.is_object()
                    || !checkpoint
                        .get("channel_versions")
                        .is_some_and(Value::is_object)
                {
                    return Err(decode_error("checkpoint body has no channel versions"));
                }
                if !metadata.is_object() {
                    return Err(decode_error("checkpoint metadata is not an object"));
                }
                if !jsonb_strings_compatible(&metadata) {
                    return Err(decode_error(
                        "checkpoint metadata is not representable in target JSONB",
                    ));
                }
                let mut channel_blobs = BTreeMap::new();
                if let Some(versions) = checkpoint
                    .get("channel_versions")
                    .and_then(Value::as_object)
                {
                    for (channel, version) in versions {
                        let key = blob_key(&thread_id, ns, channel, version);
                        let packed_blob = blobs_map
                            .get(&key)
                            .ok_or_else(|| decode_error("checkpoint version has no blob"))?;
                        let (kind, data) = typed_pair(packed_blob)?;
                        consumed_blobs.insert(key);
                        channel_blobs.insert(
                            channel.clone(),
                            DecodedBlob {
                                version: json_text(version),
                                kind: kind.clone(),
                                data_b64: base64::engine::general_purpose::STANDARD.encode(&data),
                            },
                        );
                        if channel == "messages" {
                            messages_readable =
                                matches!(loads_typed_parts(&kind, &data), Ok(Value::Array(_)));
                        }
                    }
                }
                let write_key = write_key(&thread_id, ns, checkpoint_id);
                consumed_writes.insert(write_key.clone());
                let writes = writes_map
                    .get(&write_key)
                    .map(decode_writes)
                    .transpose()?
                    .unwrap_or_default();
                checkpoints.push(DecodedCheckpoint {
                    ns: ns_text(ns),
                    checkpoint_id: hashable_text(checkpoint_id),
                    parent_checkpoint_id: parent_id(&parts[2]),
                    checkpoint,
                    metadata,
                    blobs: channel_blobs,
                    writes,
                });
            }
        }
    }
    let parents = checkpoints
        .iter()
        .filter_map(|checkpoint| {
            checkpoint
                .parent_checkpoint_id
                .as_ref()
                .map(|parent| (checkpoint.ns.clone(), parent.clone()))
        })
        .collect::<BTreeSet<_>>();
    let pending_leaf_writes = checkpoints.iter().any(|checkpoint| {
        !checkpoint.writes.is_empty()
            && !parents.contains(&(checkpoint.ns.clone(), checkpoint.checkpoint_id.clone()))
    });
    let metadata = match dict_get(record, "metadata") {
        None | Some(PickleValue::None) => Map::new(),
        Some(value) => match jsonable(value)? {
            Value::Object(map) => map,
            _ => return Err(decode_error("thread metadata is not an object")),
        },
    };
    Ok(DecodedThread {
        thread_id,
        status: dict_get(record, "status")
            .map(pickle_status)
            .unwrap_or_default(),
        created_at: iso_field(dict_get(record, "created_at"))?,
        updated_at: iso_field(dict_get(record, "updated_at"))?,
        state_updated_at: iso_field(dict_get(record, "state_updated_at"))?,
        metadata,
        config: jsonable(
            dict_get(record, "config").unwrap_or(&PickleValue::Dict(BTreeMap::new())),
        )?,
        values: optional_json(dict_get(record, "values"))?,
        interrupts: optional_json(dict_get(record, "interrupts"))?,
        error: optional_json(dict_get(record, "error"))?,
        checkpoints,
        pending_leaf_writes,
        messages_readable,
    })
}

fn decode_writes(value: &PickleValue) -> io::Result<Vec<DecodedWrite>> {
    let writes =
        pickle_dict(value).ok_or_else(|| decode_error("checkpoint writes are not a dict"))?;
    if writes.is_empty() {
        return Err(decode_error(
            "empty checkpoint write group has unverified semantics",
        ));
    }
    let mut decoded = Vec::with_capacity(writes.len());
    for (key, value) in writes {
        let HashableValue::Tuple(key) = key else {
            return Err(decode_error("checkpoint write key is not a tuple"));
        };
        let [HashableValue::String(task_id), index] = key.as_slice() else {
            return Err(decode_error("checkpoint write key has the wrong shape"));
        };
        let idx = match index {
            HashableValue::I64(value) => i32::try_from(*value).ok(),
            HashableValue::Int(value) => value.parse::<i32>().ok(),
            _ => return Err(decode_error("checkpoint write index is not an integer")),
        }
        .ok_or_else(|| decode_error("checkpoint write index exceeds PostgreSQL integer"))?;
        let PickleValue::Tuple(parts) = value else {
            return Err(decode_error("checkpoint write is not a tuple"));
        };
        let [
            PickleValue::String(value_task_id),
            PickleValue::String(channel),
            typed,
            PickleValue::String(task_path),
        ] = parts.as_slice()
        else {
            return Err(decode_error("checkpoint write has the wrong shape"));
        };
        if value_task_id != task_id {
            return Err(decode_error("checkpoint write task ID differs from key"));
        }
        let (kind, data) = typed_pair(typed)?;
        loads_typed_parts(&kind, &data)?;
        decoded.push(DecodedWrite {
            task_id: task_id.clone(),
            idx,
            task_path: task_path.clone(),
            channel: channel.clone(),
            kind,
            data_b64: base64::engine::general_purpose::STANDARD.encode(data),
        });
    }
    Ok(decoded)
}

fn malformed_thread() -> DecodedThread {
    DecodedThread {
        thread_id: String::new(),
        status: "malformed".to_owned(),
        created_at: String::new(),
        updated_at: String::new(),
        state_updated_at: String::new(),
        metadata: Map::new(),
        config: json!({}),
        values: None,
        interrupts: None,
        error: None,
        checkpoints: Vec::new(),
        pending_leaf_writes: false,
        messages_readable: false,
    }
}

fn unpickle(data: &[u8]) -> Result<PickleValue, String> {
    let mut reader = PickleReader {
        data,
        i: 0,
        stack: Vec::new(),
        marks: Vec::new(),
        memo: BTreeMap::new(),
        stack_memo: BTreeMap::new(),
        referenced_mutables: BTreeSet::new(),
        changed_after_reference: false,
    };
    reader.run()
}

struct PickleReader<'a> {
    data: &'a [u8],
    i: usize,
    stack: Vec<PickleValue>,
    marks: Vec<usize>,
    memo: BTreeMap<u32, PickleValue>,
    stack_memo: BTreeMap<usize, Vec<u32>>,
    referenced_mutables: BTreeSet<u32>,
    changed_after_reference: bool,
}

impl<'a> PickleReader<'a> {
    fn run(&mut self) -> Result<PickleValue, String> {
        loop {
            let op = self.u8()?;
            match op {
                b'\x80' => {
                    let _proto = self.u8()?;
                }
                b'\x95' => {
                    let _len = self.u64()?;
                }
                b'.' => {
                    if self.changed_after_reference {
                        return Err("mutable pickle alias changed after reference".into());
                    }
                    return self.pop();
                }
                b'(' => self.marks.push(self.stack.len()),
                b'N' => self.stack.push(PickleValue::None),
                b'\x88' => self.stack.push(PickleValue::Bool(true)),
                b'\x89' => self.stack.push(PickleValue::Bool(false)),
                b'K' => {
                    let value = self.u8()? as i64;
                    self.stack.push(PickleValue::I64(value));
                }
                b'M' => {
                    let value = self.u16()? as i64;
                    self.stack.push(PickleValue::I64(value));
                }
                b'J' => {
                    let value = self.i32()? as i64;
                    self.stack.push(PickleValue::I64(value));
                }
                b'\x8a' => {
                    let n = self.u8()? as usize;
                    let bytes = self.take(n)?.to_vec();
                    self.stack.push(pickle_int(&bytes)?);
                }
                b'\x8b' => {
                    let n = self.i32()? as usize;
                    let bytes = self.take(n)?.to_vec();
                    self.stack.push(pickle_int(&bytes)?);
                }
                b'G' => {
                    let bytes = self.array8()?;
                    self.stack.push(PickleValue::F64(f64::from_be_bytes(bytes)));
                }
                b'X' => {
                    let n = self.u32()? as usize;
                    let text = self.utf8(n)?;
                    self.stack.push(PickleValue::String(text));
                }
                b'\x8c' => {
                    let n = self.u8()? as usize;
                    let text = self.utf8(n)?;
                    self.stack.push(PickleValue::String(text));
                }
                b'\x8d' => {
                    let n = self.u64()? as usize;
                    let text = self.utf8(n)?;
                    self.stack.push(PickleValue::String(text));
                }
                b'C' => {
                    let n = self.u8()? as usize;
                    let bytes = self.take(n)?.to_vec();
                    self.stack.push(PickleValue::Bytes(bytes));
                }
                b'B' => {
                    let n = self.u32()? as usize;
                    let bytes = self.take(n)?.to_vec();
                    self.stack.push(PickleValue::Bytes(bytes));
                }
                b'\x8e' => {
                    let n = self.u64()? as usize;
                    let bytes = self.take(n)?.to_vec();
                    self.stack.push(PickleValue::Bytes(bytes));
                }
                b'U' => {
                    let n = self.u8()? as usize;
                    let text = latin1(self.take(n)?);
                    self.stack.push(PickleValue::String(text));
                }
                b'T' => {
                    let n = self.i32()? as usize;
                    let text = latin1(self.take(n)?);
                    self.stack.push(PickleValue::String(text));
                }
                b')' => self.stack.push(PickleValue::Tuple(Vec::new())),
                b'\x85' => {
                    let a = self.pop()?;
                    self.stack.push(PickleValue::Tuple(vec![a]));
                }
                b'\x86' => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.stack.push(PickleValue::Tuple(vec![a, b]));
                }
                b'\x87' => {
                    let c = self.pop()?;
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.stack.push(PickleValue::Tuple(vec![a, b, c]));
                }
                b't' => {
                    let items = self.pop_mark()?;
                    self.stack.push(PickleValue::Tuple(items));
                }
                b']' => self.stack.push(PickleValue::List(Vec::new())),
                b'a' => {
                    let item = self.pop()?;
                    match self.stack.last_mut() {
                        Some(PickleValue::List(items)) => items.push(item),
                        _ => return Err("APPEND without list".into()),
                    }
                    self.refresh_top_memo();
                }
                b'e' => {
                    let items = self.pop_mark()?;
                    match self.stack.last_mut() {
                        Some(PickleValue::List(list)) => list.extend(items),
                        _ => return Err("APPENDS without list".into()),
                    }
                    self.refresh_top_memo();
                }
                b'}' => self.stack.push(PickleValue::Dict(BTreeMap::new())),
                b's' => {
                    let value = self.pop()?;
                    let key = self.pop()?;
                    self.set_item(key, value)?;
                }
                b'u' => {
                    let items = self.pop_mark()?;
                    if items.len() % 2 != 0 {
                        return Err("SETITEMS needs pairs".into());
                    }
                    let mut pairs = items.into_iter();
                    while let (Some(key), Some(value)) = (pairs.next(), pairs.next()) {
                        self.set_item(key, value)?;
                    }
                }
                b'\x8f' => self.stack.push(PickleValue::Set(BTreeSet::new())),
                b'\x90' => {
                    let items = self.pop_mark()?;
                    match self.stack.last_mut() {
                        Some(PickleValue::Set(set)) => {
                            for item in items {
                                set.insert(pickle_hashable(item)?);
                            }
                        }
                        _ => return Err("ADDITEMS without set".into()),
                    }
                    self.refresh_top_memo();
                }
                b'\x91' => {
                    let items = self.pop_mark()?;
                    let mut set = BTreeSet::new();
                    for item in items {
                        set.insert(pickle_hashable(item)?);
                    }
                    self.stack.push(PickleValue::FrozenSet(set));
                }
                b'q' => {
                    let id = self.u8()? as u32;
                    self.memoize(id)?;
                }
                b'r' => {
                    let id = self.u32()?;
                    self.memoize(id)?;
                }
                b'\x94' => {
                    let id = self.memo.len() as u32;
                    self.memoize(id)?;
                }
                b'h' => {
                    let id = self.u8()? as u32;
                    self.push_memo(id)?;
                }
                b'j' => {
                    let id = self.u32()?;
                    self.push_memo(id)?;
                }
                b'c' => {
                    let module = self.line()?;
                    let name = self.line()?;
                    self.stack.push(PickleValue::Global(module, name));
                }
                b'\x93' => {
                    let name = self.pop_string()?;
                    let module = self.pop_string()?;
                    self.stack.push(PickleValue::Global(module, name));
                }
                b'R' => {
                    let args = self.pop()?;
                    let callable = self.pop()?;
                    self.stack.push(reduce_global(callable, args)?);
                }
                b'\x81' => {
                    let args = self.pop()?;
                    let class = self.pop()?;
                    // UUID objects are memoized before BUILD. Keep each
                    // unfinished instance distinct so a later BINGET sees
                    // its completed state, not the UUID class placeholder.
                    let instance = match class {
                        PickleValue::Global(module, name) if module == "uuid" && name == "UUID" => {
                            PickleValue::Global("__newobj_uuid__".into(), self.i.to_string())
                        }
                        PickleValue::Global(module, name)
                            if module == "langgraph.store.base" && name == "Item" =>
                        {
                            if !matches!(&args, PickleValue::Tuple(parts) if parts.is_empty()) {
                                return Err("Item NEWOBJ arguments are not empty".into());
                            }
                            PickleValue::UnbuiltItem(self.i)
                        }
                        PickleValue::Global(module, name) => {
                            if !matches!(&args, PickleValue::Tuple(parts) if parts.is_empty()) {
                                return Err("unknown NEWOBJ arguments are not empty".into());
                            }
                            PickleValue::Instance(module, name, self.i)
                        }
                        _ => return Err("NEWOBJ needs a class global".into()),
                    };
                    self.stack.push(instance);
                }
                b'b' => {
                    let state = self.pop()?;
                    let inst = self.pop()?;
                    let built = apply_build(inst.clone(), state)?;
                    if matches!(&inst, PickleValue::Global(module, _) if module == "__newobj_uuid__")
                        || matches!(
                            &inst,
                            PickleValue::UnbuiltItem(_) | PickleValue::Instance(_, _, _)
                        )
                    {
                        for memoized in self.memo.values_mut() {
                            if *memoized == inst {
                                *memoized = built.clone();
                            }
                        }
                    }
                    self.stack.push(built);
                }
                b'0' => {
                    self.pop()?;
                }
                b'2' => {
                    let top = self.stack.last().cloned().ok_or("DUP empty")?;
                    if matches!(
                        top,
                        PickleValue::Dict(_) | PickleValue::List(_) | PickleValue::Set(_)
                    ) {
                        return Err("mutable pickle DUP cannot preserve aliases".into());
                    }
                    self.stack.push(top);
                }
                other => return Err(format!("unsupported pickle opcode {other:#04x}")),
            }
        }
    }

    fn set_item(&mut self, key: PickleValue, value: PickleValue) -> Result<(), String> {
        let key = pickle_hashable(key)?;
        match self.stack.last_mut() {
            Some(PickleValue::Dict(map)) => {
                map.insert(key, value);
                self.refresh_top_memo();
                Ok(())
            }
            _ => Err("SETITEM without dict".into()),
        }
    }

    fn memoize(&mut self, id: u32) -> Result<(), String> {
        let value = self.stack.last().cloned().ok_or("memoize empty")?;
        if matches!(
            value,
            PickleValue::Dict(_) | PickleValue::List(_) | PickleValue::Set(_)
        ) {
            self.stack_memo
                .entry(self.stack.len() - 1)
                .or_default()
                .push(id);
        }
        self.memo.insert(id, value);
        Ok(())
    }

    fn push_memo(&mut self, id: u32) -> Result<(), String> {
        let value = self.memo_get(id)?;
        if matches!(
            value,
            PickleValue::Dict(_) | PickleValue::List(_) | PickleValue::Set(_)
        ) {
            self.stack_memo
                .entry(self.stack.len())
                .or_default()
                .push(id);
            self.referenced_mutables.insert(id);
        }
        self.stack.push(value);
        Ok(())
    }

    fn refresh_top_memo(&mut self) {
        let Some(value) = self.stack.last().cloned() else {
            return;
        };
        if let Some(ids) = self.stack_memo.get(&(self.stack.len() - 1)) {
            for id in ids {
                if self.referenced_mutables.contains(id) {
                    self.changed_after_reference = true;
                }
                self.memo.insert(*id, value.clone());
            }
        }
    }

    fn memo_get(&self, id: u32) -> Result<PickleValue, String> {
        self.memo
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("missing memo {id}"))
    }

    fn pop_mark(&mut self) -> Result<Vec<PickleValue>, String> {
        let mark = self.marks.pop().ok_or("missing mark")?;
        self.stack_memo.retain(|index, _| *index < mark);
        Ok(self.stack.split_off(mark))
    }

    fn pop(&mut self) -> Result<PickleValue, String> {
        self.stack_memo
            .remove(&(self.stack.len().saturating_sub(1)));
        self.stack.pop().ok_or_else(|| "pickle stack empty".into())
    }

    fn pop_string(&mut self) -> Result<String, String> {
        match self.pop()? {
            PickleValue::String(text) => Ok(text),
            _ => Err("STACK_GLOBAL needs strings".into()),
        }
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.array2()?))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.array4()?))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.array4()?))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.array8()?))
    }
    fn array2(&mut self) -> Result<[u8; 2], String> {
        self.take(2)?.try_into().map_err(|_| "short pickle".into())
    }
    fn array4(&mut self) -> Result<[u8; 4], String> {
        self.take(4)?.try_into().map_err(|_| "short pickle".into())
    }
    fn array8(&mut self) -> Result<[u8; 8], String> {
        self.take(8)?.try_into().map_err(|_| "short pickle".into())
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.i.checked_add(n).ok_or("pickle overflow")?;
        let slice = self.data.get(self.i..end).ok_or("truncated pickle")?;
        self.i = end;
        Ok(slice)
    }
    fn utf8(&mut self, n: usize) -> Result<String, String> {
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "pickle utf-8".into())
    }
    fn line(&mut self) -> Result<String, String> {
        let start = self.i;
        while self.i < self.data.len() && self.data[self.i] != b'\n' {
            self.i += 1;
        }
        if self.i >= self.data.len() {
            return Err("unterminated pickle line".into());
        }
        let line = latin1(&self.data[start..self.i]);
        self.i += 1;
        Ok(line)
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| *byte as char).collect()
}

fn pickle_int(bytes: &[u8]) -> Result<PickleValue, String> {
    if bytes.is_empty() {
        return Ok(PickleValue::I64(0));
    }
    if bytes.len() > 256 {
        return Err("pickle integer exceeds 256 bytes".into());
    }
    let negative = bytes.last().is_some_and(|byte| byte & 0x80 != 0);
    let mut magnitude = bytes.to_vec();
    if negative {
        for byte in &mut magnitude {
            *byte = !*byte;
        }
        for byte in &mut magnitude {
            let (next, carry) = byte.overflowing_add(1);
            *byte = next;
            if !carry {
                break;
            }
        }
    }
    let mut digits = vec![0_u8];
    for byte in magnitude.iter().rev() {
        let mut carry = u16::from(*byte);
        for digit in &mut digits {
            let value = u16::from(*digit) * 256 + carry;
            *digit = (value % 10) as u8;
            carry = value / 10;
        }
        while carry != 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    let mut decimal = digits
        .iter()
        .rev()
        .map(|digit| char::from(b'0' + digit))
        .collect::<String>();
    if negative && decimal != "0" {
        decimal.insert(0, '-');
    }
    if let Ok(small) = decimal.parse::<i64>() {
        Ok(PickleValue::I64(small))
    } else {
        Ok(PickleValue::Int(decimal))
    }
}

fn pickle_hashable(value: PickleValue) -> Result<HashableValue, String> {
    Ok(match value {
        PickleValue::None => HashableValue::None,
        PickleValue::Bool(flag) => HashableValue::Bool(flag),
        PickleValue::I64(number) => HashableValue::I64(number),
        PickleValue::Int(number) => HashableValue::Int(number),
        PickleValue::F64(number) => HashableValue::F64(number),
        PickleValue::Bytes(bytes) => HashableValue::Bytes(bytes),
        PickleValue::String(text) => HashableValue::String(text),
        PickleValue::Uuid(bits) => HashableValue::Uuid(bits),
        PickleValue::Tuple(items) => HashableValue::Tuple(
            items
                .into_iter()
                .map(pickle_hashable)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        PickleValue::FrozenSet(items) => HashableValue::FrozenSet(items),
        _ => return Err("unhashable pickle dict key".into()),
    })
}

fn reduce_global(callable: PickleValue, args: PickleValue) -> Result<PickleValue, String> {
    let PickleValue::Global(module, name) = callable else {
        return Err("REDUCE needs a global".into());
    };
    let PickleValue::Tuple(args) = args else {
        return Err("REDUCE needs a tuple".into());
    };
    match (module.as_str(), name.as_str()) {
        ("collections", "defaultdict") => match args.as_slice() {
            [PickleValue::Global(factory_module, factory_name)]
                if matches!(factory_module.as_str(), "__builtin__" | "builtins")
                    && factory_name == "dict" =>
            {
                Ok(PickleValue::Dict(BTreeMap::new()))
            }
            _ => Err("unsupported defaultdict factory".into()),
        },
        ("_codecs", "encode") => {
            let text = match args.first() {
                Some(PickleValue::String(text)) => text,
                _ => return Err("encode needs a latin1 string".into()),
            };
            Ok(PickleValue::Bytes(
                text.chars().map(|ch| ch as u8).collect(),
            ))
        }
        ("__builtin__" | "builtins", "set") => {
            let mut set = BTreeSet::new();
            if let Some(PickleValue::List(items) | PickleValue::Tuple(items)) = args.first() {
                for item in items {
                    set.insert(pickle_hashable(item.clone())?);
                }
            }
            Ok(PickleValue::Set(set))
        }
        ("__builtin__" | "builtins", "bytes") if args.is_empty() => {
            Ok(PickleValue::Bytes(Vec::new()))
        }
        ("datetime", "datetime") => datetime_from_reduce(&args),
        ("datetime", "date") => date_from_reduce(&args),
        ("datetime", "timedelta" | "timezone") => Ok(PickleValue::Tuple(args)),
        ("uuid", "UUID") => Ok(PickleValue::Global(module, name)),
        _ => Err(format!("unsupported pickle reduce {module}.{name}")),
    }
}

fn apply_build(inst: PickleValue, state: PickleValue) -> Result<PickleValue, String> {
    if matches!(&inst, PickleValue::Global(module, _) if module == "__newobj_uuid__") {
        let PickleValue::Dict(fields) = state else {
            return Err("UUID BUILD is not a dict".into());
        };
        if fields.len() != 1 {
            return Err("UUID BUILD has unexpected fields".into());
        }
        let bits = match fields.get(&HashableValue::String("int".to_owned())) {
            Some(PickleValue::I64(number)) if *number >= 0 => *number as u128,
            Some(PickleValue::Int(number)) => number
                .parse::<u128>()
                .map_err(|_| "UUID BUILD int is outside u128")?,
            _ => return Err("UUID BUILD has invalid int".into()),
        };
        return Ok(PickleValue::Uuid(bits));
    }
    if matches!(inst, PickleValue::UnbuiltItem(_)) {
        return match state {
            PickleValue::Tuple(parts) => match parts.as_slice() {
                [PickleValue::None, PickleValue::Dict(fields)] => {
                    Ok(PickleValue::Item(fields.clone()))
                }
                _ => Err("Item BUILD is not a two-part slot state".into()),
            },
            _ => Err("Item BUILD is not a slot state".into()),
        };
    }
    match state {
        PickleValue::None => Ok(inst),
        PickleValue::Dict(_) => Ok(state),
        PickleValue::Tuple(parts) if !parts.is_empty() => apply_build(inst, parts[0].clone()),
        other => Ok(other),
    }
}

fn datetime_from_reduce(args: &[PickleValue]) -> Result<PickleValue, String> {
    let payload = match args.first() {
        Some(PickleValue::Bytes(bytes)) if bytes.len() == 10 => bytes,
        _ => return Err("datetime payload is not 10 bytes".into()),
    };
    let mut parts = vec![PickleValue::Bytes(payload.clone())];
    if let Some(tz) = args.get(1) {
        parts.push(tz.clone());
    }
    datetime_iso(&PickleValue::Tuple(parts))
        .map(PickleValue::String)
        .ok_or_else(|| "datetime did not decode".into())
}

fn date_from_reduce(args: &[PickleValue]) -> Result<PickleValue, String> {
    let payload = match args.first() {
        Some(PickleValue::Bytes(bytes)) if bytes.len() == 4 => bytes,
        _ => return Err("date payload is not 4 bytes".into()),
    };
    let year = u16::from_be_bytes([payload[0], payload[1]]);
    Ok(PickleValue::String(format!(
        "{year:04}-{:02}-{:02}",
        payload[2], payload[3]
    )))
}

fn load_pickle(path: &Path) -> io::Result<PickleValue> {
    let bytes = fs::read(path)?;
    unpickle(&bytes).map_err(|error| decode_error(format!("{}: {error}", path.display())))
}

fn loads_typed(value: &PickleValue) -> io::Result<Value> {
    let (kind, data) = typed_pair(value)?;
    loads_typed_parts(&kind, &data)
}

fn loads_typed_parts(kind: &str, data: &[u8]) -> io::Result<Value> {
    match kind {
        "null" => Ok(Value::Null),
        "json" => serde_json::from_slice(data).map_err(|error| decode_error(error.to_string())),
        "bytes" | "bytearray" => Ok(json!({
            "$bytes": base64::engine::general_purpose::STANDARD.encode(data)
        })),
        "msgpack" => {
            let value = quantum_agent_checkpoint::serde::jsonplus::decode(data);
            if value.is_null() && data != [0xc0] {
                return Err(decode_error("typed checkpoint msgpack did not decode"));
            }
            Ok(value)
        }
        "pickle" => jsonable(&unpickle(data).map_err(decode_error)?),
        other => Err(decode_error(format!(
            "typed checkpoint kind {other} is unsupported"
        ))),
    }
}

fn typed_pair(value: &PickleValue) -> io::Result<(String, Vec<u8>)> {
    let PickleValue::Tuple(parts) = value else {
        return Err(decode_error(
            "typed checkpoint value is not a (kind, bytes) pair",
        ));
    };
    if parts.len() != 2 {
        return Err(decode_error(
            "typed checkpoint value is not a (kind, bytes) pair",
        ));
    }
    let PickleValue::String(kind) = &parts[0] else {
        return Err(decode_error("typed checkpoint value has the wrong kinds"));
    };
    let data = match &parts[1] {
        PickleValue::Bytes(data) => data.clone(),
        _ => return Err(decode_error("typed checkpoint value has the wrong kinds")),
    };
    Ok((kind.clone(), data))
}

fn jsonable(value: &PickleValue) -> io::Result<Value> {
    if let Some(iso) = datetime_iso(value) {
        return Ok(Value::String(iso));
    }
    if let Some(uuid) = uuid_text(value) {
        return Ok(Value::String(uuid));
    }
    if let PickleValue::Dict(map) = value
        && let Some(state) = dict_get(map, "__dict__")
    {
        let mut converted = jsonable(state)?;
        if let Value::Object(fields) = &mut converted
            && let Some(extra) = dict_get(map, "__pydantic_extra__")
            && let Value::Object(extra_fields) = jsonable(extra)?
        {
            for (key, item) in extra_fields {
                fields.entry(key).or_insert(item);
            }
        }
        return Ok(converted);
    }
    Ok(match value {
        PickleValue::None => Value::Null,
        PickleValue::Bool(flag) => Value::Bool(*flag),
        PickleValue::I64(number) => json!(*number),
        PickleValue::Int(number) => {
            if let Ok(parsed) = number.parse::<i64>() {
                json!(parsed)
            } else {
                Value::String(number.clone())
            }
        }
        PickleValue::Global(module, name) => {
            return Err(decode_error(format!("unresolved global {module}.{name}")));
        }
        PickleValue::Instance(_, _, _) => return Err(decode_error("unresolved pickle instance")),
        PickleValue::Item(_) => return Err(decode_error("store Item outside store preflight")),
        PickleValue::UnbuiltItem(_) => return Err(decode_error("unbuilt store Item")),
        PickleValue::F64(number) => json!(*number),
        PickleValue::Bytes(bytes) => Value::String(python_bytes_repr(bytes)),
        PickleValue::String(text) => Value::String(text.clone()),
        PickleValue::Uuid(bits) => Value::String(uuid::Uuid::from_u128(*bits).to_string()),
        PickleValue::List(items) | PickleValue::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(jsonable(item)?);
            }
            Value::Array(out)
        }
        PickleValue::Set(items) | PickleValue::FrozenSet(items) => Value::String(format!(
            "{{{}}}",
            items
                .iter()
                .map(hashable_debug)
                .collect::<Vec<_>>()
                .join(", ")
        )),
        PickleValue::Dict(map) => {
            let mut out = Map::new();
            for (key, item) in map {
                out.insert(hashable_text(key), jsonable(item)?);
            }
            Value::Object(out)
        }
    })
}

fn datetime_iso(value: &PickleValue) -> Option<String> {
    let PickleValue::Tuple(parts) = value else {
        return None;
    };
    let PickleValue::Bytes(payload) = parts.first()? else {
        return None;
    };
    if payload.len() != 10 || !(1..=4).contains(&parts.len()) {
        return None;
    }
    let year = u16::from_be_bytes([payload[0], payload[1]]);
    if !(1..=9999).contains(&year) {
        return None;
    }
    let month = payload[2];
    let day = payload[3];
    let hour = payload[4];
    let minute = payload[5];
    let second = payload[6];
    let micros = u32::from(payload[7]) << 16 | u32::from(payload[8]) << 8 | u32::from(payload[9]);
    if month == 0 || month > 12 || day == 0 || day > 31 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut out = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
    if micros != 0 {
        out.push_str(&format!(".{micros:06}"));
    }
    if parts.len() == 1 {
        return Some(out);
    }
    let offset = timezone_offset(&parts[1])?;
    out.push_str(&offset_text(offset));
    Some(out)
}

fn timezone_offset(value: &PickleValue) -> Option<i64> {
    let PickleValue::Tuple(parts) = value else {
        return None;
    };
    let delta = parts.first()?;
    let PickleValue::Tuple(fields) = delta else {
        return None;
    };
    if fields.len() != 3 {
        return None;
    }
    let days = pickle_i64(&fields[0])?;
    let seconds = pickle_i64(&fields[1])?;
    Some(days * 86_400 + seconds)
}

fn offset_text(seconds: i64) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let abs = seconds.unsigned_abs();
    format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

fn uuid_text(value: &PickleValue) -> Option<String> {
    if let PickleValue::Uuid(bits) = value {
        return Some(uuid::Uuid::from_u128(*bits).to_string());
    }
    let map = pickle_dict(value)?;
    if map.len() != 1 {
        return None;
    }
    let raw = dict_get(map, "int")?;
    let hex = match raw {
        PickleValue::I64(number) if *number >= 0 => format!("{number:032x}"),
        PickleValue::Int(number) => {
            let parsed = number.parse::<u128>().ok()?;
            format!("{parsed:032x}")
        }
        _ => return None,
    };
    if hex.len() != 32 {
        return None;
    }
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

fn iso_field(value: Option<&PickleValue>) -> io::Result<String> {
    match value {
        None | Some(PickleValue::None) => Ok(String::new()),
        Some(value) => match jsonable(value)? {
            Value::String(text) => Ok(text),
            other => Ok(other.to_string()),
        },
    }
}

fn optional_json(value: Option<&PickleValue>) -> io::Result<Option<Value>> {
    match value {
        None | Some(PickleValue::None) => Ok(None),
        Some(value) => Ok(Some(jsonable(value)?)),
    }
}

fn pickle_dict(value: &PickleValue) -> Option<&BTreeMap<HashableValue, PickleValue>> {
    match value {
        PickleValue::Dict(map) => Some(map),
        _ => None,
    }
}

fn dict_get<'a>(
    map: &'a BTreeMap<HashableValue, PickleValue>,
    key: &str,
) -> Option<&'a PickleValue> {
    map.get(&HashableValue::String(key.to_owned()))
}

fn dict_get_value<'a>(
    map: &'a BTreeMap<HashableValue, PickleValue>,
    key: &str,
) -> Option<&'a PickleValue> {
    dict_get(map, key).or_else(|| {
        map.iter()
            .find_map(|(candidate, value)| (hashable_text(candidate) == key).then_some(value))
    })
}

fn blob_key(thread_id: &str, ns: &HashableValue, channel: &str, version: &Value) -> HashableValue {
    HashableValue::Tuple(vec![
        HashableValue::String(thread_id.to_owned()),
        hashable_from_ns(ns),
        HashableValue::String(channel.to_owned()),
        HashableValue::String(json_text(version)),
    ])
}

fn write_key(thread_id: &str, ns: &HashableValue, checkpoint_id: &HashableValue) -> HashableValue {
    HashableValue::Tuple(vec![
        HashableValue::String(thread_id.to_owned()),
        hashable_from_ns(ns),
        match checkpoint_id {
            HashableValue::String(text) => HashableValue::String(text.clone()),
            other => HashableValue::String(hashable_text(other)),
        },
    ])
}

fn hashable_from_ns(ns: &HashableValue) -> HashableValue {
    match ns {
        HashableValue::None => HashableValue::None,
        HashableValue::String(text) => HashableValue::String(text.clone()),
        other => HashableValue::String(hashable_text(other)),
    }
}

fn ns_text(ns: &HashableValue) -> String {
    match ns {
        HashableValue::None => String::new(),
        other => hashable_text(other),
    }
}

fn parent_id(value: &PickleValue) -> Option<String> {
    match value {
        PickleValue::None => None,
        other => Some(pickle_status(other)),
    }
}

fn pickle_status(value: &PickleValue) -> String {
    match value {
        PickleValue::None => String::new(),
        PickleValue::String(text) => text.clone(),
        other => pickle_debug(other),
    }
}

fn pickle_truthy_string(value: &PickleValue) -> Option<String> {
    match value {
        PickleValue::None => None,
        PickleValue::String(text) if text.is_empty() => None,
        PickleValue::String(text) => Some(text.clone()),
        other => Some(pickle_status(other)),
    }
}

fn pickle_i64(value: &PickleValue) -> Option<i64> {
    match value {
        PickleValue::I64(number) => Some(*number),
        PickleValue::Int(number) => number.parse().ok(),
        _ => None,
    }
}

fn hashable_text(value: &HashableValue) -> String {
    match value {
        HashableValue::None => "None".to_owned(),
        HashableValue::Bool(true) => "True".to_owned(),
        HashableValue::Bool(false) => "False".to_owned(),
        HashableValue::I64(number) => number.to_string(),
        HashableValue::Int(number) => number.clone(),
        HashableValue::F64(number) => number.to_string(),
        HashableValue::Bytes(bytes) => python_bytes_repr(bytes),
        HashableValue::String(text) => text.clone(),
        HashableValue::Uuid(bits) => uuid::Uuid::from_u128(*bits).to_string(),
        HashableValue::Tuple(items) => {
            format!(
                "({})",
                items
                    .iter()
                    .map(hashable_text)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        HashableValue::FrozenSet(_) => "frozenset()".to_owned(),
    }
}

fn hashable_debug(value: &HashableValue) -> String {
    hashable_text(value)
}

fn pickle_debug(value: &PickleValue) -> String {
    match jsonable(value) {
        Ok(Value::String(text)) => text,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

fn json_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn python_bytes_repr(bytes: &[u8]) -> String {
    format!("b{bytes:?}")
}

fn decode_error(message: impl Into<String>) -> io::Error {
    io::Error::other(format!("decode failed: {}", message.into()))
}

fn classify(thread: &DecodedThread) -> ThreadDisposition {
    match thread.status.as_str() {
        "busy" => {
            return ThreadDisposition::Unsupported {
                reason: "busy".to_owned(),
            };
        }
        "error" => {
            return ThreadDisposition::Unsupported {
                reason: "error".to_owned(),
            };
        }
        "interrupted" => {
            return ThreadDisposition::Unsupported {
                reason: "interrupted".to_owned(),
            };
        }
        "idle" => {}
        _ => {
            return ThreadDisposition::Unsupported {
                reason: "malformed".to_owned(),
            };
        }
    }
    if thread.pending_leaf_writes {
        return ThreadDisposition::Unsupported {
            reason: "unverified writes on a leaf checkpoint".to_owned(),
        };
    }
    if thread.checkpoints.is_empty() && values_empty(thread.values.as_ref()) {
        return ThreadDisposition::EmptyWritten;
    }
    if thread.checkpoints.is_empty() || !thread.messages_readable {
        return ThreadDisposition::Unsupported {
            reason: "malformed".to_owned(),
        };
    }
    if !thread.values.as_ref().is_some_and(Value::is_object) {
        return ThreadDisposition::Unsupported {
            reason: "malformed values".to_owned(),
        };
    }
    if let Some(reason) = unsupported_key(thread.values.as_ref()) {
        return ThreadDisposition::Unsupported { reason };
    }
    if values_empty(thread.values.as_ref()) && !thread.messages_readable {
        return ThreadDisposition::EmptyWritten;
    }
    ThreadDisposition::MigratedReadable
}

fn values_empty(values: Option<&Value>) -> bool {
    match values {
        None | Some(Value::Null) => true,
        Some(Value::Object(map)) => map.is_empty(),
        _ => false,
    }
}

fn unsupported_key(values: Option<&Value>) -> Option<String> {
    let map = values.and_then(Value::as_object)?;
    let allowed: BTreeSet<&str> = QUANTUM_KEYS.iter().copied().collect();
    for key in map.keys() {
        if allowed.contains(key.as_str()) {
            continue;
        }
        return Some(format!("unsupported key {key}"));
    }
    None
}

fn require_empty_target(target: &TargetDb) -> io::Result<()> {
    require_stopped(&target.uri, "target")?;
    require_public_search_path(&target.uri)?;
    if !public_tables(&target.uri)?.is_empty() {
        return Err(io::Error::other(
            "target database already has tables; migrate only into an empty database",
        ));
    }
    Ok(())
}

fn require_public_search_path(uri: &str) -> io::Result<()> {
    let sql = "SELECT (current_schemas(false) = ARRAY['public']::name[] AND replace(current_setting('search_path'), ' ', '') IN ('\"$user\",public', 'public'))::text";
    if pg_rows(uri, sql)? == ["true"] {
        Ok(())
    } else {
        Err(io::Error::other(
            "target database search_path must resolve only to public before migration",
        ))
    }
}

fn write_target(target: &TargetDb, decoded: &DecodedStore) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(write_target_async(target, decoded))
}

async fn write_target_async(target: &TargetDb, decoded: &DecodedStore) -> io::Result<()> {
    let meta = PgMeta::connect(&target.uri, 2)
        .await
        .map_err(io::Error::other)?;
    let pg = PgSaver::connect(&target.uri, 1)
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    pg.setup()
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    let saver = Saver::new(pg);
    let store = PostgresStore::connect(&target.uri, 1, None, Default::default(), None)
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    store
        .setup(None)
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    meta.enable_assistant_mutation_journal()
        .await
        .map_err(io::Error::other)?;
    meta.enable_cron_auth().await.map_err(io::Error::other)?;
    store
        .enable_mutation_journal()
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    write_items(&target.uri, &decoded.items).await?;
    write_assistants(&target.uri, &decoded.assistants).await?;

    for thread in &decoded.threads {
        match classify(thread) {
            ThreadDisposition::Unsupported { .. } => {}
            ThreadDisposition::EmptyWritten => {
                meta.thread_put(quantum_thread(thread, true))
                    .await
                    .map_err(|error| io::Error::other(error.to_string()))?;
            }
            ThreadDisposition::MigratedReadable => {
                write_checkpoints(&saver, &target.uri, thread).await?;
                write_historical_writes(&target.uri, thread).await?;
                if let Some(bridge) = bridge_plan(thread)? {
                    let config =
                        CheckpointConfig::new(&thread.thread_id, "", Some(&bridge.parent_id));
                    let expected_id = bridge.checkpoint.id.clone();
                    let stored = saver
                        .put_checkpoint(
                            &config,
                            bridge.checkpoint,
                            &bridge.metadata,
                            &bridge.new_versions,
                        )
                        .await
                        .map_err(io::Error::other)?;
                    if stored.checkpoint_id.as_deref() != Some(expected_id.as_str()) {
                        return Err(io::Error::other(
                            "stored migration bridge checkpoint id differs from plan",
                        ));
                    }
                }
                meta.thread_put(quantum_thread(thread, false))
                    .await
                    .map_err(|error| io::Error::other(error.to_string()))?;
            }
        }
    }
    for run in &decoded.runs {
        meta.run_put(run.clone()).await.map_err(io::Error::other)?;
    }
    write_crons(&target.uri, &decoded.crons).await?;
    Ok(())
}

async fn write_crons(uri: &str, crons: &[Cron]) -> io::Result<()> {
    if crons.is_empty() {
        return Ok(());
    }
    let (mut client, connection) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let transaction = client.transaction().await.map_err(io::Error::other)?;
    transaction
        .batch_execute(
            "CREATE TABLE public.decepticon_python_migration_cron_baseline \
         (cron_id text PRIMARY KEY, source_record jsonb NOT NULL)",
        )
        .await
        .map_err(io::Error::other)?;
    for cron in crons {
        let record = cron.to_json();
        transaction.execute(
            "INSERT INTO lgs_cron (cron_id, data, assistant_id, thread_id) VALUES ($1, $2, $3, NULL)",
            &[&cron.cron_id, &record, &cron.assistant_id],
        ).await.map_err(io::Error::other)?;
        transaction.execute(
            "INSERT INTO public.decepticon_python_migration_cron_baseline (cron_id, source_record) VALUES ($1, $2)",
            &[&cron.cron_id, &record],
        ).await.map_err(io::Error::other)?;
    }
    transaction.commit().await.map_err(io::Error::other)
}

async fn verify_crons(
    client: &tokio_postgres::Client,
    crons: &[Cron],
    initial: bool,
) -> io::Result<()> {
    if crons.is_empty() {
        if initial {
            let row = client
                .query_one("SELECT count(*) FROM lgs_cron", &[])
                .await
                .map_err(io::Error::other)?;
            if row.get::<_, i64>(0) != 0 {
                return Err(io::Error::other("target has extra crons"));
            }
        }
        return Ok(());
    }
    let baseline = client.query(
        "SELECT cron_id, source_record FROM public.decepticon_python_migration_cron_baseline ORDER BY cron_id",
        &[],
    ).await.map_err(|_| io::Error::other("migrated cron baseline is missing or unreadable"))?;
    if baseline.len() != crons.len() {
        return Err(io::Error::other(
            "migrated cron baseline count differs from SOURCE",
        ));
    }
    let expected = crons
        .iter()
        .map(|cron| (cron.cron_id.as_str(), cron.to_json()))
        .collect::<BTreeMap<_, _>>();
    for row in baseline {
        let id: String = row.get(0);
        let stored: Value = row.get(1);
        if expected.get(id.as_str()) != Some(&stored) {
            return Err(io::Error::other(
                "migrated cron baseline differs from SOURCE",
            ));
        }
    }
    if initial {
        let rows = client
            .query(
                "SELECT cron_id, COALESCE(doc::jsonb, data) FROM lgs_cron",
                &[],
            )
            .await
            .map_err(io::Error::other)?;
        if rows.len() != crons.len() {
            return Err(io::Error::other("migrated cron count differs from SOURCE"));
        }
        for row in rows {
            let id: String = row.get(0);
            let stored: Value = row.get(1);
            let parsed: Cron = serde_json::from_value(stored.clone())
                .map_err(|_| io::Error::other("migrated cron is malformed"))?;
            if parsed.to_json() != stored || expected.get(id.as_str()) != Some(&stored) {
                return Err(io::Error::other("migrated cron differs from SOURCE"));
            }
        }
    }
    Ok(())
}

async fn write_items(uri: &str, items: &[DecodedItem]) -> io::Result<()> {
    let (mut client, connection) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let transaction = client.transaction().await.map_err(io::Error::other)?;
    transaction
        .batch_execute("SET LOCAL quantum.store_mutation_cause = 'migration_import'")
        .await
        .map_err(io::Error::other)?;
    for item in items {
        let prefix = item.namespace.join(".");
        transaction.execute(
            "INSERT INTO store (prefix, key, value, created_at, updated_at, expires_at, ttl_minutes) VALUES ($1, $2, $3, $4::text::timestamptz, $5::text::timestamptz, NULL, NULL)",
            &[&prefix, &item.key, &Value::Object(item.value.clone()), &item.created_at, &item.updated_at],
        ).await.map_err(io::Error::other)?;
    }
    transaction.commit().await.map_err(io::Error::other)
}

fn seal_store_journal(target: &TargetDb, source_digest: &str) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let store = PostgresStore::connect(&target.uri, 1, None, Default::default(), None)
            .await
            .map_err(io::Error::other)?;
        store
            .seal_mutation_journal_authenticated(source_digest)
            .await
            .map_err(io::Error::other)
    })
}

fn verify_store_journal(target: &TargetDb, source_digest: &str) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let store = PostgresStore::connect(&target.uri, 1, None, Default::default(), None)
            .await
            .map_err(io::Error::other)?;
        store
            .verify_mutation_journal_authenticated(source_digest)
            .await
            .map_err(io::Error::other)
    })
}

async fn verify_live_items(
    client: &tokio_postgres::Client,
    uri: &str,
    items: &[DecodedItem],
) -> io::Result<()> {
    let row = client
        .query_one("SELECT count(*) FROM store", &[])
        .await
        .map_err(io::Error::other)?;
    let count: i64 = row.get(0);
    if count != items.len() as i64 {
        return Err(io::Error::other(
            "migrated target store has missing or extra Items",
        ));
    }
    let store = Store::new(
        PostgresStore::connect(uri, 1, None, Default::default(), None)
            .await
            .map_err(io::Error::other)?,
    );
    for item in items {
        let prefix = item.namespace.join(".");
        let row = client.query_opt(
            "SELECT value, created_at = $3::text::timestamptz, updated_at = $4::text::timestamptz, expires_at IS NULL, ttl_minutes IS NULL FROM store WHERE prefix=$1 AND key=$2",
            &[&prefix, &item.key, &item.created_at, &item.updated_at],
        ).await.map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("migrated target store Item is missing"))?;
        let value: Value = row.get(0);
        if value != Value::Object(item.value.clone()) || !(1..=4).all(|idx| row.get::<_, bool>(idx))
        {
            return Err(io::Error::other(
                "migrated target store Item differs from SOURCE",
            ));
        }
        let api = store
            .get(&item.namespace, &item.key)
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("Quantum store API cannot read migrated Item"))?;
        if api.namespace != item.namespace
            || api.key != item.key
            || api.value != item.value
            || api.created_at != item.created_at
            || api.updated_at != item.updated_at
        {
            return Err(io::Error::other(
                "Quantum store API Item differs from SOURCE",
            ));
        }
    }
    Ok(())
}

async fn verify_imported_items(
    client: &tokio_postgres::Client,
    items: &[DecodedItem],
) -> io::Result<()> {
    let present: Option<String> = client
        .query_one(
            "SELECT to_regclass('public.decepticon_python_migration_store_item')::text",
            &[],
        )
        .await
        .map_err(io::Error::other)?
        .get(0);
    if present.is_none() {
        // Previous helper revisions only accepted an empty v2 store.
        return if items.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other("imported Item baseline is missing"))
        };
    }
    let row = client
        .query_one(
            "SELECT count(*) FROM public.decepticon_python_migration_store_item",
            &[],
        )
        .await
        .map_err(io::Error::other)?;
    let count: i64 = row.get(0);
    if count != items.len() as i64 {
        return Err(io::Error::other(
            "imported Item baseline has missing or extra rows",
        ));
    }
    for item in items {
        let prefix = item.namespace.join(".");
        let row = client.query_opt(
            "SELECT value, created_at = $3::text::timestamptz, updated_at = $4::text::timestamptz FROM public.decepticon_python_migration_store_item WHERE prefix=$1 AND key=$2",
            &[&prefix, &item.key, &item.created_at, &item.updated_at],
        ).await.map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("imported Item baseline row is missing"))?;
        let value: Value = row.get(0);
        if value != Value::Object(item.value.clone()) || !(1..=2).all(|idx| row.get::<_, bool>(idx))
        {
            return Err(io::Error::other(
                "imported Item baseline differs from SOURCE",
            ));
        }
    }
    Ok(())
}

async fn write_assistants(uri: &str, assistants: &[DecodedAssistant]) -> io::Result<()> {
    let (mut client, connection) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let transaction = client.transaction().await.map_err(io::Error::other)?;
    transaction
        .query_one(
            "SELECT set_config('quantum.assistant_mutation_cause', 'migration_import', true)",
            &[],
        )
        .await
        .map_err(io::Error::other)?;
    for assistant in assistants {
        transaction
            .execute(
                "INSERT INTO lgs_assistant (assistant_id, data) VALUES ($1, $2)",
                &[&assistant.id, &assistant.record],
            )
            .await
            .map_err(io::Error::other)?;
        for version in &assistant.versions {
            transaction.execute(
                "INSERT INTO lgs_assistant_version (assistant_id, version, ordinal, data) VALUES ($1, $2, $3, $4)",
                &[&assistant.id, &version.version, &version.source_ordinal, &version.record],
            ).await.map_err(io::Error::other)?;
        }
    }
    transaction.commit().await.map_err(io::Error::other)
}

async fn verify_assistants(
    client: &tokio_postgres::Client,
    assistants: &[DecodedAssistant],
    initial: bool,
) -> io::Result<()> {
    for assistant in assistants {
        let row = client
            .query_opt(
                "SELECT COALESCE(doc::jsonb, data) FROM lgs_assistant WHERE assistant_id=$1",
                &[&assistant.id],
            )
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("migrated assistant is missing"))?;
        let stored: Value = row.get(0);
        let current: Assistant = serde_json::from_value(stored.clone())
            .map_err(|_| io::Error::other("migrated assistant is malformed"))?;
        let source_graph = assistant.record["graph_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("SOURCE assistant has no graph ID"))?;
        if serde_json::to_value(&current).map_err(io::Error::other)? != stored
            || current.assistant_id != assistant.id
            || current.graph_id != source_graph
            || stored.get("created_at") != assistant.record.get("created_at")
        {
            return Err(io::Error::other("migrated assistant differs from SOURCE"));
        }
        if initial && stored != assistant.record {
            return Err(io::Error::other("migrated assistant differs from SOURCE"));
        }
        let rows = client.query(
            "SELECT version, ordinal, COALESCE(doc::jsonb, data) FROM lgs_assistant_version WHERE assistant_id=$1 ORDER BY version DESC, ordinal ASC",
            &[&assistant.id],
        ).await.map_err(io::Error::other)?;
        if rows.len() < assistant.versions.len()
            || (initial && rows.len() != assistant.versions.len())
        {
            return Err(io::Error::other(
                "migrated assistant version set differs from SOURCE",
            ));
        }
        let expected = assistant
            .versions
            .iter()
            .map(|row| ((row.version, row.source_ordinal), &row.record))
            .collect::<BTreeMap<_, _>>();
        let mut matched = BTreeSet::new();
        let mut versions = Vec::new();
        for row in &rows {
            let version: i32 = row.get(0);
            let ordinal: i64 = row.get(1);
            let record: Value = row.get(2);
            let parsed: AssistantVersion = serde_json::from_value(record.clone())
                .map_err(|_| io::Error::other("migrated assistant version is malformed"))?;
            if parsed.version != i64::from(version)
                || parsed.graph_id != source_graph
                || quantum_agent_api::crons::parse_iso(&parsed.created_at).is_none()
                || serde_json::to_value(&parsed).map_err(io::Error::other)? != record
            {
                return Err(io::Error::other(
                    "migrated assistant version differs from SOURCE",
                ));
            }
            if let Some(source) = expected.get(&(version, ordinal)) {
                if **source != record {
                    return Err(io::Error::other(
                        "migrated assistant version differs from SOURCE",
                    ));
                }
                matched.insert((version, ordinal));
            } else if initial
                || !preserves_source_version_order(&assistant.versions, version, ordinal)
            {
                return Err(io::Error::other(
                    "migrated assistant version order differs from SOURCE",
                ));
            }
            versions.push(parsed);
        }
        if matched.len() != expected.len() {
            return Err(io::Error::other(
                "migrated assistant version set differs from SOURCE",
            ));
        }
        if !initial && rows.len() > assistant.versions.len() && stored == assistant.record {
            return Err(io::Error::other(
                "migrated assistant has unselected later versions",
            ));
        }
        if !initial && stored != assistant.record {
            let changed = quantum_agent_api::crons::parse_iso(&current.updated_at)
                .zip(
                    assistant
                        .record
                        .get("updated_at")
                        .and_then(Value::as_str)
                        .and_then(quantum_agent_api::crons::parse_iso),
                )
                .is_some_and(|(current, source)| current > source);
            let selected = versions
                .iter()
                .find(|version| version.version == current.version);
            if !changed
                || !selected.is_some_and(|version| {
                    version.graph_id == current.graph_id
                        && version.config == current.config
                        && version.metadata == current.metadata
                        && version.name == current.name
                        && version.description == current.description
                })
                || !versions
                    .iter()
                    .any(|version| version.context == current.context)
            {
                return Err(io::Error::other(
                    "migrated assistant current version is not backed by history",
                ));
            }
        }
    }
    Ok(())
}

async fn write_historical_writes(uri: &str, thread: &DecodedThread) -> io::Result<()> {
    let (client, connection) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    for checkpoint in &thread.checkpoints {
        for write in &checkpoint.writes {
            let data = base64::engine::general_purpose::STANDARD
                .decode(&write.data_b64)
                .map_err(io::Error::other)?;
            client
                .execute(
                    "INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                    &[&thread.thread_id, &checkpoint.ns, &checkpoint.checkpoint_id, &write.task_id, &write.task_path, &write.idx, &write.channel, &write.kind, &data],
                )
                .await
                .map_err(io::Error::other)?;
        }
    }
    Ok(())
}

fn bridge_checkpoint_id(thread_id: &str, parent_id: &str) -> io::Result<String> {
    let parent = uuid::Uuid::parse_str(parent_id)
        .map_err(|_| io::Error::other("source root checkpoint is not UUIDv6"))?
        .as_u128();
    if ((parent >> 76) & 0xf) != 6 || ((parent >> 62) & 0x3) != 2 {
        return Err(io::Error::other("source root checkpoint is not UUIDv6"));
    }
    let timestamp = (((parent >> 80) & 0xffff_ffff_ffff) << 12) | ((parent >> 64) & 0xfff);
    let next = timestamp
        .checked_add(1)
        .filter(|next| *next < (1u128 << 60))
        .ok_or_else(|| io::Error::other("source root checkpoint timestamp is exhausted"))?;
    let digest = Sha256::digest(format!(
        "decepticon-migration-bridge\0{thread_id}\0{parent_id}"
    ));
    let node = digest[..6]
        .iter()
        .fold(0u128, |value, byte| (value << 8) | u128::from(*byte));
    let bits = ((next >> 12) << 80) | (6u128 << 76) | ((next & 0xfff) << 64) | (2u128 << 62) | node;
    Ok(uuid::Uuid::from_u128(bits).to_string())
}

fn bridge_plan(thread: &DecodedThread) -> io::Result<Option<BridgePlan>> {
    let Some(source_values) = thread.values.as_ref().and_then(Value::as_object) else {
        return Ok(None);
    };
    if source_values.is_empty() {
        return Ok(None);
    }
    let latest = thread
        .checkpoints
        .iter()
        .filter(|item| item.ns.is_empty())
        .max_by(|a, b| a.checkpoint_id.cmp(&b.checkpoint_id))
        .ok_or_else(|| io::Error::other("readable thread has no root checkpoint"))?;
    let mut checkpoint = checkpoint_from(latest)?;
    for (key, typed) in &checkpoint.channel_values {
        if !key.starts_with("branch:")
            && !key.starts_with("__")
            && !typed.is_empty_marker()
            && !source_values.contains_key(key)
        {
            return Err(io::Error::other(format!(
                "SOURCE thread omits latest root checkpoint channel {key}"
            )));
        }
    }
    let mut new_versions = IndexMap::new();
    for (key, value) in source_values {
        if let Some(typed) = checkpoint.channel_values.get(key)
            && !typed.is_empty_marker()
        {
            if normalized_channel_value(key, typed) != *value {
                return Err(io::Error::other(format!(
                    "SOURCE thread {key} differs from its latest root checkpoint"
                )));
            }
            continue;
        }
        if thread.metadata.get("graph_id").and_then(Value::as_str) != Some("decepticon")
            || !DECEPTICON_BRIDGE_CHANNELS.contains(&key.as_str())
        {
            return Err(io::Error::other(format!(
                "SOURCE-only {key} has no proven Quantum checkpoint channel"
            )));
        }
        let old = checkpoint
            .channel_versions
            .get(key)
            .map(version_of)
            .unwrap_or(0);
        let n = version_n(old)
            .checked_add(1)
            .ok_or_else(|| io::Error::other("checkpoint channel version exhausted"))?;
        let digest = Sha256::digest(format!(
            "decepticon-migration-channel\0{}\0{}\0{key}",
            thread.thread_id, latest.checkpoint_id
        ));
        let fraction = u64::from_be_bytes(digest[..8].try_into().map_err(io::Error::other)?)
            % 10_000_000_000_000_000;
        let version = Value::String(version_str(((u128::from(n)) << 64) | u128::from(fraction)));
        checkpoint
            .channel_versions
            .insert(key.clone(), version.clone());
        checkpoint
            .channel_values
            .insert(key.clone(), Typed::channel(key, &CVal::json(value.clone())));
        new_versions.insert(key.clone(), version);
    }
    if new_versions.is_empty() {
        return Ok(None);
    }
    let parent_id = latest.checkpoint_id.clone();
    checkpoint.id = bridge_checkpoint_id(&thread.thread_id, &parent_id)?;
    // The bridge is a new synthetic checkpoint, not another execution of the
    // source node. Quantum's pinned saver strips `writes` from newly saved
    // checkpoint metadata; do so in the plan as well. The original historical
    // metadata, including `writes`, is preserved separately below.
    let mut metadata = serializable_checkpoint_metadata(&latest.metadata)?;
    metadata
        .as_object_mut()
        .ok_or_else(|| io::Error::other("source checkpoint metadata is not an object"))?
        .insert("decepticon_migration_bridge".into(), Value::Bool(true));
    Ok(Some(BridgePlan {
        parent_id,
        checkpoint,
        metadata,
        new_versions,
    }))
}

fn serializable_checkpoint_metadata(metadata: &Value) -> io::Result<Value> {
    let mut value = metadata.clone();
    value
        .as_object_mut()
        .ok_or_else(|| io::Error::other("checkpoint metadata is not an object"))?
        .remove("writes");
    Ok(value)
}

async fn write_checkpoints(saver: &Saver, uri: &str, thread: &DecodedThread) -> io::Result<()> {
    let (client, connection) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut checkpoints = thread.checkpoints.iter().collect::<Vec<_>>();
    checkpoints.sort_by(|a, b| a.checkpoint_id.cmp(&b.checkpoint_id));
    for item in checkpoints {
        let checkpoint = checkpoint_from(item)?;
        let mut new_versions = IndexMap::new();
        if let Some(versions) = item
            .checkpoint
            .get("channel_versions")
            .and_then(Value::as_object)
        {
            for (channel, version) in versions {
                new_versions.insert(channel.clone(), version.clone());
            }
        }
        let config = CheckpointConfig::new(
            &thread.thread_id,
            &item.ns,
            item.parent_checkpoint_id.as_deref(),
        );
        let stored = saver
            .put_checkpoint(&config, checkpoint, &item.metadata, &new_versions)
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        if stored.checkpoint_id.as_deref() != Some(item.checkpoint_id.as_str()) {
            return Err(io::Error::other(
                "stored checkpoint id does not match the original id",
            ));
        }
        let loaded = saver
            .get_tuple(&CheckpointConfig::new(
                &thread.thread_id,
                &item.ns,
                Some(&item.checkpoint_id),
            ))
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        let loaded_id = loaded
            .as_ref()
            .map(|tuple| tuple.checkpoint.id.as_str())
            .unwrap_or("");
        if loaded_id != item.checkpoint_id {
            return Err(io::Error::other(
                "stored checkpoint id does not match the original id",
            ));
        }
        if loaded.as_ref().map(|tuple| &tuple.metadata)
            != Some(&serializable_checkpoint_metadata(&item.metadata)?)
        {
            return Err(io::Error::other(
                "stored checkpoint metadata differs from the pinned saver contract",
            ));
        }
        if loaded
            .as_ref()
            .is_some_and(|tuple| tuple.metadata != item.metadata)
        {
            // The pinned Quantum saver omits the source node's `writes` from
            // metadata. Historical rows need the exact old metadata for
            // state-history readback, so restore it after the framework has
            // written the checkpoint and its channel blobs.
            let changed = client
                .execute(
                    "UPDATE public.checkpoints SET metadata=$1 WHERE thread_id=$2 AND checkpoint_ns=$3 AND checkpoint_id=$4",
                    &[&item.metadata, &thread.thread_id, &item.ns, &item.checkpoint_id],
                )
                .await
                .map_err(io::Error::other)?;
            if changed != 1 {
                return Err(io::Error::other(
                    "historical checkpoint metadata was not preserved",
                ));
            }
            let reloaded = saver
                .get_tuple(&CheckpointConfig::new(
                    &thread.thread_id,
                    &item.ns,
                    Some(&item.checkpoint_id),
                ))
                .await
                .map_err(io::Error::other)?;
            if reloaded.as_ref().map(|tuple| &tuple.metadata) != Some(&item.metadata) {
                return Err(io::Error::other(
                    "historical checkpoint metadata readback differs from SOURCE",
                ));
            }
        }
    }
    Ok(())
}

fn checkpoint_from(item: &DecodedCheckpoint) -> io::Result<Checkpoint> {
    let body = item
        .checkpoint
        .as_object()
        .ok_or_else(|| io::Error::other("decoded checkpoint is not an object"))?;
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other("decoded checkpoint has no id"))?;
    if id != item.checkpoint_id {
        return Err(io::Error::other(
            "decoded checkpoint id does not match storage",
        ));
    }
    let mut channel_values = IndexMap::new();
    let versions = body
        .get("channel_versions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (channel, version) in &versions {
        let version = version
            .as_str()
            .ok_or_else(|| io::Error::other("channel version is not a string"))?;
        let blob = item
            .blobs
            .get(channel)
            .ok_or_else(|| io::Error::other(format!("missing blob for channel {channel}")))?;
        if blob.version != version {
            return Err(io::Error::other(format!(
                "blob version does not match channel {channel}"
            )));
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(&blob.data_b64)
            .map_err(|error| io::Error::other(format!("blob decode failed: {error}")))?;
        channel_values.insert(channel.clone(), Typed::new(blob.kind.clone(), data));
    }
    let mut channel_versions = IndexMap::new();
    for (channel, version) in versions {
        channel_versions.insert(channel, version);
    }
    let mut versions_seen = IndexMap::new();
    if let Some(seen) = body.get("versions_seen").and_then(Value::as_object) {
        for (node, channels) in seen {
            let mut inner = IndexMap::new();
            if let Some(map) = channels.as_object() {
                for (channel, version) in map {
                    inner.insert(channel.clone(), version.clone());
                }
            }
            versions_seen.insert(node.clone(), inner);
        }
    }
    let updated_channels = body.get("updated_channels").and_then(|value| {
        value.as_array().map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
    });
    let mut extra = Map::new();
    for (key, value) in body {
        if matches!(
            key.as_str(),
            "v" | "id"
                | "ts"
                | "channel_values"
                | "channel_versions"
                | "versions_seen"
                | "updated_channels"
        ) {
            continue;
        }
        extra.insert(key.clone(), value.clone());
    }
    Ok(Checkpoint {
        v: body.get("v").and_then(Value::as_i64).unwrap_or(4),
        id: id.to_owned(),
        ts: body
            .get("ts")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        channel_values,
        channel_versions,
        versions_seen,
        updated_channels,
        extra,
    })
}

fn quantum_thread(thread: &DecodedThread, empty: bool) -> Thread {
    Thread {
        thread_id: thread.thread_id.clone(),
        created_at: thread.created_at.clone(),
        updated_at: thread.updated_at.clone(),
        state_updated_at: thread.state_updated_at.clone(),
        metadata: thread.metadata.clone(),
        status: ThreadStatus::Idle,
        config: thread.config.clone(),
        values: if empty { None } else { thread.values.clone() },
        interrupts: thread.interrupts.clone(),
        error: thread.error.clone(),
        has_run_fields: thread.error.is_some() || thread.interrupts.is_some(),
        ttl: None,
        has_next: Some(false),
    }
}

fn pg_rows(uri: &str, sql: &str) -> io::Result<Vec<String>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
            .query(sql, &[])
            .await
            .map_err(io::Error::other)?
            .iter()
            .map(|row| row.try_get::<_, String>(0).map_err(io::Error::other))
            .collect()
    })
}

fn require_stopped(uri: &str, role: &str) -> io::Result<()> {
    let sql = "SELECT count(*)::text FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'";
    if pg_rows(uri, sql)? == ["0"] {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{role} database has another session; stop writers first"
        )))
    }
}

fn public_tables(uri: &str) -> io::Result<Vec<String>> {
    pg_rows(
        uri,
        "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename",
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn file_digest(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes += count as u64;
    }
    Ok((hex(&hasher.finalize()), bytes))
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::public_tables;
    use super::{
        DecodedAssistant, DecodedAssistantVersion, HashableValue, OPS, PickleValue, SourceFile,
        V2_2_2_DEFAULT_GRAPH_IDS, assistant_baseline, assistant_baseline_matches,
        assistant_version_catalog, bridge_checkpoint_id, catalog_row, collect_non_json_shapes,
        decode_assistants, decode_run_retry_counts, decode_runs, decode_store_items, hex, jsonable,
        pickle_int, preserves_source_version_order, read_intent, read_receipt,
        require_empty_target, require_jsonb_assistant, source_manifest_sha256, unpickle,
        v2_2_2_default_assistant_id, verify_intent, write_intent, write_receipt,
    };
    #[cfg(unix)]
    use super::{WorkDir, copy_store};
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn non_json_shape_inventory_hides_private_keys_and_values() {
        let value = PickleValue::Dict(BTreeMap::from([(
            HashableValue::String("config".into()),
            PickleValue::Dict(BTreeMap::from([(
                HashableValue::String("secret-user-key".into()),
                PickleValue::Tuple(vec![PickleValue::Bytes(b"secret-value".to_vec())]),
            )])),
        )]));
        let mut shapes = BTreeSet::new();
        collect_non_json_shapes(&value, "kwargs", &mut shapes);
        assert_eq!(
            shapes,
            BTreeSet::from([
                "kwargs.config.<key>: tuple".to_owned(),
                "kwargs.config.<key>[]: bytes".to_owned(),
            ])
        );
    }

    #[test]
    fn non_json_shape_inventory_names_only_public_dependency_globals() {
        let value = PickleValue::Dict(BTreeMap::from([
            (
                HashableValue::String("langgraph_auth_user".into()),
                PickleValue::Global("langgraph_api.auth".into(), "KnownUser".into()),
            ),
            (
                HashableValue::String("private-key".into()),
                PickleValue::Global("private_module".into(), "PrivateValue".into()),
            ),
        ]));
        let mut shapes = BTreeSet::new();
        collect_non_json_shapes(&value, "kwargs.config.configurable", &mut shapes);
        assert_eq!(
            shapes,
            BTreeSet::from([
                "kwargs.config.configurable.langgraph_auth_user: global langgraph_api.auth.KnownUser".to_owned(),
                "kwargs.config.configurable.<key>: global".to_owned(),
            ])
        );
    }

    #[test]
    fn pickle_global_class_and_newobj_instance_are_distinct() {
        let class = unpickle(b"\x80\x02cstarlette.authentication\nUnauthenticatedUser\n.").unwrap();
        let instance =
            unpickle(b"\x80\x02cstarlette.authentication\nUnauthenticatedUser\n)\x81.").unwrap();
        assert!(matches!(class, PickleValue::Global(_, _)));
        assert!(matches!(instance, PickleValue::Instance(_, _, _)));
        assert_ne!(class, instance);
    }

    #[test]
    fn newobj_build_updates_memoized_instance() {
        let first = unpickle(b"\x80\x02cfoo\nBar\n)\x81q\x00}bh\x00\x86.").unwrap();
        assert_eq!(
            first,
            PickleValue::Tuple(vec![
                PickleValue::Dict(BTreeMap::new()),
                PickleValue::Dict(BTreeMap::new()),
            ])
        );
    }

    #[test]
    fn newobj_build_does_not_replace_another_instance_of_the_same_class() {
        let value =
            unpickle(b"\x80\x02cfoo\nBar\n)\x81q\x00cfoo\nBar\n)\x81q\x01}bh\x00\x87.").unwrap();
        let PickleValue::Tuple(items) = value else {
            panic!("expected tuple");
        };
        assert_eq!(items.len(), 3);
        assert!(matches!(items[0], PickleValue::Instance(_, _, _)));
        assert!(matches!(items[1], PickleValue::Dict(_)));
        assert_eq!(items[0], items[2]);
    }

    fn run_fixture(status: &str) -> (PickleValue, uuid::Uuid, uuid::Uuid) {
        let run_id = uuid::Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
        let thread_id = uuid::Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
        let assistant_id =
            uuid::Uuid::parse_str(&v2_2_2_default_assistant_id("decepticon")).unwrap();
        let field = |name: &str| HashableValue::String(name.to_owned());
        let row = BTreeMap::from([
            (field("run_id"), PickleValue::Uuid(run_id.as_u128())),
            (field("thread_id"), PickleValue::Uuid(thread_id.as_u128())),
            (
                field("assistant_id"),
                PickleValue::Uuid(assistant_id.as_u128()),
            ),
            (
                field("created_at"),
                PickleValue::String("2026-12-29T00:00:00+00:00".into()),
            ),
            (
                field("updated_at"),
                PickleValue::String("2026-12-29T00:00:01+00:00".into()),
            ),
            (field("status"), PickleValue::String(status.into())),
            (field("metadata"), PickleValue::Dict(BTreeMap::new())),
            (
                field("kwargs"),
                PickleValue::Dict(BTreeMap::from([(
                    field("input"),
                    PickleValue::String("synthetic-input".into()),
                )])),
            ),
            (
                field("multitask_strategy"),
                PickleValue::String("reject".into()),
            ),
        ]);
        (PickleValue::Dict(row), run_id, thread_id)
    }

    #[test]
    fn terminal_run_preserves_claim_count_and_readback_fields() {
        let (row, run_id, thread_id) = run_fixture("success");
        let counters = PickleValue::Dict(BTreeMap::from([(
            HashableValue::Uuid(run_id.as_u128()),
            PickleValue::I64(2),
        )]));
        let counts = decode_run_retry_counts(&counters).unwrap();
        let ops = BTreeMap::from([(
            HashableValue::String("runs".into()),
            PickleValue::List(vec![row]),
        )]);
        let runs =
            decode_runs(&ops, &BTreeSet::from([thread_id.to_string()]), &[], &counts).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, run_id.to_string());
        assert_eq!(runs[0].status.as_str(), "success");
        assert_eq!(runs[0].attempt, 2);
        assert_eq!(runs[0].drains, 0);
        assert!(!runs[0].resume);
        assert_eq!(runs[0].kwargs["input"], "synthetic-input");
    }

    #[test]
    fn completed_run_drops_only_the_pinned_langgraph_node_counter_hook() {
        let field = |name: &str| HashableValue::String(name.to_owned());
        let hook = PickleValue::Global("langgraph_api.metadata".into(), "incr_nodes".into());
        let (mut row, run_id, thread_id) = run_fixture("success");
        let PickleValue::Dict(ref mut row_map) = row else {
            unreachable!()
        };
        row_map.insert(
            field("kwargs"),
            PickleValue::Dict(BTreeMap::from([
                (
                    field("input"),
                    PickleValue::String("synthetic-input".into()),
                ),
                (
                    field("config"),
                    PickleValue::Dict(BTreeMap::from([(
                        field("configurable"),
                        PickleValue::Dict(BTreeMap::from([
                            (field("__pregel_node_finished"), hook.clone()),
                            (
                                field("thread_id"),
                                PickleValue::String(thread_id.to_string()),
                            ),
                        ])),
                    )])),
                ),
            ])),
        );
        let decode = |row| {
            let ops = BTreeMap::from([(field("runs"), PickleValue::List(vec![row]))]);
            decode_runs(
                &ops,
                &BTreeSet::from([thread_id.to_string()]),
                &[],
                &BTreeMap::from([(run_id, 1)]),
            )
        };
        let runs = decode(row.clone()).unwrap();
        assert!(
            runs[0].kwargs["config"]["configurable"]
                .get("__pregel_node_finished")
                .is_none()
        );
        assert_eq!(
            runs[0].kwargs["config"]["configurable"]["thread_id"],
            thread_id.to_string()
        );

        let with_configurable = |key: &str, value: PickleValue| {
            let mut altered = row.clone();
            let PickleValue::Dict(ref mut row_map) = altered else {
                unreachable!()
            };
            let PickleValue::Dict(kwargs) = row_map.get_mut(&field("kwargs")).unwrap() else {
                unreachable!()
            };
            let PickleValue::Dict(config) = kwargs.get_mut(&field("config")).unwrap() else {
                unreachable!()
            };
            let PickleValue::Dict(configurable) = config.get_mut(&field("configurable")).unwrap()
            else {
                unreachable!()
            };
            configurable.insert(field(key), value);
            altered
        };
        assert!(
            decode(with_configurable(
                "__pregel_node_finished",
                PickleValue::Global("untrusted.module".into(), "incr_nodes".into()),
            ))
            .is_err()
        );
        assert!(decode(with_configurable("other", hook.clone())).is_err());
        assert!(
            decode(with_configurable(
                "__pregel_node_finished",
                PickleValue::Instance("langgraph_api.metadata".into(), "incr_nodes".into(), 1),
            ))
            .is_err()
        );
    }

    #[test]
    fn active_run_and_orphan_counter_refuse_before_target_writes() {
        let (pending, run_id, thread_id) = run_fixture("pending");
        let ops = BTreeMap::from([(
            HashableValue::String("runs".into()),
            PickleValue::List(vec![pending]),
        )]);
        let threads = BTreeSet::from([thread_id.to_string()]);
        let counts = BTreeMap::from([(run_id, 1)]);
        assert!(decode_runs(&ops, &threads, &[], &counts).is_err());

        let (finished, _, _) = run_fixture("success");
        let ops = BTreeMap::from([(
            HashableValue::String("runs".into()),
            PickleValue::List(vec![finished]),
        )]);
        assert!(decode_runs(&ops, &threads, &[], &BTreeMap::new()).is_err());
        let orphan = uuid::Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
        let counts = BTreeMap::from([(run_id, 1), (orphan, 1)]);
        assert!(decode_runs(&ops, &threads, &[], &counts).is_err());
    }

    #[test]
    fn receipt_baseline_keeps_only_keys_ordinals_and_digests() {
        let secret = "synthetic-secret-must-not-survive-in-receipt";
        let mut assistant = DecodedAssistant {
            id: "b4beb031-4e87-5408-99e1-66c7ab19cfeb".to_owned(),
            record: serde_json::json!({"config": {"api_key": secret}, "version": 1}),
            versions: vec![DecodedAssistantVersion {
                version: 1,
                source_ordinal: 32,
                record: serde_json::json!({"config": {"api_key": secret}, "version": 1}),
            }],
        };
        let first = assistant_baseline(std::slice::from_ref(&assistant)).unwrap();
        let old_full_baseline = serde_json::to_value(std::slice::from_ref(&assistant)).unwrap();
        assert!(assistant_baseline_matches(&first, std::slice::from_ref(&assistant)).unwrap());
        assert!(
            assistant_baseline_matches(&old_full_baseline, std::slice::from_ref(&assistant))
                .unwrap()
        );
        let encoded = first.to_string();
        assert!(!encoded.contains(secret));
        assert_eq!(first["format"], "decepticon-assistant-digest-v1");
        assert_eq!(
            first["rows"][0]["assistant_id"],
            "b4beb031-4e87-5408-99e1-66c7ab19cfeb"
        );
        assert_eq!(first["rows"][0]["versions"][0]["source_ordinal"], 32);
        assert_eq!(
            first["rows"][0]["current_sha256"].as_str().unwrap().len(),
            64
        );
        assistant.record["config"]["api_key"] = serde_json::json!("changed");
        assert_ne!(
            assistant_baseline(std::slice::from_ref(&assistant)).unwrap(),
            first
        );
        assert!(!assistant_baseline_matches(&first, std::slice::from_ref(&assistant)).unwrap());
        assert!(
            !assistant_baseline_matches(&old_full_baseline, std::slice::from_ref(&assistant))
                .unwrap()
        );
    }

    #[test]
    fn source_manifest_digest_changes_with_file_order_or_bytes() {
        let first = SourceFile {
            name: ".langgraph_ops.pckl".to_owned(),
            bytes: 12,
            sha256: "a".repeat(64),
        };
        let second = SourceFile {
            name: "store.pckl".to_owned(),
            bytes: 6,
            sha256: "b".repeat(64),
        };
        let original = source_manifest_sha256(&[first.clone(), second.clone()]).unwrap();
        assert_ne!(
            original,
            source_manifest_sha256(&[second, first.clone()]).unwrap()
        );
        let changed = SourceFile { bytes: 13, ..first };
        assert_ne!(original, source_manifest_sha256(&[changed]).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a dedicated empty disposable PostgreSQL database"]
    fn intent_pending_and_receipt_transaction_are_fail_closed() {
        let uri = std::env::var("DECEPTICON_INTENT_TEST_PG_URI")
            .expect("set DECEPTICON_INTENT_TEST_PG_URI to a disposable empty database");
        let target = super::uri(&uri.into()).unwrap();
        assert!(target.name.starts_with("decepticon_intent_test_"));
        require_empty_target(&target).unwrap();
        let files = [
            ".langgraph_checkpoint.1.pckl",
            ".langgraph_checkpoint.2.pckl",
            ".langgraph_checkpoint.3.pckl",
            ".langgraph_ops.pckl",
            ".langgraph_retry_counter.pckl",
            "store.pckl",
            "store.vectors.pckl",
        ]
        .iter()
        .map(|name| SourceFile {
            name: (*name).to_owned(),
            bytes: 6,
            sha256: "a".repeat(64),
        })
        .collect::<Vec<_>>();
        let pending = write_intent(&target, &files).unwrap();
        let item_source = include_bytes!("../tests/fixtures/v222_item_store_protocol2.pckl");
        let items = decode_store_items(&unpickle(item_source).unwrap()).unwrap();
        assert!(!read_intent(&target).unwrap().unwrap().completed);
        assert!(require_empty_target(&target).is_err());
        assert!(read_receipt(&target).is_err());

        let mut wrong_operation = pending.clone();
        wrong_operation.operation_id = "f".repeat(32);
        assert!(write_receipt(&target, &wrong_operation, &[], &items).is_err());
        assert!(!read_intent(&target).unwrap().unwrap().completed);
        assert!(read_receipt(&target).is_err());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(async move { let _ = connection.await; });
            assert!(client.query_one("SELECT to_regclass('public.decepticon_python_migration_store_item') IS NULL", &[]).await.unwrap().get::<_, bool>(0));
        });

        write_receipt(&target, &pending, &[], &items).unwrap();
        let completed = read_intent(&target).unwrap().unwrap();
        assert!(completed.completed);
        let receipt = read_receipt(&target).unwrap();
        assert_eq!(receipt.files, files);
        assert_eq!(
            receipt.assistant_baseline,
            Some(serde_json::json!({
                "format": "decepticon-assistant-digest-v1", "rows": []
            }))
        );
        verify_intent(&target, &files, &completed).unwrap();
        rt.block_on(async {
            let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = connection.await;
            });
            super::verify_imported_items(&client, &items).await.unwrap();
        });
        let mut altered = files.clone();
        altered[0].bytes += 1;
        assert!(verify_intent(&target, &altered, &completed).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a dedicated empty disposable PostgreSQL database"]
    fn old_receipt_without_assistant_baseline_remains_readable() {
        let uri = std::env::var("DECEPTICON_LEGACY_RECEIPT_TEST_PG_URI")
            .expect("set DECEPTICON_LEGACY_RECEIPT_TEST_PG_URI to a disposable empty database");
        let target = super::uri(&uri.into()).unwrap();
        assert!(target.name.starts_with("decepticon_legacy_receipt_test_"));
        require_empty_target(&target).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(async move { connection.await.unwrap() });
            client.batch_execute("CREATE TABLE public.decepticon_python_migration_receipt (id integer PRIMARY KEY CHECK (id = 1), format_version integer NOT NULL CHECK (format_version = 1), source_files jsonb NOT NULL)")
                .await.unwrap();
            client.execute("INSERT INTO public.decepticon_python_migration_receipt (id, format_version, source_files) VALUES (1, 1, '[]'::jsonb)", &[])
                .await.unwrap();
        });
        let receipt = read_receipt(&target).unwrap();
        assert!(receipt.files.is_empty());
        assert!(receipt.assistant_baseline.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a disposable PostgreSQL database with pg_control_system() EXECUTE revoked from PUBLIC"]
    fn intent_refuses_revoked_target_identity_privilege_before_ddl() {
        let uri = std::env::var("DECEPTICON_INTENT_LIMITED_PG_URI")
            .expect("set DECEPTICON_INTENT_LIMITED_PG_URI to a disposable empty database");
        let target = super::uri(&uri.into()).unwrap();
        assert!(target.name.starts_with("decepticon_intent_test_"));
        let files = vec![SourceFile {
            name: ".langgraph_ops.pckl".to_owned(),
            bytes: 6,
            sha256: "a".repeat(64),
        }];
        let error = write_intent(&target, &files).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("pg_control_system() access required"),
            "{error}"
        );
        assert!(read_intent(&target).unwrap().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a disposable PostgreSQL database with custom search_path and one existing custom table"]
    fn migration_refuses_custom_search_path_before_ddl() {
        let uri = std::env::var("DECEPTICON_INTENT_CUSTOM_PATH_PG_URI").expect(
            "set DECEPTICON_INTENT_CUSTOM_PATH_PG_URI to a disposable custom-path database",
        );
        let target = super::uri(&uri.into()).unwrap();
        assert!(target.name.starts_with("decepticon_intent_test_"));
        assert!(public_tables(&target.uri).unwrap().is_empty());
        let error = require_empty_target(&target).unwrap_err();
        assert!(error.to_string().contains("search_path"), "{error}");
        assert!(read_intent(&target).unwrap().is_none());
    }

    fn field(name: &str, value: PickleValue) -> (HashableValue, PickleValue) {
        (HashableValue::String(name.to_owned()), value)
    }

    #[test]
    fn official_v222_custom_disabled_cron_keeps_fields_and_refuses_activation() {
        let bytes = include_bytes!("../tests/fixtures/v222_custom_disabled_cron_ops.pckl");
        let PickleValue::Dict(mut ops) = unpickle(bytes).unwrap() else {
            panic!("official ops fixture is not a dict");
        };
        let assistants = super::decode_assistants(&ops).unwrap();
        let crons = super::decode_crons(&ops, &assistants).unwrap();
        assert_eq!(crons.len(), 1);
        let cron = &crons[0];
        assert_eq!(cron.cron_id, "01a2b812-d6ff-7f11-a34a-01f46e5b756f");
        assert_eq!(cron.assistant_id, "b21c8652-698a-4e31-9f57-eb1e6336d863");
        assert_eq!(cron.schedule, "0 0 1 1 *");
        assert_eq!(cron.timezone.as_deref(), Some("UTC"));
        assert_eq!(cron.metadata["qa"], "disposable-cron");
        assert!(!cron.enabled);
        assert_eq!(
            cron.payload["config"]["configurable"]["cron_id"],
            cron.cron_id
        );

        let mut nul_ops = ops.clone();
        let Some(PickleValue::List(rows)) = ops.get_mut(&HashableValue::String("crons".into()))
        else {
            unreachable!();
        };
        let PickleValue::Dict(fields) = &mut rows[0] else {
            unreachable!()
        };
        fields.insert(
            HashableValue::String("enabled".into()),
            PickleValue::Bool(true),
        );
        assert!(
            super::decode_crons(&ops, &assistants)
                .unwrap_err()
                .to_string()
                .contains("enabled")
        );
        let Some(PickleValue::List(rows)) = nul_ops.get_mut(&HashableValue::String("crons".into()))
        else {
            unreachable!();
        };
        let PickleValue::Dict(fields) = &mut rows[0] else {
            unreachable!()
        };
        let Some(PickleValue::Dict(payload)) =
            fields.get_mut(&HashableValue::String("payload".into()))
        else {
            unreachable!()
        };
        payload.insert(
            HashableValue::String("nested".into()),
            PickleValue::Dict(BTreeMap::from([field(
                "value",
                PickleValue::String("a\0b".into()),
            )])),
        );
        assert!(
            super::decode_crons(&nul_ops, &assistants)
                .unwrap_err()
                .to_string()
                .contains("NUL")
        );
        assert!(!super::jsonb_strings_compatible(
            &serde_json::json!({"a\0b": "safe"})
        ));
    }

    #[test]
    fn official_v222_item_slot_state_keeps_all_fields() {
        let source = include_bytes!("../tests/fixtures/v222_item_store_protocol2.pckl");
        assert_eq!(
            hex(&Sha256::digest(source)),
            "c1128e811bcdf75468589aede3fe960fdb06d05da891acdf2fc354e89399ea5e"
        );
        let PickleValue::Dict(namespaces) = unpickle(source).unwrap() else {
            panic!("store is not a namespace map");
        };
        let item = namespaces
            .values()
            .next()
            .and_then(|v| match v {
                PickleValue::Dict(items) => items.values().next(),
                _ => None,
            })
            .expect("official writer item");
        let PickleValue::Item(fields) = item else {
            panic!("Item BUILD must retain the source class and slot fields");
        };
        let field = |name| jsonable(super::dict_get(fields, name).unwrap()).unwrap();
        assert_eq!(field("namespace"), serde_json::json!(["qa", "profile"]));
        assert_eq!(field("key"), "user-defined");
        assert_eq!(
            field("value"),
            serde_json::json!({"role": "analyst", "active": true})
        );
        assert_eq!(field("created_at"), "2026-12-27T17:44:05.869648+00:00");
        assert_eq!(field("updated_at"), "2026-12-27T17:44:05.869652+00:00");
        let decoded = decode_store_items(&unpickle(source).unwrap()).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].namespace, ["qa", "profile"]);
        assert_eq!(decoded[0].key, "user-defined");
        assert_eq!(
            decoded[0].value,
            serde_json::json!({"role": "analyst", "active": true})
                .as_object()
                .unwrap()
                .clone()
        );
        assert_eq!(decoded[0].created_at, "2026-12-27T17:44:05.869648+00:00");
        assert_eq!(decoded[0].updated_at, "2026-12-27T17:44:05.869652+00:00");
    }

    #[test]
    fn item_import_refuses_unrepresentable_namespace_and_timestamps() {
        let source = include_bytes!("../tests/fixtures/v222_item_store_protocol2.pckl");
        let original = unpickle(source).unwrap();
        let PickleValue::Dict(namespaces) = original else {
            unreachable!()
        };
        let (_, items) = namespaces.iter().next().unwrap();
        for labels in [
            vec![],
            vec![HashableValue::String("qa.bad".into())],
            vec![HashableValue::String("langgraph".into())],
            vec![
                HashableValue::String("qa".into()),
                HashableValue::String("".into()),
            ],
        ] {
            let invalid = PickleValue::Dict(BTreeMap::from([(
                HashableValue::Tuple(labels),
                items.clone(),
            )]));
            assert!(decode_store_items(&invalid).is_err());
        }
        let mut namespaces = namespaces;
        let original = namespaces.clone();
        for key in ["", "bad\0key"] {
            let mut changed = original.clone();
            let PickleValue::Dict(items) = changed.values_mut().next().unwrap() else {
                unreachable!()
            };
            let (_, item) = items.pop_first().unwrap();
            items.insert(HashableValue::String(key.into()), item);
            assert!(decode_store_items(&PickleValue::Dict(changed)).is_err());
        }
        {
            let PickleValue::Dict(items) = namespaces.values_mut().next().unwrap() else {
                unreachable!()
            };
            let PickleValue::Item(fields) = items.values_mut().next().unwrap() else {
                unreachable!()
            };
            fields.insert(
                HashableValue::String("updated_at".into()),
                PickleValue::String("2026-12-27T17:44:05.869648123+00:00".into()),
            );
        }
        assert!(decode_store_items(&PickleValue::Dict(namespaces.clone())).is_err());
        let PickleValue::Dict(items) = namespaces.values_mut().next().unwrap() else {
            unreachable!()
        };
        let PickleValue::Item(fields) = items.values_mut().next().unwrap() else {
            unreachable!()
        };
        fields.insert(
            HashableValue::String("updated_at".into()),
            PickleValue::String("2026-12-27T17:44:04+00:00".into()),
        );
        assert!(decode_store_items(&PickleValue::Dict(namespaces)).is_err());

        let PickleValue::Dict(mut namespaces) = unpickle(source).unwrap() else {
            unreachable!()
        };
        let PickleValue::Dict(items) = namespaces.values_mut().next().unwrap() else {
            unreachable!()
        };
        let PickleValue::Item(fields) = items.values_mut().next().unwrap() else {
            unreachable!()
        };
        fields.insert(
            HashableValue::String("value".into()),
            PickleValue::Dict(BTreeMap::from([(
                HashableValue::String("bad".into()),
                PickleValue::String("nul\0value".into()),
            )])),
        );
        assert!(decode_store_items(&PickleValue::Dict(namespaces)).is_err());
    }

    /// Run only against a disposable, already-migrated PostgreSQL database.
    #[test]
    #[ignore]
    fn disposable_quantum_store_put_delete_after_item_import() {
        use quantum_agent_checkpoint::store::base::{IndexSpec, Store};
        use quantum_agent_checkpoint_postgres::PostgresStore;
        let uri = std::env::var("DECEPTICON_ITEM_SQL_PROOF_URI")
            .expect("set DECEPTICON_ITEM_SQL_PROOF_URI to a disposable migrated database");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let store = Store::new(
                PostgresStore::connect(&uri, 1, None, Default::default(), None)
                    .await
                    .unwrap(),
            );
            let namespace = ["qa".to_owned(), "profile".to_owned()];
            let value = serde_json::json!({"post_start": true})
                .as_object()
                .unwrap()
                .clone();
            store
                .put(&namespace, "new-key", value.clone(), IndexSpec::Off, None)
                .await
                .unwrap();
            assert_eq!(
                store
                    .get(&namespace, "new-key")
                    .await
                    .unwrap()
                    .unwrap()
                    .value,
                value
            );
            store.delete(&namespace, "user-defined").await.unwrap();
            assert!(
                store
                    .get(&namespace, "user-defined")
                    .await
                    .unwrap()
                    .is_none()
            );
        });
    }

    #[test]
    #[ignore]
    fn disposable_quantum_store_readback_after_restart() {
        use quantum_agent_checkpoint::store::base::Store;
        use quantum_agent_checkpoint_postgres::PostgresStore;
        let uri = std::env::var("DECEPTICON_ITEM_SQL_PROOF_URI")
            .expect("set DECEPTICON_ITEM_SQL_PROOF_URI to a disposable migrated database");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let store = Store::new(
                PostgresStore::connect(&uri, 1, None, Default::default(), None)
                    .await
                    .unwrap(),
            );
            let namespace = ["qa".to_owned(), "profile".to_owned()];
            assert_eq!(
                store
                    .get(&namespace, "new-key")
                    .await
                    .unwrap()
                    .unwrap()
                    .value,
                serde_json::json!({"post_start": true})
                    .as_object()
                    .unwrap()
                    .clone()
            );
            assert!(
                store
                    .get(&namespace, "user-defined")
                    .await
                    .unwrap()
                    .is_none()
            );
        });
    }

    /// Isolates this helper's receipt/baseline SQL from Quantum's own schema setup.
    #[test]
    #[ignore]
    fn disposable_public_item_receipt_ignores_shadow_search_path() {
        let uri = std::env::var("DECEPTICON_ITEM_SEARCH_PATH_PROOF_URI").expect(
            "set DECEPTICON_ITEM_SEARCH_PATH_PROOF_URI to a disposable shadow-schema clone",
        );
        let target = super::TargetDb {
            uri: uri.clone(),
            name: "search-path-proof".into(),
        };
        assert_eq!(super::read_receipt(&target).unwrap().files.len(), 7);
        let source = include_bytes!("../tests/fixtures/v222_item_store_protocol2.pckl");
        let items = decode_store_items(&unpickle(source).unwrap()).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = connection.await;
            });
            let shadow_version: i32 = client
                .query_one(
                    "SELECT format_version FROM decepticon_python_migration_receipt",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            assert_eq!(shadow_version, 9);
            super::verify_imported_items(&client, &items).await.unwrap();
        });
    }

    fn version_row(id: &str, version: i64, name: &str, timestamp: &str) -> PickleValue {
        PickleValue::Dict(BTreeMap::from([
            field("assistant_id", PickleValue::String(id.to_owned())),
            field("graph_id", PickleValue::String("decepticon".to_owned())),
            field("config", PickleValue::Dict(BTreeMap::new())),
            field("context", PickleValue::Dict(BTreeMap::new())),
            field("metadata", PickleValue::Dict(BTreeMap::new())),
            field("name", PickleValue::String(name.to_owned())),
            field("description", PickleValue::None),
            field("version", PickleValue::I64(version)),
            field("created_at", PickleValue::String(timestamp.to_owned())),
        ]))
    }

    fn source_row(
        id: &str,
        graph_id: &str,
        version: i64,
        name: &str,
        stamp: &str,
        current: bool,
    ) -> PickleValue {
        let PickleValue::Dict(mut fields) = version_row(id, version, name, stamp) else {
            unreachable!()
        };
        fields.insert(
            HashableValue::String("graph_id".to_owned()),
            PickleValue::String(graph_id.to_owned()),
        );
        if current {
            fields.insert(
                HashableValue::String("updated_at".to_owned()),
                PickleValue::String(stamp.to_owned()),
            );
        }
        PickleValue::Dict(fields)
    }

    fn source_ops(
        assistants: Vec<PickleValue>,
        versions: Vec<PickleValue>,
    ) -> BTreeMap<HashableValue, PickleValue> {
        BTreeMap::from([
            field("runs", PickleValue::List(vec![])),
            field("threads", PickleValue::List(vec![])),
            field("crons", PickleValue::List(vec![])),
            field("assistants", PickleValue::List(assistants)),
            field("assistant_versions", PickleValue::List(versions)),
        ])
    }

    fn seed_ops() -> BTreeMap<HashableValue, PickleValue> {
        let stamp = "2026-12-28T00:00:00+00:00";
        let mut assistants = Vec::new();
        let mut versions = Vec::new();
        for graph_id in V2_2_2_DEFAULT_GRAPH_IDS {
            let id = v2_2_2_default_assistant_id(graph_id);
            let name = if *graph_id == "finding_verifier" {
                "verifier"
            } else {
                *graph_id
            };
            assistants.push(source_row(&id, graph_id, 1, name, stamp, true));
            versions.push(source_row(&id, graph_id, 1, name, stamp, false));
        }
        source_ops(assistants, versions)
    }

    #[test]
    fn decode_preserves_absolute_interleaved_version_ordinals_and_selected_rollback() {
        let mut ops = seed_ops();
        let stamp = "2026-12-28T00:00:00+00:00";
        let system_id = v2_2_2_default_assistant_id("decepticon");
        let custom_id = "1b56311f-82e0-4d47-8434-b043f07916ea";
        let PickleValue::List(assistants) = ops
            .get_mut(&HashableValue::String("assistants".to_owned()))
            .unwrap()
        else {
            unreachable!()
        };
        assistants[0] = source_row(&system_id, "decepticon", 2, "edited", stamp, true);
        assistants.push(source_row(
            custom_id,
            "decepticon",
            1,
            "selected-v1",
            stamp,
            true,
        ));
        let PickleValue::List(versions) = ops
            .get_mut(&HashableValue::String("assistant_versions".to_owned()))
            .unwrap()
        else {
            unreachable!()
        };
        versions.push(source_row(
            &system_id,
            "decepticon",
            1,
            "restart-v1",
            stamp,
            false,
        ));
        versions.push(source_row(
            custom_id,
            "decepticon",
            1,
            "selected-v1",
            stamp,
            false,
        ));
        versions.push(source_row(
            &system_id,
            "decepticon",
            2,
            "edited",
            stamp,
            false,
        ));
        versions.push(source_row(
            custom_id,
            "decepticon",
            2,
            "later-v2",
            stamp,
            false,
        ));
        let decoded = decode_assistants(&ops).unwrap();
        assert_eq!(decoded.len(), 22);
        assert_eq!(decoded[0].id, system_id);
        assert_eq!(decoded[0].record["version"], 2);
        assert_eq!(
            decoded[0]
                .versions
                .iter()
                .map(|row| (row.version, row.source_ordinal))
                .collect::<Vec<_>>(),
            [(1, 0), (1, 21), (2, 23)]
        );
        assert_eq!(decoded[0].versions[1].record["name"], "restart-v1");
        assert_eq!(decoded[21].id, custom_id);
        assert_eq!(decoded[21].record["version"], 1);
        assert_eq!(
            decoded[21]
                .versions
                .iter()
                .map(|row| (row.version, row.source_ordinal))
                .collect::<Vec<_>>(),
            [(1, 22), (2, 24)]
        );
    }

    #[test]
    fn decode_refuses_orphan_version_and_changed_system_graph_before_target_access() {
        let mut ops = seed_ops();
        let PickleValue::List(versions) = ops
            .get_mut(&HashableValue::String("assistant_versions".to_owned()))
            .unwrap()
        else {
            unreachable!()
        };
        versions.push(source_row(
            "1b56311f-82e0-4d47-8434-b043f07916ea",
            "decepticon",
            1,
            "orphan",
            "2026-12-28T00:00:00+00:00",
            false,
        ));
        assert!(
            decode_assistants(&ops)
                .err()
                .unwrap()
                .to_string()
                .contains("orphan assistant version")
        );
        let mut ops = seed_ops();
        let PickleValue::List(assistants) = ops
            .get_mut(&HashableValue::String("assistants".to_owned()))
            .unwrap()
        else {
            unreachable!()
        };
        let id = v2_2_2_default_assistant_id("decepticon");
        assistants[0] = source_row(
            &id,
            "recon",
            1,
            "decepticon",
            "2026-12-28T00:00:00+00:00",
            true,
        );
        assert!(
            decode_assistants(&ops)
                .err()
                .unwrap()
                .to_string()
                .contains("system assistant graph ID")
        );
    }

    #[test]
    fn post_start_version_extension_cannot_precede_or_split_source_ties() {
        let source = [0, 21].map(|source_ordinal| DecodedAssistantVersion {
            version: 1,
            source_ordinal,
            record: serde_json::json!({"name": "source"}),
        });
        assert!(!preserves_source_version_order(&source, 1, -1));
        assert!(!preserves_source_version_order(&source, 1, 10));
        assert!(!preserves_source_version_order(&source, 1, 21));
        assert!(preserves_source_version_order(&source, 1, 22));
        assert!(preserves_source_version_order(&source, 2, 0));
    }

    #[test]
    fn assistant_jsonb_preflight_rejects_nested_nul_values_and_keys() {
        for value in [
            serde_json::json!({"config": {"nested": [{"value": "a\u{0000}b"}]}}),
            serde_json::json!({"context": {"nested\u{0000}key": 1}}),
            serde_json::json!({"metadata": [{"nested": "\u{0000}"}]}),
            serde_json::json!({"name": "a\u{0000}b"}),
            serde_json::json!({"description": "\u{0000}"}),
        ] {
            assert!(require_jsonb_assistant(&value).is_err());
        }
        assert!(
            require_jsonb_assistant(&serde_json::json!({"config": {"nested": ["ok"]}})).is_ok()
        );
    }

    #[test]
    fn catalog_preserves_duplicate_ordinals_and_old_api_selection() {
        let id = v2_2_2_default_assistant_id("decepticon");
        let stamp = "2026-12-28T00:00:00+00:00";
        let mut assistant = match version_row(&id, 1, "current", stamp) {
            PickleValue::Dict(fields) => fields,
            _ => unreachable!(),
        };
        assistant.insert(
            HashableValue::String("updated_at".to_owned()),
            PickleValue::String(stamp.to_owned()),
        );
        let ops = PickleValue::Dict(BTreeMap::from([
            field("runs", PickleValue::List(vec![])),
            field("threads", PickleValue::List(vec![])),
            field("crons", PickleValue::List(vec![])),
            field(
                "assistants",
                PickleValue::List(vec![PickleValue::Dict(assistant)]),
            ),
            field(
                "assistant_versions",
                PickleValue::List(vec![
                    version_row(&id, 1, "first", stamp),
                    version_row(&id, 2, "user-edited", stamp),
                    version_row(&id, 1, "second", stamp),
                    version_row(&id, 1, "third", stamp),
                ]),
            ),
        ]));
        let files = vec![SourceFile {
            name: ".langgraph_ops.pckl".to_owned(),
            bytes: 123,
            sha256: "fixture-ops-sha".to_owned(),
        }];
        let report = assistant_version_catalog(&files, &ops).unwrap();
        let rows = report["assistant_version_rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(report["source_ops_sha256"], "fixture-ops-sha");
        assert_eq!(rows[0]["source_index"], 0);
        assert_eq!(rows[1]["old_api_get_versions_rank_unfiltered"], 0);
        assert_eq!(rows[0]["old_api_get_versions_rank_unfiltered"], 1);
        assert_eq!(rows[2]["old_api_get_versions_rank_unfiltered"], 2);
        assert_eq!(rows[3]["old_api_get_versions_rank_unfiltered"], 3);
        assert_eq!(rows[0]["old_api_set_latest_first_match"], true);
        assert_eq!(rows[2]["old_api_set_latest_first_match"], false);
        assert_ne!(
            rows[0]["normalized_fields_sha256"],
            rows[2]["normalized_fields_sha256"]
        );
        assert_eq!(report["assistant_rows"][0]["old_api_first_assistant"], true);
        let PickleValue::Dict(mut unexpected) = ops else {
            unreachable!();
        };
        unexpected.insert(
            HashableValue::String("unknown_collection".to_owned()),
            PickleValue::List(vec![]),
        );
        assert!(assistant_version_catalog(&files, &PickleValue::Dict(unexpected)).is_err());
    }

    #[test]
    fn catalog_normalizes_uuid_text_before_grouping_and_hashing() {
        let id = v2_2_2_default_assistant_id("decepticon");
        let upper = id.to_ascii_uppercase();
        let stamp = "2026-12-28T00:00:00+00:00";
        let mut assistant = match version_row(&upper, 1, "current", stamp) {
            PickleValue::Dict(fields) => fields,
            _ => unreachable!(),
        };
        assistant.insert(
            HashableValue::String("updated_at".to_owned()),
            PickleValue::String(stamp.to_owned()),
        );
        let ops = PickleValue::Dict(BTreeMap::from([
            field("runs", PickleValue::List(vec![])),
            field("threads", PickleValue::List(vec![])),
            field("crons", PickleValue::List(vec![])),
            field(
                "assistants",
                PickleValue::List(vec![PickleValue::Dict(assistant)]),
            ),
            field(
                "assistant_versions",
                PickleValue::List(vec![version_row(&id, 1, "first", stamp)]),
            ),
        ]));
        let files = vec![SourceFile {
            name: OPS.to_owned(),
            bytes: 1,
            sha256: "synthetic".to_owned(),
        }];
        let report = assistant_version_catalog(&files, &ops).unwrap();
        let current = &report["assistant_rows"][0];
        let historical = &report["assistant_version_rows"][0];
        assert_eq!(current["assistant_id"], id);
        assert_eq!(historical["assistant_id"], id);
        assert_eq!(historical["old_api_get_versions_rank_unfiltered"], 0);
        assert_eq!(historical["old_api_set_latest_first_match"], true);
        let canonical = catalog_row(&version_row(&id, 1, "first", stamp), false, 0).unwrap();
        assert_eq!(
            historical["normalized_fields_sha256"],
            canonical["normalized_fields_sha256"]
        );
    }

    #[test]
    fn catalog_retains_orphan_version_without_claiming_api_visibility() {
        let id = v2_2_2_default_assistant_id("decepticon");
        let ops = PickleValue::Dict(BTreeMap::from([
            field("runs", PickleValue::List(vec![])),
            field("threads", PickleValue::List(vec![])),
            field("crons", PickleValue::List(vec![])),
            field("assistants", PickleValue::List(vec![])),
            field(
                "assistant_versions",
                PickleValue::List(vec![version_row(
                    &id,
                    1,
                    "orphan",
                    "2026-12-28T00:00:00+00:00",
                )]),
            ),
        ]));
        let files = vec![SourceFile {
            name: OPS.to_owned(),
            bytes: 1,
            sha256: "synthetic".to_owned(),
        }];
        let report = assistant_version_catalog(&files, &ops).unwrap();
        let row = &report["assistant_version_rows"][0];
        assert_eq!(row["source_index"], 0);
        assert_eq!(row["assistant_id"], id);
        assert!(row["old_api_get_versions_rank_unfiltered"].is_null());
        assert_eq!(row["old_api_set_latest_first_match"], false);
    }

    #[cfg(unix)]
    #[test]
    fn work_copy_is_private_and_does_not_remove_existing_paths() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let parent = tempfile::tempdir().unwrap();
        let existing = parent.path().join("python-checkpoint-migrate-existing");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("marker"), b"keep").unwrap();
        let input = parent.path().join("input");
        fs::create_dir(&input).unwrap();
        let source_file = input.join("store.pckl");
        fs::write(&source_file, b"synthetic-private-bytes").unwrap();
        fs::set_permissions(&source_file, fs::Permissions::from_mode(0o644)).unwrap();

        let work = WorkDir::create_in(parent.path()).unwrap();
        let private_root = work._root.path().to_path_buf();
        assert_ne!(private_root, existing);
        assert_eq!(
            fs::metadata(&private_root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&work.source).unwrap().permissions().mode() & 0o777,
            0o700
        );
        copy_store(&input, &work.source).unwrap();
        let copied = work.source.join("store.pckl");
        assert_eq!(fs::read(&copied).unwrap(), b"synthetic-private-bytes");
        assert_eq!(
            fs::metadata(copied).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(work);
        assert!(!private_root.exists());
        assert_eq!(fs::read(existing.join("marker")).unwrap(), b"keep");
    }

    #[cfg(unix)]
    #[test]
    fn work_copy_refuses_unwritable_private_parent() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let parent = tempfile::tempdir().unwrap();
        let denied = parent.path().join("denied");
        fs::create_dir(&denied).unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
        let result = WorkDir::create_in(&denied);
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err(), "unwritable parent unexpectedly accepted");
        assert_eq!(fs::read_dir(&denied).unwrap().count(), 0);
    }

    #[test]
    fn migration_bridge_id_is_stable_v6_and_newer_than_source() {
        let source = "1f201fb6-c942-62f5-8000-7d084ef00f1f";
        let first = bridge_checkpoint_id("fixture-thread", source).unwrap();
        assert_eq!(
            first,
            bridge_checkpoint_id("fixture-thread", source).unwrap()
        );
        assert!(first.as_str() > source);
        assert_eq!(
            (uuid::Uuid::parse_str(&first).unwrap().as_u128() >> 76) & 0xf,
            6
        );
        assert!(bridge_checkpoint_id("fixture-thread", "not-a-uuid").is_err());
    }

    #[test]
    fn checkpoint_difference_diagnostic_never_exposes_channel_names() {
        let mut planned = super::Checkpoint::default();
        planned.channel_values.insert(
            "private-source-channel".into(),
            super::Typed::new("empty", Vec::new()),
        );
        let summary = super::checkpoint_difference_summary(
            &super::Checkpoint::default(),
            &planned,
            false,
            false,
        );
        assert!(summary.contains("checkpoint_fields=channel_values"));
        assert!(summary.contains("channels_missing_empty=1"));
        assert!(!summary.contains("private-source-channel"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a dedicated empty disposable PostgreSQL database named pcm_bridge_*"]
    fn migration_bridge_roundtrips_through_pinned_postgres_saver() {
        use super::{
            CheckpointConfig, DecodedCheckpoint, DecodedThread, PgSaver, Saver, bridge_plan,
            write_checkpoints,
        };
        let uri = std::env::var("DECEPTICON_BRIDGE_TEST_PG_URI")
            .expect("set DECEPTICON_BRIDGE_TEST_PG_URI to a disposable empty database");
        let target = super::uri(&uri.into()).unwrap();
        assert!(target.name.starts_with("pcm_bridge_"));
        require_empty_target(&target).unwrap();
        let parent = "1f201fb6-c942-62f5-8000-7d084ef00f1f";
        let marker_version = super::version_str(1u128 << 64);
        let thread = DecodedThread {
            thread_id: "22222222-2222-4222-8222-222222222222".into(),
            status: "idle".into(),
            created_at: String::new(),
            updated_at: String::new(),
            state_updated_at: String::new(),
            metadata: serde_json::from_value(serde_json::json!({"graph_id":"decepticon"})).unwrap(),
            config: serde_json::json!({}),
            values: Some(serde_json::json!({"engagement_name":"fixture"})),
            interrupts: None,
            error: None,
            checkpoints: vec![DecodedCheckpoint {
                ns: String::new(),
                checkpoint_id: parent.into(),
                parent_checkpoint_id: None,
                checkpoint: serde_json::json!({
                    "v":4,"id":parent,"ts":"2026-12-29T00:00:00+00:00",
                    "channel_values":{},"channel_versions":{"messages":marker_version},"versions_seen":{},
                    "updated_channels":[]
                }),
                metadata: serde_json::json!({
                    "source":"loop","step":2,"writes":{"fixture":{"observed":true}}
                }),
                blobs: BTreeMap::from([(
                    "messages".into(),
                    super::DecodedBlob {
                        version: marker_version,
                        kind: "empty".into(),
                        data_b64: String::new(),
                    },
                )]),
                writes: Vec::new(),
            }],
            pending_leaf_writes: false,
            messages_readable: false,
        };
        let bridge = bridge_plan(&thread).unwrap().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let pg = PgSaver::connect(&target.uri, 1).await.unwrap();
            pg.setup().await.unwrap();
            let saver = Saver::new(pg);
            write_checkpoints(&saver, &target.uri, &thread)
                .await
                .unwrap();
            let historical = saver
                .get_tuple(&CheckpointConfig::new(&thread.thread_id, "", Some(parent)))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(historical.metadata, thread.checkpoints[0].metadata);
            let parent_config = CheckpointConfig::new(&thread.thread_id, "", Some(parent));
            saver
                .put_checkpoint(
                    &parent_config,
                    bridge.checkpoint.clone(),
                    &bridge.metadata,
                    &bridge.new_versions,
                )
                .await
                .unwrap();
            let loaded = saver
                .get_tuple(&CheckpointConfig::new(
                    &thread.thread_id,
                    "",
                    Some(&bridge.checkpoint.id),
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                loaded.checkpoint,
                super::checkpoint_readback_projection(bridge.checkpoint)
            );
            assert_eq!(loaded.metadata, bridge.metadata);
            assert_eq!(
                loaded.parent_config.unwrap().checkpoint_id.as_deref(),
                Some(parent)
            );
            let (client, connection) =
                tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
                    .await
                    .unwrap();
            tokio::spawn(async move { let _ = connection.await; });
            let marker = &thread.checkpoints[0].blobs["messages"];
            let row = client
                .query_one(
                    "SELECT type, blob FROM checkpoint_blobs WHERE thread_id=$1 AND checkpoint_ns='' AND channel='messages' AND version=$2",
                    &[&thread.thread_id, &marker.version],
                )
                .await
                .unwrap();
            assert_eq!(row.get::<_, String>(0), "empty");
            assert_eq!(row.get::<_, Vec<u8>>(1), Vec::<u8>::new());
        });
    }

    #[test]
    fn historical_default_ids_match_published_v2_2_2_image() {
        // SHA-256 of `graph_id:uuid5(namespace, graph_id)` lines in the order of
        // /app/langgraph.json in the published v2.2.2 image named above.
        let rows = V2_2_2_DEFAULT_GRAPH_IDS
            .iter()
            .map(|graph_id| format!("{graph_id}:{}", v2_2_2_default_assistant_id(graph_id)))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 21);
        assert_eq!(
            hex(&Sha256::digest(rows.join("\n").as_bytes())),
            "e9636b6638de508a7cdbf055cda74afd7e86d7c3cf3c43e99fce35a2bd823fb3"
        );
    }

    #[test]
    fn mutable_alias_changed_after_reference_is_refused() {
        // CPython loads this as [{"user_note": "preserve"}]. A clone-based
        // reader would otherwise retain [{}] in the outer list.
        let pickle = b"\x80\x04]\x94}\x940h\x01ah\x01\x8c\x09user_note\x8c\x08preserves0.";
        assert_eq!(
            unpickle(pickle),
            Err("mutable pickle alias changed after reference".into())
        );
    }

    #[test]
    fn memoized_runs_list_appended_through_alias_is_refused() {
        // CPython loads this as {"runs": ["unmapped"]}. A stale outer
        // clone could otherwise make the migration preflight see runs=[].
        let pickle = b"\x80\x02}q\x00X\x04\x00\x00\x00runs]q\x01sh\x01X\x08\x00\x00\x00unmappeda0.";
        assert_eq!(
            unpickle(pickle),
            Err("mutable pickle alias changed after reference".into())
        );
    }

    #[test]
    fn mutable_dup_is_refused() {
        let pickle = b"\x80\x02]2.";
        assert_eq!(
            unpickle(pickle),
            Err("mutable pickle DUP cannot preserve aliases".into())
        );
    }

    #[test]
    fn signed_pickle_integer_handles_uuid_width_without_overflow() {
        let mut positive = vec![0xff; 16];
        positive.push(0);
        assert_eq!(
            pickle_int(&positive),
            Ok(PickleValue::Int(
                "340282366920938463463374607431768211455".to_owned()
            ))
        );
        let mut negative = vec![0; 16];
        negative[15] = 0x80;
        assert_eq!(
            pickle_int(&negative),
            Ok(PickleValue::Int(
                "-170141183460469231731687303715884105728".to_owned()
            ))
        );
        assert!(pickle_int(&vec![0; 257]).is_err());
    }

    #[test]
    fn protocol_two_retry_uuid_key_is_decoded_without_dropping_count() {
        let data = include_bytes!("../tests/fixtures/v222_retry_uuid_protocol2.pckl");
        let value = unpickle(data).unwrap();
        let PickleValue::Dict(entries) = value else {
            panic!("retry counter is not a dict");
        };
        assert_eq!(
            entries.get(&HashableValue::Uuid(0x12345678_1234_5678_1234_567812345678)),
            Some(&PickleValue::I64(1))
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(
            unpickle(b"\x80\x02}q\x00}q\x01K\x01sK\x02s."),
            Err("unhashable pickle dict key".into())
        );
    }

    #[test]
    fn protocol_two_empty_bytes_reduce_is_decoded_strictly() {
        assert_eq!(
            unpickle(b"\x80\x02c__builtin__\nbytes\nq\x00)Rq\x01."),
            Ok(PickleValue::Bytes(Vec::new()))
        );
        assert_eq!(
            unpickle(b"\x80\x02c__builtin__\nbytes\nK\x01\x85R."),
            Err("unsupported pickle reduce __builtin__.bytes".into())
        );
    }
}
