//! Offline identity-preserving migration of a stopped Python `.langgraph_api` store.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine;
use quantum_agent_api::meta::MetaStore;
use quantum_agent_api::model::{Thread, ThreadStatus};
use quantum_agent_api::pg::PgMeta;
use quantum_agent_checkpoint::base::{Checkpoint, CheckpointConfig, Saver};
use quantum_agent_checkpoint::indexmap::IndexMap;
use quantum_agent_checkpoint::serde::Typed;
use quantum_agent_checkpoint_postgres::{PgSaver, PostgresStore};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const USAGE: &str = "usage: python_checkpoint_migrate [-h] {inspect,migrate} SOURCE [TARGET]";
const OPS: &str = ".langgraph_ops.pckl";
const DECODER: &str = r#""""Decode a copied Python .langgraph_api store. Writes JSON to stdout. Never writes SOURCE."""

from __future__ import annotations

import base64
import json
import pickle
import sys
from datetime import date, datetime
from pathlib import Path

from langgraph.checkpoint.serde.jsonplus import JsonPlusSerializer


def iso(value: object) -> str:
    if isinstance(value, datetime):
        return value.isoformat()
    if isinstance(value, date):
        return value.isoformat()
    if value is None:
        return ""
    return str(value)


def jsonable(value: object) -> object:
    if value is None or isinstance(value, (str, int, float, bool)):
        return value
    if isinstance(value, datetime):
        return value.isoformat()
    if isinstance(value, date):
        return value.isoformat()
    if isinstance(value, dict):
        return {str(key): jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [jsonable(item) for item in value]
    dump = getattr(value, "model_dump", None)
    if callable(dump):
        try:
            return jsonable(dump(mode="json"))
        except TypeError:
            return jsonable(dump())
    as_dict = getattr(value, "dict", None)
    if callable(as_dict):
        return jsonable(as_dict())
    return str(value)


def typed_pair(value: object) -> tuple[str, bytes]:
    if not isinstance(value, tuple) or len(value) != 2:
        raise ValueError("typed checkpoint value is not a (kind, bytes) pair")
    kind, data = value
    if not isinstance(kind, str) or not isinstance(data, (bytes, bytearray)):
        raise ValueError("typed checkpoint value has the wrong kinds")
    return kind, bytes(data)


def load_pickle(path: Path) -> object:
    return pickle.loads(path.read_bytes())


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: decode.py COPY_DIR", file=sys.stderr)
        return 2
    root = Path(sys.argv[1])
    serde = JsonPlusSerializer()
    storage = load_pickle(root / ".langgraph_checkpoint.1.pckl")
    writes = load_pickle(root / ".langgraph_checkpoint.2.pckl")
    blobs = load_pickle(root / ".langgraph_checkpoint.3.pckl")
    ops = load_pickle(root / ".langgraph_ops.pckl")
    if not isinstance(storage, dict) or not isinstance(ops, dict):
        raise ValueError("store pickles have the wrong shape")
    threads_in = ops.get("threads") or []
    if not isinstance(threads_in, list):
        raise ValueError("ops threads is not a list")
    writes_map = writes if isinstance(writes, dict) else {}
    blobs_map = blobs if isinstance(blobs, dict) else {}
    out_threads = []
    for record in threads_in:
        if not isinstance(record, dict) or not record.get("thread_id"):
            out_threads.append(
                {
                    "thread_id": "",
                    "status": "malformed",
                    "created_at": "",
                    "updated_at": "",
                    "state_updated_at": "",
                    "metadata": {},
                    "config": {},
                    "values": None,
                    "interrupts": None,
                    "error": None,
                    "checkpoints": [],
                    "pending_writes": False,
                    "messages_readable": False,
                }
            )
            continue
        thread_id = str(record["thread_id"])
        ns_map = storage.get(thread_id) or {}
        checkpoints = []
        pending_writes = False
        messages_readable = False
        if isinstance(ns_map, dict):
            for ns, ck_map in ns_map.items():
                if not isinstance(ck_map, dict):
                    continue
                for checkpoint_id, packed in ck_map.items():
                    if not isinstance(packed, tuple) or len(packed) != 3:
                        continue
                    ck_typed, meta_typed, parent = packed
                    checkpoint = serde.loads_typed(typed_pair(ck_typed))
                    metadata = serde.loads_typed(typed_pair(meta_typed))
                    channel_blobs = {}
                    versions = {}
                    if isinstance(checkpoint, dict):
                        versions = checkpoint.get("channel_versions") or {}
                    if isinstance(versions, dict):
                        for channel, version in versions.items():
                            key = (thread_id, ns, channel, version)
                            packed_blob = blobs_map.get(key)
                            if packed_blob is None:
                                continue
                            kind, data = typed_pair(packed_blob)
                            channel_blobs[str(channel)] = {
                                "version": str(version),
                                "kind": kind,
                                "data_b64": base64.b64encode(data).decode("ascii"),
                            }
                            if channel == "messages":
                                try:
                                    loaded = serde.loads_typed((kind, data))
                                    messages_readable = isinstance(loaded, list)
                                except (TypeError, ValueError, KeyError, AttributeError):
                                    messages_readable = False
                    write_key = (thread_id, ns, checkpoint_id)
                    if writes_map.get(write_key):
                        pending_writes = True
                    checkpoints.append(
                        {
                            "ns": "" if ns is None else str(ns),
                            "checkpoint_id": str(checkpoint_id),
                            "parent_checkpoint_id": None if parent is None else str(parent),
                            "checkpoint": jsonable(checkpoint),
                            "metadata": jsonable(metadata) if isinstance(metadata, dict) else {},
                            "blobs": channel_blobs,
                        }
                    )
        values = record.get("values")
        out_threads.append(
            {
                "thread_id": thread_id,
                "status": str(record.get("status") or ""),
                "created_at": iso(record.get("created_at")),
                "updated_at": iso(record.get("updated_at")),
                "state_updated_at": iso(record.get("state_updated_at")),
                "metadata": jsonable(record.get("metadata") or {}),
                "config": jsonable(record.get("config") or {}),
                "values": None if values is None else jsonable(values),
                "interrupts": None
                if record.get("interrupts") is None
                else jsonable(record.get("interrupts")),
                "error": None if record.get("error") is None else jsonable(record.get("error")),
                "checkpoints": checkpoints,
                "pending_writes": pending_writes,
                "messages_readable": messages_readable,
            }
        )
    json.dump({"threads": out_threads}, sys.stdout, separators=(",", ":"))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, TypeError, KeyError, AttributeError, ImportError, pickle.UnpicklingError) as error:
        print(f"decode failed: {error}", file=sys.stderr)
        raise SystemExit(1)
"#;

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

enum Action {
    Inspect(OsString),
    Migrate(OsString, OsString),
}

struct SourceStore {
    dir: PathBuf,
    files: Vec<SourceFile>,
}

struct SourceFile {
    name: String,
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct DecodedStore {
    threads: Vec<DecodedThread>,
}

#[derive(Deserialize)]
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
    pending_writes: bool,
    messages_readable: bool,
}

#[derive(Deserialize)]
struct DecodedCheckpoint {
    ns: String,
    checkpoint_id: String,
    parent_checkpoint_id: Option<String>,
    checkpoint: Value,
    metadata: Value,
    blobs: BTreeMap<String, DecodedBlob>,
}

#[derive(Deserialize)]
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
        [a, s, t] if a == "migrate" => Ok(Some(Action::Migrate(s.clone(), t.clone()))),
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
        Action::Inspect(source) => inspect(Path::new(&source)),
        Action::Migrate(source, target) => migrate(Path::new(&source), &uri(&target)?),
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

fn migrate(source: &Path, target: &TargetDb) -> io::Result<()> {
    let store = open_source(source)?;
    refuse_missing(&store)?;
    refuse_live(&store)?;
    require_empty_target(target)?;
    let before = hashes(&store);
    let work = WorkDir::create()?;
    copy_store(&store.dir, &work.source)?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other("SOURCE hashes changed during copy"));
    }
    refuse_live(&open_source(&store.dir)?)?;
    let decoded = decode_copy(&work)?;
    write_target(target, &decoded)?;
    if hashes(&open_source(&store.dir)?) != before {
        return Err(io::Error::other("SOURCE hashes changed during migrate"));
    }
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

fn open_source(source: &Path) -> io::Result<SourceStore> {
    let dir = resolve_store(source)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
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
        let Ok(mounts) = fs::read_to_string(base.join("mountinfo")) else {
            continue;
        };
        for line in mounts.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 5 {
                continue;
            }
            let root = unescape_mount(fields[3]);
            let point = unescape_mount(fields[4]);
            if root == store || point == store {
                return Ok(true);
            }
            if let Some(path) = &parent
                && (root == *path || point == *path)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn unescape_mount(value: &str) -> PathBuf {
    PathBuf::from(value.replace("\\040", " "))
}

fn hashes(store: &SourceStore) -> BTreeMap<String, String> {
    store
        .files
        .iter()
        .map(|file| (file.name.clone(), file.sha256.clone()))
        .collect()
}

fn copy_store(source: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            fs::copy(&path, dest.join(entry.file_name()))?;
        }
    }
    Ok(())
}

struct WorkDir {
    root: PathBuf,
    source: PathBuf,
}

impl WorkDir {
    fn create() -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!(
            "python-checkpoint-migrate-{}-{}",
            std::process::id(),
            hex(&Sha256::digest(
                format!("{:?}", std::time::SystemTime::now()).as_bytes()
            ))[..12]
                .to_owned()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let source = root.join("source");
        fs::create_dir(&source)?;
        Ok(Self { root, source })
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn python() -> OsString {
    std::env::var_os("PYTHON_CHECKPOINT_MIGRATE_PYTHON").unwrap_or_else(|| "python3".into())
}

fn decode_copy(work: &WorkDir) -> io::Result<DecodedStore> {
    let script = work.root.join("decode.py");
    fs::write(&script, DECODER)?;
    let output = Command::new(python())
        .arg(&script)
        .arg(&work.source)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            io::Error::other(format!(
                "Python decoder is required (set PYTHON_CHECKPOINT_MIGRATE_PYTHON): {error}"
            ))
        })?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "decode failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| io::Error::other(format!("decode produced invalid JSON: {error}")))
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
                reason: "pending".to_owned(),
            };
        }
        "idle" => {}
        _ => {
            return ThreadDisposition::Unsupported {
                reason: "malformed".to_owned(),
            };
        }
    }
    if thread.pending_writes {
        return ThreadDisposition::Unsupported {
            reason: "pending".to_owned(),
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
    for (key, value) in map {
        if allowed.contains(key.as_str()) || is_empty_value(value) {
            continue;
        }
        return Some(format!("unsupported key {key}"));
    }
    None
}

fn is_empty_value(value: &Value) -> bool {
    matches!(value, Value::Null)
        || matches!(value, Value::String(s) if s.is_empty())
        || matches!(value, Value::Array(a) if a.is_empty())
        || matches!(value, Value::Object(o) if o.is_empty())
}

fn require_empty_target(target: &TargetDb) -> io::Result<()> {
    require_stopped(&target.uri, "target")?;
    if !public_tables(&target.uri)?.is_empty() {
        return Err(io::Error::other(
            "target database already has tables; migrate only into an empty database",
        ));
    }
    Ok(())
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

    for thread in &decoded.threads {
        match classify(thread) {
            ThreadDisposition::Unsupported { .. } => {}
            ThreadDisposition::EmptyWritten => {
                meta.thread_put(quantum_thread(thread, true))
                    .await
                    .map_err(|error| io::Error::other(error.to_string()))?;
            }
            ThreadDisposition::MigratedReadable => {
                write_checkpoints(&saver, thread).await?;
                meta.thread_put(quantum_thread(thread, false))
                    .await
                    .map_err(|error| io::Error::other(error.to_string()))?;
            }
        }
    }
    Ok(())
}

async fn write_checkpoints(saver: &Saver, thread: &DecodedThread) -> io::Result<()> {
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

fn tool(program: &str, args: &[&str]) -> io::Result<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| io::Error::other(format!("{program} is required: {error}")))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(io::Error::other(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn psql(uri: &str, sql: &str, tuples: bool) -> io::Result<Vec<u8>> {
    let mut args = vec!["--no-psqlrc", "-v", "ON_ERROR_STOP=1", "-d", uri, "-c", sql];
    if tuples {
        args.insert(3, "-At");
    }
    tool("psql", &args)
}

fn psql_text(uri: &str, sql: &str) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&psql(uri, sql, true)?)
        .trim()
        .to_owned())
}

fn require_stopped(uri: &str, role: &str) -> io::Result<()> {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'";
    if psql_text(uri, sql)? == "0" {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{role} database has another session; stop writers first"
        )))
    }
}

fn public_tables(uri: &str) -> io::Result<Vec<String>> {
    let listed = psql_text(
        uri,
        "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename",
    )?;
    Ok(if listed.is_empty() {
        Vec::new()
    } else {
        listed.lines().map(str::to_owned).collect()
    })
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
