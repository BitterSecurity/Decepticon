//! File sealing, session recordings, and HTTP exchange evidence.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::evidence_chain::{GENESIS_PREV_HASH, record_hash, record_hmac};

const MANIFEST_NAME: &str = "chain-of-custody.jsonl";
const SEAL_FIELDS: [&str; 4] = ["path", "sha256", "size", "sealed_at"];
const MAX_BODY_CHARS: usize = 512 * 1024;
const MAX_HEADER_CHARS: usize = 64 * 1024;
const SYNTHETIC_INTERVAL_SECONDS: f64 = 0.5;

fn evidence_root(workspace: &Path) -> PathBuf {
    workspace.join("evidence")
}

fn manifest_path(root: &Path) -> PathBuf {
    root.join(MANIFEST_NAME)
}

fn files_below(root: &Path, manifest: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir).map_err(|error| error.to_string())?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if path.is_file() && path != manifest {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn file_digest(path: &Path) -> Result<(String, u64), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut chunk = [0_u8; 65_536];
    loop {
        let read = file.read(&mut chunk).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        digest.update(&chunk[..read]);
        size += read as u64;
    }
    Ok((format!("{:x}", digest.finalize()), size))
}

fn previous_hash(manifest: &Path) -> Result<String, String> {
    let mut previous = GENESIS_PREV_HASH.to_owned();
    if !manifest.exists() {
        return Ok(previous);
    }
    let reader = BufReader::new(File::open(manifest).map_err(|error| error.to_string())?);
    for line in reader.lines() {
        let line = line.map_err(|error| error.to_string())?;
        if let Ok(record) = serde_json::from_str::<Value>(&line)
            && let Some(hash) = record.get("hash").and_then(Value::as_str)
        {
            previous = hash.to_owned();
        }
    }
    Ok(previous)
}

/// Append one record per current evidence file. `sealed_at` is passed in for
/// deterministic cross-language comparison; callers may use `seal_now`.
pub fn seal_at(workspace: &Path, sealed_at: &str, key: Option<&[u8]>) -> Result<Value, String> {
    let root = evidence_root(workspace);
    if !root.is_dir() {
        return Ok(json!({"error": format!("evidence directory not found: {}", root.display())}));
    }
    let manifest = manifest_path(&root);
    let files = files_below(&root, &manifest)?;
    let mut previous = previous_hash(&manifest)?;
    let mut output = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&manifest)
        .map_err(|error| error.to_string())?;
    let mut sealed = Vec::new();
    for file in files {
        let (sha256, size) = file_digest(&file)?;
        let relative = file
            .strip_prefix(&root)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let mut record = json!({
            "path": relative,
            "sha256": sha256,
            "size": size,
            "sealed_at": sealed_at,
        });
        let hash = record_hash(&record, &previous)?;
        record["prev_hash"] = json!(previous);
        record["hash"] = json!(hash);
        record["hmac"] = json!(record_hmac(&hash, key));
        writeln!(output, "{}", record).map_err(|error| error.to_string())?;
        sealed.push(relative);
        previous = hash;
    }
    Ok(json!({
        "status": "sealed",
        "manifest": manifest.to_string_lossy(),
        "sealed": sealed.len(),
        "files": sealed,
    }))
}

pub fn seal_now(workspace: &Path, key: Option<&[u8]>) -> Result<Value, String> {
    let sealed_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    seal_at(workspace, &sealed_at, key)
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|error| json!({"error": error.to_string()}).to_string())
}

fn error_json(message: impl AsRef<str>) -> String {
    pretty(&json!({"error": message.as_ref()}))
}

fn arg_str<'a>(args: &'a Value, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn arg_i64(args: &Value, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn unix_now() -> SystemTime {
    SystemTime::now()
}

fn unix_secs() -> u64 {
    unix_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn unix_secs_f64() -> f64 {
    unix_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn bound_tool(
    name: &'static str,
    description: &'static str,
    schema: Value,
    workspace: PathBuf,
    run: fn(&Path, &Value) -> String,
) -> ToolRef {
    tool_fn(name, description, schema, move |args, _| {
        let workspace = workspace.clone();
        async move { Ok::<_, Fail>(run(&workspace, &Value::Object(args))) }
    })
    .into_ref()
}

fn workspace_override(args: &serde_json::Map<String, Value>, default_workspace: &Path) -> PathBuf {
    args.get("workspace_path")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_workspace.to_path_buf())
}

fn seal_tool(default_workspace: PathBuf, key: Option<Vec<u8>>) -> ToolRef {
    tool_fn(
        "seal_evidence",
        "Seal every evidence file into the append-only chain-of-custody manifest.",
        json!({"type":"object","properties":{"workspace_path":{"type":"string","default":""}}}),
        move |args, _| {
            let workspace = workspace_override(&args, &default_workspace);
            let key = key.clone();
            async move {
                let value = seal_now(&workspace, key.as_deref())
                    .map_err(|error| Fail::Py("OSError", error))?;
                serde_json::to_string_pretty(&value)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))
            }
        },
    )
    .into_ref()
}

fn verify_tool(default_workspace: PathBuf, key: Option<Vec<u8>>) -> ToolRef {
    tool_fn(
        "verify_evidence",
        "Verify evidence hashes, file sizes and chain-of-custody HMAC links.",
        json!({"type":"object","properties":{"workspace_path":{"type":"string","default":""}}}),
        move |args, _| {
            let workspace = workspace_override(&args, &default_workspace);
            let key = key.clone();
            async move {
                let value = verify(&workspace, key.as_deref())
                    .map_err(|error| Fail::Py("OSError", error))?;
                serde_json::to_string_pretty(&value)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))
            }
        },
    )
    .into_ref()
}

fn export_tool(workspace: PathBuf) -> ToolRef {
    bound_tool(
        "export_session_asciicast",
        "Convert a tmux pipe-pane log into an asciicast v2 recording.",
        json!({"type":"object","properties":{"session_name":{"type":"string"},"pipe_pane_log_path":{"type":"string","default":""},"title":{"type":"string","default":""}},"required":["session_name"]}),
        workspace,
        |workspace, args| {
            export_session_asciicast(
                workspace,
                arg_str(args, "session_name", ""),
                arg_str(args, "pipe_pane_log_path", ""),
                arg_str(args, "title", ""),
            )
        },
    )
}

fn capture_tool(workspace: PathBuf) -> ToolRef {
    bound_tool(
        "capture_http_exchange",
        "Capture one HTTP request and response as immutable digest-verified evidence.",
        json!({"type":"object","properties":{"url":{"type":"string"},"method":{"type":"string","default":"GET"},"request_headers_json":{"type":"string","default":"{}"},"request_body":{"type":"string","default":""},"response_status":{"type":"integer","default":0},"response_headers_json":{"type":"string","default":"{}"},"response_body":{"type":"string","default":""},"agent":{"type":"string","default":""},"objective_id":{"type":"string","default":""},"finding_id":{"type":"string","default":""},"tags":{"type":"string","default":""},"exchange_id":{"type":"string","default":""}},"required":["url"]}),
        workspace,
        capture_http_exchange,
    )
}

pub fn tools(default_workspace: PathBuf, key: Option<Vec<u8>>) -> Vec<ToolRef> {
    vec![
        export_tool(default_workspace.clone()),
        bound_tool(
            "list_session_recordings",
            "List asciicast recordings captured for the current engagement.",
            json!({"type":"object","properties":{}}),
            default_workspace.clone(),
            |workspace, _| list_session_recordings(workspace),
        ),
        seal_tool(default_workspace.clone(), key.clone()),
        verify_tool(default_workspace.clone(), key),
        capture_tool(default_workspace.clone()),
        bound_tool(
            "list_http_exchanges",
            "List captured HTTP exchanges newest first without bodies.",
            json!({"type":"object","properties":{"host":{"type":"string","default":""},"url_contains":{"type":"string","default":""},"agent":{"type":"string","default":""},"limit":{"type":"integer","default":100}}}),
            default_workspace.clone(),
            list_http_exchanges,
        ),
        bound_tool(
            "get_http_exchange",
            "Read one captured HTTP exchange by id.",
            json!({"type":"object","properties":{"exchange_id":{"type":"string"}},"required":["exchange_id"]}),
            default_workspace.clone(),
            get_http_exchange,
        ),
        bound_tool(
            "attach_finding_evidence",
            "Attach captured exchange IDs to a finding.",
            json!({"type":"object","properties":{"finding_id":{"type":"string"},"exchange_ids":{"type":"string"},"role":{"type":"string","default":"proof"},"supports":{"type":"string","default":""}},"required":["finding_id","exchange_ids"]}),
            default_workspace.clone(),
            attach_finding_evidence,
        ),
        bound_tool(
            "verify_finding_evidence",
            "Verify finding exchange IDs and verbatim quotes against captured traffic.",
            json!({"type":"object","properties":{"finding_id":{"type":"string"},"exchange_ids":{"type":"string","default":""},"quotes":{"type":"string","default":""}},"required":["finding_id"]}),
            default_workspace,
            verify_finding_evidence,
        ),
    ]
}

pub fn verify(workspace: &Path, key: Option<&[u8]>) -> Result<Value, String> {
    let root = evidence_root(workspace);
    let manifest = manifest_path(&root);
    if !manifest.exists() {
        return Ok(json!({"error": format!("manifest not found: {}", manifest.display())}));
    }
    let reader = BufReader::new(File::open(&manifest).map_err(|error| error.to_string())?);
    let mut previous = GENESIS_PREV_HASH.to_owned();
    let mut checked = 0;
    let mut drift = Vec::new();
    let mut missing = Vec::new();
    let mut chain_errors = Vec::new();
    for line in reader.lines() {
        let line = line.map_err(|error| error.to_string())?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            chain_errors.push(json!({"reason": "undecodable record", "line": checked + 1}));
            continue;
        };
        checked += 1;
        let mut core = serde_json::Map::new();
        for field in SEAL_FIELDS {
            core.insert(
                field.to_owned(),
                record.get(field).cloned().unwrap_or(Value::Null),
            );
        }
        let hash = record_hash(&Value::Object(core), &previous)?;
        let path = record.get("path").cloned().unwrap_or(Value::Null);
        if record.get("prev_hash").and_then(Value::as_str) != Some(previous.as_str())
            || record.get("hash").and_then(Value::as_str) != Some(hash.as_str())
        {
            chain_errors.push(json!({"path": path, "reason": "broken chain link"}));
        } else if let Some(key) = key.filter(|key| !key.is_empty()) {
            let expected = record_hmac(&hash, Some(key));
            let stored = record.get("hmac").and_then(Value::as_str).unwrap_or("");
            if expected.as_bytes().ct_eq(stored.as_bytes()).unwrap_u8() != 1 {
                chain_errors.push(json!({"path": path, "reason": "hmac mismatch"}));
            }
        }
        if let Some(stored) = record.get("hash").and_then(Value::as_str) {
            previous = stored.to_owned();
        }
        let relative = record.get("path").and_then(Value::as_str).unwrap_or("");
        let file = root.join(relative);
        if !file.is_file() {
            missing.push(json!(relative));
            continue;
        }
        let (sha256, size) = file_digest(&file)?;
        if record.get("sha256").and_then(Value::as_str) != Some(sha256.as_str())
            || record.get("size").and_then(Value::as_u64) != Some(size)
        {
            drift.push(json!({
                "path": path,
                "expected_sha256": record.get("sha256"),
                "actual_sha256": sha256,
                "expected_size": record.get("size"),
                "actual_size": size,
            }));
        }
    }
    Ok(json!({
        "ok": drift.is_empty() && missing.is_empty() && chain_errors.is_empty(),
        "records_checked": checked,
        "drift": drift,
        "missing": missing,
        "chain_errors": chain_errors,
    }))
}

fn ps1_marker() -> &'static Regex {
    static MARKER: OnceLock<Regex> = OnceLock::new();
    MARKER.get_or_init(|| Regex::new(r"DECEPTICON_PROMPT_END_\w+").expect("ps1 marker"))
}

fn safe_id_re() -> &'static Regex {
    static SAFE: OnceLock<Regex> = OnceLock::new();
    SAFE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$").expect("safe id"))
}

fn method_re() -> &'static Regex {
    static METHOD: OnceLock<Regex> = OnceLock::new();
    METHOD.get_or_init(|| Regex::new(r"^[A-Z0-9-]+$").expect("method"))
}

fn recordings_dir(workspace: &Path) -> PathBuf {
    workspace.join("evidence").join("recordings")
}

fn sidecar_path(log_path: &Path) -> PathBuf {
    let mut name = log_path.as_os_str().to_os_string();
    name.push(".events");
    PathBuf::from(name)
}

fn cast_manifest_path(cast_path: &Path) -> PathBuf {
    let mut name = cast_path.as_os_str().to_os_string();
    name.push(".manifest.json");
    PathBuf::from(name)
}

fn load_sidecar(log_path: &Path) -> Option<Vec<(f64, String)>> {
    let sidecar = sidecar_path(log_path);
    if !sidecar.exists() {
        return None;
    }
    let raw = fs::read_to_string(&sidecar).ok()?;
    let mut parsed = Vec::new();
    let mut base_ts = None;
    for line in raw.lines() {
        let mut parts = line.trim().splitn(2, char::is_whitespace);
        let Some(stamp) = parts.next().filter(|part| !part.is_empty()) else {
            continue;
        };
        let Ok(ts) = stamp.parse::<f64>() else {
            continue;
        };
        let kind = parts.next().unwrap_or("").to_owned();
        let base = *base_ts.get_or_insert(ts);
        parsed.push((ts - base, kind));
    }
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn segments_from_markers(content: &str) -> Vec<String> {
    ps1_marker()
        .split(content)
        .filter(|part| !part.trim().is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn collect_manifests(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // file_type() does not follow symlinks, so the walk stays in the workspace.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect_manifests(&path, found);
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".cast.manifest.json"))
        {
            found.push(path);
        }
    }
}

pub fn export_session_asciicast(
    workspace: &Path,
    session_name: &str,
    pipe_pane_log_path: &str,
    title: &str,
) -> String {
    let log_path = if pipe_pane_log_path.is_empty() {
        workspace
            .join(".tmux-logs")
            .join(format!("{session_name}.log"))
    } else {
        PathBuf::from(pipe_pane_log_path)
    };
    match export_asciicast(workspace, &log_path, session_name, title) {
        Ok(manifest) => {
            let mut body = Map::new();
            body.insert("status".into(), json!("exported"));
            if let Some(object) = manifest.as_object() {
                for (key, value) in object {
                    body.insert(key.clone(), value.clone());
                }
            }
            pretty(&Value::Object(body))
        }
        Err(error) => error_json(error),
    }
}

fn export_asciicast(
    workspace: &Path,
    log_path: &Path,
    session_name: &str,
    title: &str,
) -> Result<Value, String> {
    if !log_path.exists() {
        return Err(format!("pipe-pane log not found: {}", log_path.display()));
    }
    let bytes = fs::read(log_path)
        .map_err(|error| format!("failed to read log {}: {error}", log_path.display()))?;
    let content = String::from_utf8_lossy(&bytes).into_owned();
    let sidecar = load_sidecar(log_path);
    let mut timing_quality = if sidecar.is_some() {
        "measured"
    } else {
        "synthetic"
    };
    let mut segments = segments_from_markers(&content);
    if segments.is_empty() && !content.is_empty() {
        segments.push(content.clone());
    }
    let timestamps = asciicast_timestamps(sidecar.as_ref(), segments.len(), &mut timing_quality);
    let out_path = write_cast(workspace, session_name, title, &segments, &timestamps)?;
    write_cast_manifest(
        log_path,
        &out_path,
        session_name,
        timing_quality,
        segments.len(),
        timestamps.last().copied().unwrap_or(0.0),
        content.chars().count(),
    )
}

fn asciicast_timestamps(
    sidecar: Option<&Vec<(f64, String)>>,
    segments: usize,
    timing_quality: &mut &str,
) -> Vec<f64> {
    if let Some(sidecar) = sidecar.filter(|rows| rows.len() >= segments) {
        return sidecar.iter().take(segments).map(|row| row.0).collect();
    }
    if sidecar.is_some() {
        *timing_quality = "synthetic-fallback";
    }
    (0..segments)
        .map(|index| index as f64 * SYNTHETIC_INTERVAL_SECONDS)
        .collect()
}

fn write_cast(
    workspace: &Path,
    session_name: &str,
    title: &str,
    segments: &[String],
    timestamps: &[f64],
) -> Result<PathBuf, String> {
    let mut header = json!({
        "version": 2,
        "width": 120,
        "height": 30,
        "timestamp": unix_secs(),
        "env": {"SHELL": "/bin/bash", "TERM": "xterm-256color"},
    });
    if !title.is_empty() || !session_name.is_empty() {
        header["title"] = json!(if title.is_empty() {
            format!("Decepticon session {session_name}")
        } else {
            title.to_owned()
        });
    }
    let out_dir = recordings_dir(workspace);
    fs::create_dir_all(&out_dir).map_err(|error| error.to_string())?;
    let out_path = out_dir.join(format!("{session_name}.cast"));
    let mut cast = serde_json::to_string(&header).map_err(|error| error.to_string())?;
    cast.push('\n');
    for (ts, segment) in timestamps.iter().zip(segments.iter()) {
        let event = json!([(ts * 1000.0).round() / 1000.0, "o", segment]);
        cast.push_str(&serde_json::to_string(&event).map_err(|error| error.to_string())?);
        cast.push('\n');
    }
    fs::write(&out_path, cast).map_err(|error| error.to_string())?;
    Ok(out_path)
}

fn write_cast_manifest(
    log_path: &Path,
    out_path: &Path,
    session_name: &str,
    timing_quality: &str,
    segments: usize,
    duration: f64,
    bytes_in_log: usize,
) -> Result<Value, String> {
    let manifest = json!({
        "session_name": session_name,
        "source_log": log_path.to_string_lossy(),
        "asciicast_path": out_path.to_string_lossy(),
        "timing_quality": timing_quality,
        "segments": segments,
        "duration_seconds": (duration * 1000.0).round() / 1000.0,
        "bytes_in_log": bytes_in_log,
        "bytes_in_cast": fs::metadata(out_path).map_err(|error| error.to_string())?.len(),
    });
    fs::write(
        cast_manifest_path(out_path),
        serde_json::to_string_pretty(&manifest).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    Ok(manifest)
}

pub fn list_session_recordings(workspace: &Path) -> String {
    let dir = recordings_dir(workspace);
    if !dir.exists() {
        return pretty(&json!({"count": 0, "recordings": []}));
    }
    let mut paths = Vec::new();
    collect_manifests(&dir, &mut paths);
    paths.sort();
    let recordings: Vec<Value> = paths
        .into_iter()
        .filter_map(|path| fs::read_to_string(path).ok())
        .filter_map(|raw| serde_json::from_str(&raw).ok())
        .collect();
    pretty(&json!({"count": recordings.len(), "recordings": recordings}))
}

fn sort_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = Map::new();
            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort();
            for key in keys {
                sorted.insert(key.clone(), sort_value(&map[&key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_value).collect()),
        other => other.clone(),
    }
}

fn write_sorted(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    fs::write(
        path,
        serde_json::to_string_pretty(&sort_value(value)).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("links"),
        Uuid::new_v4().simple()
    ));
    write_sorted(&tmp, value)?;
    fs::rename(&tmp, path).map_err(|error| error.to_string())
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false)
}

fn safe_id(value: &str, label: &str, allow_empty: bool) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() && allow_empty {
        return Ok(String::new());
    }
    if !safe_id_re().is_match(value) {
        return Err(format!("{label} must be a canonical identifier"));
    }
    Ok(value.to_owned())
}

fn stringify(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

pub(crate) fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => python_number(number),
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_number(number: &serde_json::Number) -> String {
    let raw = number.to_string();
    if raw.contains('.') || raw.contains('e') || raw.contains('E') {
        python_float(number.as_f64().unwrap_or(f64::NAN))
    } else {
        raw
    }
}

pub(crate) fn python_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".into()
        } else {
            "inf".into()
        };
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value == 0.0 {
        return format!("{sign}0.0");
    }
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exp_text) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exp: i32 = exp_text.parse().unwrap_or(0);
    if !(-4..16).contains(&exp) {
        let exp_sign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{mantissa}e{exp_sign}{:02}", exp.abs());
    }
    format!("{sign}{}", python_fixed_float(mantissa, exp))
}

fn python_fixed_float(mantissa: &str, exp: i32) -> String {
    let (whole, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{frac}");
    let point = whole.len() as i32 + exp;
    if point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else if point as usize >= digits.len() {
        format!("{digits}{}.0", "0".repeat(point as usize - digits.len()))
    } else {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    }
}

pub(crate) fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if keep_in_python_repr(c) => out.push(c),
            c => push_unicode_escape(&mut out, c),
        }
    }
    out.push(quote);
    out
}

/// Python `str.isprintable()` for one character.
fn keep_in_python_repr(ch: char) -> bool {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};
    ch == ' '
        || !matches!(
            get_general_category(ch),
            Category::Control
                | Category::Format
                | Category::Surrogate
                | Category::PrivateUse
                | Category::Unassigned
                | Category::LineSeparator
                | Category::ParagraphSeparator
                | Category::SpaceSeparator
        )
}

fn push_unicode_escape(out: &mut String, ch: char) {
    let code = ch as u32;
    if code <= 0xff {
        out.push_str(&format!("\\x{code:02x}"));
    } else if code <= 0xffff {
        out.push_str(&format!("\\u{code:04x}"));
    } else {
        out.push_str(&format!("\\U{code:08x}"));
    }
}

fn parse_headers(raw: &str) -> Result<BTreeMap<String, String>, String> {
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let parsed: Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    let Some(object) = parsed.as_object() else {
        return Err("headers JSON must be an object".into());
    };
    let mut headers = BTreeMap::new();
    for (key, value) in object {
        let name = key.trim().to_owned();
        let text = stringify(value).trim().to_owned();
        if name.is_empty() || name.chars().count() > 256 || text.chars().count() > MAX_HEADER_CHARS
        {
            return Err("invalid header name or value".into());
        }
        headers.insert(name, text);
    }
    Ok(headers)
}

fn bounded_body(value: &str, label: &str) -> Result<String, String> {
    if value.chars().count() > MAX_BODY_CHARS {
        Err(format!("{label} exceeds {MAX_BODY_CHARS} characters"))
    } else {
        Ok(value.to_owned())
    }
}

fn header_text(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return String::new();
    };
    let mut keys: Vec<_> = object.keys().cloned().collect();
    keys.sort();
    keys.into_iter()
        .map(|key| format!("{key}: {}", stringify(&object[&key])))
        .collect::<Vec<_>>()
        .join("\n")
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn request_text(record: &Value) -> String {
    format!(
        "{} {}\n{}\n\n{}",
        record.get("method").and_then(Value::as_str).unwrap_or(""),
        record.get("url").and_then(Value::as_str).unwrap_or(""),
        header_text(record.get("request_headers").unwrap_or(&Value::Null)),
        record
            .get("request_body")
            .and_then(Value::as_str)
            .unwrap_or("")
    )
}

fn response_text(record: &Value) -> String {
    format!(
        "HTTP {}\n{}\n\n{}",
        record
            .get("response_status")
            .map(stringify)
            .unwrap_or_else(|| "0".into()),
        header_text(record.get("response_headers").unwrap_or(&Value::Null)),
        record
            .get("response_body")
            .and_then(Value::as_str)
            .unwrap_or("")
    )
}

fn exchange_dir(workspace: &Path) -> PathBuf {
    workspace.join("evidence").join("exchanges")
}

fn links_path(workspace: &Path) -> PathBuf {
    workspace.join("findings").join("evidence-links.json")
}

fn record_path(workspace: &Path, exchange_id: &str) -> Result<PathBuf, String> {
    Ok(exchange_dir(workspace).join(format!(
        "{}.json",
        safe_id(exchange_id, "exchange_id", false)?
    )))
}

fn validate_record(expected_id: &str, record: &Value) -> Result<Value, String> {
    let Some(object) = record.as_object() else {
        return Err("exchange record must be an object".into());
    };
    if object.get("id").and_then(Value::as_str) != Some(expected_id) {
        return Err(format!("exchange {expected_id} has a mismatched identity"));
    }
    for key in ["method", "url"] {
        if object
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .is_none()
        {
            return Err(format!("exchange {expected_id} is missing {key}"));
        }
    }
    if object.get("request_sha256").and_then(Value::as_str)
        != Some(digest(&request_text(record)).as_str())
    {
        return Err(format!(
            "exchange {expected_id} request digest does not match"
        ));
    }
    if object.get("response_sha256").and_then(Value::as_str)
        != Some(digest(&response_text(record)).as_str())
    {
        return Err(format!(
            "exchange {expected_id} response digest does not match"
        ));
    }
    Ok(record.clone())
}

fn load_record(workspace: &Path, exchange_id: &str) -> Result<Value, String> {
    let path = record_path(workspace, exchange_id)?;
    if !regular_file(&path) {
        return Err(format!("exchange not found: {exchange_id}"));
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| format!("exchange {exchange_id} is unreadable: {error}"))?;
    let record: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("exchange {exchange_id} is unreadable: {error}"))?;
    validate_record(exchange_id, &record)
}

fn load_links(workspace: &Path) -> Result<Value, String> {
    let path = links_path(workspace);
    if !path.exists() {
        return Ok(json!({"findings": {}}));
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| format!("evidence links are unreadable: {error}"))?;
    let mut loaded: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("evidence links are unreadable: {error}"))?;
    if !loaded.is_object() || !loaded.get("findings").unwrap_or(&json!({})).is_object() {
        return Err("evidence links are malformed".into());
    }
    if loaded.get("findings").is_none() {
        loaded["findings"] = json!({});
    }
    Ok(loaded)
}

fn attach(
    workspace: &Path,
    finding_id: &str,
    exchange_ids: Vec<String>,
    role: &str,
    supports: &str,
) -> Result<Value, String> {
    let finding_id = safe_id(finding_id, "finding_id", false)?;
    if exchange_ids.is_empty() {
        return Err("exchange_ids is required".into());
    }
    let mut cleaned = Vec::new();
    for item in exchange_ids {
        let id = safe_id(&item, "exchange_id", false)?;
        if !cleaned.contains(&id) {
            cleaned.push(id);
        }
    }
    for exchange_id in &cleaned {
        load_record(workspace, exchange_id)?;
    }
    let mut links = load_links(workspace)?;
    let snapshot = upsert_finding_link(&mut links, &finding_id, &cleaned, role, supports)?;
    write_json_atomic(&links_path(workspace), &links)?;
    Ok(json!({"attached": true, "finding_id": finding_id, "link": snapshot}))
}

fn upsert_finding_link(
    links: &mut Value,
    finding_id: &str,
    cleaned: &[String],
    role: &str,
    supports: &str,
) -> Result<Value, String> {
    let findings = links["findings"]
        .as_object_mut()
        .ok_or_else(|| "evidence links are malformed".to_string())?;
    let link = findings.entry(finding_id.to_owned()).or_insert_with(
        || json!({"finding_id": finding_id, "exchange_ids": [], "attachments": []}),
    );
    if !link.is_object() {
        return Err("evidence links are malformed".into());
    }
    let mut existing: Vec<String> = link
        .get("exchange_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(ToOwned::to_owned))
        .collect();
    for exchange_id in cleaned {
        if !existing.contains(exchange_id) {
            existing.push(exchange_id.clone());
        }
    }
    link["exchange_ids"] = json!(existing);
    if !link.get("attachments").is_some_and(Value::is_array) {
        link["attachments"] = json!([]);
    }
    link["attachments"]
        .as_array_mut()
        .expect("attachments")
        .push(json!({
            "exchange_ids": cleaned,
            "role": if role.trim().is_empty() { "proof" } else { role.trim() },
            "supports": supports.trim(),
            "attached_at": unix_secs_f64(),
        }));
    Ok(link.clone())
}

fn host_of(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .to_lowercase()
}

fn capture_http_exchange(workspace: &Path, args: &Value) -> String {
    match capture_exchange(workspace, args) {
        Ok(value) => pretty(&value),
        Err(error) => error_json(error),
    }
}

fn capture_exchange(workspace: &Path, args: &Value) -> Result<Value, String> {
    let parsed = parse_capture_args(args)?;
    let path = record_path(workspace, &parsed.exchange_id)?;
    if path.exists() {
        return Err(format!("exchange already exists: {}", parsed.exchange_id));
    }
    let record = build_exchange_record(&parsed);
    write_exchange_record(&path, &record, &parsed.exchange_id)?;
    let mut result = json!({"captured": true, "exchange": record});
    if !parsed.finding_id.is_empty() {
        result["finding"] = attach(
            workspace,
            &parsed.finding_id,
            vec![parsed.exchange_id],
            "proof",
            "",
        )?;
    }
    Ok(result)
}

struct CaptureArgs {
    url: String,
    method: String,
    request_headers: BTreeMap<String, String>,
    response_headers: BTreeMap<String, String>,
    request_body: String,
    response_body: String,
    response_status: i64,
    agent: String,
    objective_id: String,
    finding_id: String,
    tags: Vec<String>,
    exchange_id: String,
}

fn parse_capture_args(args: &Value) -> Result<CaptureArgs, String> {
    let url = arg_str(args, "url", "").trim().to_owned();
    if url.is_empty() || url.chars().count() > 8000 {
        return Err("url is required and must be at most 8000 characters".into());
    }
    let method = arg_str(args, "method", "GET").trim().to_ascii_uppercase();
    if method.is_empty() || method.chars().count() > 16 || !method_re().is_match(&method) {
        return Err("method must be a short HTTP token".into());
    }
    let response_status = arg_i64(args, "response_status", 0);
    if !(0..=999).contains(&response_status) {
        return Err("response_status must be between 0 and 999".into());
    }
    let mut exchange_id = safe_id(arg_str(args, "exchange_id", ""), "exchange_id", true)?;
    if exchange_id.is_empty() {
        exchange_id = format!(
            "x-{}-{}",
            unix_secs(),
            &Uuid::new_v4().simple().to_string()[..6]
        );
    }
    Ok(CaptureArgs {
        url,
        method,
        request_headers: parse_headers(arg_str(args, "request_headers_json", "{}"))?,
        response_headers: parse_headers(arg_str(args, "response_headers_json", "{}"))?,
        request_body: bounded_body(arg_str(args, "request_body", ""), "request_body")?,
        response_body: bounded_body(arg_str(args, "response_body", ""), "response_body")?,
        response_status,
        agent: arg_str(args, "agent", "")
            .trim()
            .chars()
            .take(120)
            .collect(),
        objective_id: arg_str(args, "objective_id", "")
            .trim()
            .chars()
            .take(120)
            .collect(),
        finding_id: safe_id(arg_str(args, "finding_id", ""), "finding_id", true)?,
        tags: arg_str(args, "tags", "")
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .take(32)
            .map(ToOwned::to_owned)
            .collect(),
        exchange_id,
    })
}

fn build_exchange_record(parsed: &CaptureArgs) -> Value {
    let mut record = json!({
        "id": parsed.exchange_id,
        "method": parsed.method,
        "url": parsed.url,
        "host": host_of(&parsed.url),
        "request_headers": parsed.request_headers,
        "request_body": parsed.request_body,
        "response_status": parsed.response_status,
        "response_headers": parsed.response_headers,
        "response_body": parsed.response_body,
        "agent": parsed.agent,
        "objective_id": parsed.objective_id,
        "finding_id": parsed.finding_id,
        "tags": parsed.tags,
        "captured_at": unix_secs_f64(),
    });
    record["request_sha256"] = json!(digest(&request_text(&record)));
    record["response_sha256"] = json!(digest(&response_text(&record)));
    record
}

fn write_exchange_record(path: &Path, record: &Value, exchange_id: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            if path.exists() {
                format!("exchange already exists: {exchange_id}")
            } else {
                error.to_string()
            }
        })?;
    file.write_all(
        serde_json::to_string_pretty(&sort_value(record))
            .map_err(|error| error.to_string())?
            .as_bytes(),
    )
    .map_err(|error| error.to_string())
}

fn list_http_exchanges(workspace: &Path, args: &Value) -> String {
    let directory = exchange_dir(workspace);
    if !directory.is_dir() {
        return pretty(&json!({"total": 0, "exchanges": []}));
    }
    let host = arg_str(args, "host", "");
    let url_contains = arg_str(args, "url_contains", "");
    let agent = arg_str(args, "agent", "");
    let limit = arg_i64(args, "limit", 100);
    let mut records = Vec::new();
    let mut invalid = Vec::new();
    let mut paths: Vec<_> = fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        if !regular_file(&path) {
            continue;
        }
        let Some(exchange_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !safe_id_re().is_match(exchange_id) {
            continue;
        }
        match load_record(workspace, exchange_id) {
            Ok(record) if exchange_matches(&record, host, url_contains, agent) => {
                records.push(record);
            }
            Ok(_) => {}
            Err(_) => invalid.push(exchange_id.to_owned()),
        }
    }
    pretty(&summarize_exchanges(records, invalid, limit))
}

fn exchange_matches(record: &Value, host: &str, url_contains: &str, agent: &str) -> bool {
    if !host.is_empty()
        && record.get("host").and_then(Value::as_str) != Some(host.to_lowercase().as_str())
    {
        return false;
    }
    if !url_contains.is_empty()
        && !record
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains(url_contains)
    {
        return false;
    }
    agent.is_empty() || record.get("agent").and_then(Value::as_str) == Some(agent)
}

fn summarize_exchanges(mut records: Vec<Value>, invalid: Vec<String>, limit: i64) -> Value {
    records.sort_by(|left, right| {
        right
            .get("captured_at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .partial_cmp(
                &left
                    .get("captured_at")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            )
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    records.truncate(limit.clamp(1, 500) as usize);
    json!({
        "total": records.len(),
        "invalid": invalid,
        "exchanges": records.iter().map(|record| json!({
            "id": record.get("id"),
            "method": record.get("method"),
            "url": record.get("url"),
            "host": record.get("host"),
            "response_status": record.get("response_status"),
            "agent": record.get("agent"),
            "finding_id": record.get("finding_id"),
            "tags": record.get("tags"),
            "captured_at": record.get("captured_at"),
            "request_sha256": record.get("request_sha256"),
            "response_sha256": record.get("response_sha256"),
        })).collect::<Vec<_>>(),
    })
}

fn get_http_exchange(workspace: &Path, args: &Value) -> String {
    match load_record(workspace, arg_str(args, "exchange_id", "")) {
        Ok(record) => pretty(&json!({"exchange": record})),
        Err(error) => error_json(error),
    }
}

fn attach_finding_evidence(workspace: &Path, args: &Value) -> String {
    let ids = arg_str(args, "exchange_ids", "")
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    match attach(
        workspace,
        arg_str(args, "finding_id", ""),
        ids,
        arg_str(args, "role", "proof"),
        arg_str(args, "supports", ""),
    ) {
        Ok(value) => pretty(&value),
        Err(error) => error_json(error),
    }
}

fn verify_finding_evidence(workspace: &Path, args: &Value) -> String {
    match verify_finding(workspace, args) {
        Ok(value) => pretty(&value),
        Err(error) => error_json(error),
    }
}

fn unique_ids(items: Vec<String>) -> Vec<String> {
    let mut unique = Vec::new();
    for item in items {
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    unique
}

fn requested_exchange_ids(
    workspace: &Path,
    args: &Value,
    finding_id: &str,
) -> Result<Vec<String>, String> {
    let mut requested: Vec<String> = arg_str(args, "exchange_ids", "")
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if requested.is_empty() {
        requested = load_links(workspace)?["findings"]
            .get(finding_id)
            .and_then(|link| link.get("exchange_ids"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(ToOwned::to_owned))
            .collect();
    }
    Ok(unique_ids(requested))
}

fn push_record_corpus(corpus: &mut Vec<String>, record: &Value) {
    corpus.push(
        record
            .get("request_body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    );
    corpus.push(
        record
            .get("response_body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    );
    corpus.push(request_text(record));
    corpus.push(response_text(record));
}

fn classify_exchange(
    workspace: &Path,
    exchange_id: &str,
    corpus: &mut Vec<String>,
    missing: &mut Vec<String>,
    tampered: &mut Vec<String>,
) -> Result<(), String> {
    match load_record(workspace, exchange_id) {
        Ok(record) => push_record_corpus(corpus, &record),
        Err(error) => {
            if error.contains("canonical identifier") {
                return Err(error);
            }
            if record_path(workspace, exchange_id)?.exists() {
                tampered.push(exchange_id.to_owned());
            } else {
                missing.push(exchange_id.to_owned());
            }
        }
    }
    Ok(())
}

fn verify_finding(workspace: &Path, args: &Value) -> Result<Value, String> {
    let finding_id = safe_id(arg_str(args, "finding_id", ""), "finding_id", false)?;
    let unique = requested_exchange_ids(workspace, args, &finding_id)?;
    let quotes: Vec<String> = arg_str(args, "quotes", "")
        .split('\n')
        .filter(|item| !item.trim().is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let mut missing_exchanges = Vec::new();
    let mut tampered_exchanges = Vec::new();
    let mut corpus = Vec::new();
    for exchange_id in &unique {
        classify_exchange(
            workspace,
            exchange_id,
            &mut corpus,
            &mut missing_exchanges,
            &mut tampered_exchanges,
        )?;
    }
    let missing_quotes: Vec<String> = quotes
        .iter()
        .filter(|quote| !corpus.iter().any(|text| text.contains(quote.as_str())))
        .cloned()
        .collect();
    let verified = !unique.is_empty()
        && !quotes.is_empty()
        && missing_exchanges.is_empty()
        && tampered_exchanges.is_empty()
        && missing_quotes.is_empty();
    Ok(json!({
        "verified": verified,
        "finding_id": finding_id,
        "exchange_ids": unique,
        "checked_exchanges": unique.len() - missing_exchanges.len() - tampered_exchanges.len(),
        "missing_exchanges": missing_exchanges,
        "tampered_exchanges": tampered_exchanges,
        "quotes_checked": quotes.len(),
        "missing_quotes": missing_quotes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEALED_AT: &str = "2026-12-02T00:00:00+00:00";

    fn seed(workspace: &Path) -> PathBuf {
        let root = workspace.join("evidence");
        fs::create_dir_all(root.join("captures")).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("captures/b.bin"), b"\x00\x01\x02beta").unwrap();
        root
    }

    #[test]
    fn seal_verify_append_and_detect_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = seed(temp.path());
        let result = seal_at(temp.path(), SEALED_AT, Some(b"secret-key")).unwrap();
        assert_eq!(result["status"], "sealed");
        assert_eq!(result["files"], json!(["a.txt", "captures/b.bin"]));
        let manifest = root.join(MANIFEST_NAME);
        let lines = fs::read_to_string(&manifest).unwrap();
        let records: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records[0]["prev_hash"], GENESIS_PREV_HASH);
        assert_eq!(
            records[0]["hash"],
            "934e16c6f30f57554c0505b3f2467e0c988adab4b0def0b70e0106b4bf2a3cab"
        );
        assert_eq!(
            records[0]["hmac"],
            "7fe1d12b4ec3a670cec0fc03a97fa867356f9da72fbaef4126397a910bdb6e8e"
        );
        assert_eq!(records[1]["prev_hash"], records[0]["hash"]);
        let verified = verify(temp.path(), Some(b"secret-key")).unwrap();
        assert_eq!(verified["ok"], true);
        assert_eq!(verified["records_checked"], 2);

        seal_at(temp.path(), SEALED_AT, Some(b"secret-key")).unwrap();
        let lines = fs::read_to_string(&manifest).unwrap();
        let records: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 4);
        assert_eq!(records[2]["prev_hash"], records[1]["hash"]);

        fs::write(root.join("a.txt"), b"TAMPERED").unwrap();
        fs::remove_file(root.join("captures/b.bin")).unwrap();
        let verified = verify(temp.path(), Some(b"secret-key")).unwrap();
        assert_eq!(verified["ok"], false);
        assert_eq!(verified["drift"][0]["path"], "a.txt");
        assert_eq!(verified["missing"][0], "captures/b.bin");
    }

    #[test]
    fn detects_broken_hash_and_hmac_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = seed(temp.path());
        seal_at(temp.path(), SEALED_AT, Some(b"secret-key")).unwrap();
        let manifest = root.join(MANIFEST_NAME);
        let lines = fs::read_to_string(&manifest).unwrap();
        let mut records: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        records[0]["hmac"] = json!("wrong");
        fs::write(
            &manifest,
            records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let verified = verify(temp.path(), Some(b"secret-key")).unwrap();
        assert_eq!(verified["chain_errors"][0]["reason"], "hmac mismatch");

        records[0]["sha256"] = json!("0".repeat(64));
        fs::write(
            &manifest,
            records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let verified = verify(temp.path(), Some(b"secret-key")).unwrap();
        assert_eq!(verified["chain_errors"][0]["reason"], "broken chain link");
    }

    #[test]
    fn missing_paths_match_python_error_shape() {
        let temp = tempfile::tempdir().unwrap();
        assert!(
            seal_at(temp.path(), SEALED_AT, None)
                .unwrap()
                .get("error")
                .is_some()
        );
        assert!(verify(temp.path(), None).unwrap().get("error").is_some());
    }

    fn parse(raw: String) -> Value {
        serde_json::from_str(&raw).unwrap()
    }

    fn capture(workspace: &Path, extra: Value) -> Value {
        let mut payload = json!({
            "url": "https://api.example.com/orders/1",
            "method": "GET",
            "response_status": 200,
            "response_body": "{\"owner\":\"victim\",\"order\":42}",
            "finding_id": "FIND-001",
        });
        if let (Some(base), Some(more)) = (payload.as_object_mut(), extra.as_object()) {
            for (key, value) in more {
                base.insert(key.clone(), value.clone());
            }
        }
        parse(capture_http_exchange(workspace, &payload))
    }

    #[test]
    fn exports_existing_evidence_tool_names() {
        let tools = tools(PathBuf::from("/workspace"), None);
        let names: Vec<_> = tools.iter().map(|tool| tool.name()).collect();
        assert_eq!(
            names,
            [
                "export_session_asciicast",
                "list_session_recordings",
                "seal_evidence",
                "verify_evidence",
                "capture_http_exchange",
                "list_http_exchanges",
                "get_http_exchange",
                "attach_finding_evidence",
                "verify_finding_evidence",
            ]
        );
    }

    #[test]
    fn export_and_list_session_recordings() {
        let temp = tempfile::tempdir().unwrap();
        let log = temp.path().join("cmd.log");
        fs::write(
            &log,
            "first\nDECEPTICON_PROMPT_END_xx\nsecond\nDECEPTICON_PROMPT_END_xx\n",
        )
        .unwrap();
        let exported = parse(export_session_asciicast(
            temp.path(),
            "sess",
            log.to_str().unwrap(),
            "My Title",
        ));
        assert_eq!(exported["status"], "exported");
        assert_eq!(exported["session_name"], "sess");
        assert_eq!(exported["segments"], 2);
        let cast = temp.path().join("evidence/recordings/sess.cast");
        assert!(cast.is_file());
        assert!(
            temp.path()
                .join("evidence/recordings/sess.cast.manifest.json")
                .is_file()
        );
        let listed = parse(list_session_recordings(temp.path()));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["recordings"][0]["session_name"], "sess");
    }

    #[test]
    fn export_uses_tmux_fallback_and_reports_missing_log() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join(".tmux-logs")).unwrap();
        fs::write(
            temp.path().join(".tmux-logs/fb.log"),
            "output\nDECEPTICON_PROMPT_END_xx\nmore\nDECEPTICON_PROMPT_END_xx\n",
        )
        .unwrap();
        let exported = parse(export_session_asciicast(temp.path(), "fb", "", ""));
        assert_eq!(exported["status"], "exported");
        let missing = parse(export_session_asciicast(temp.path(), "missing", "", ""));
        assert!(
            missing["error"]
                .as_str()
                .unwrap()
                .contains("pipe-pane log not found")
        );
        assert!(missing.get("status").is_none());
    }

    #[test]
    fn list_session_recordings_empty_when_absent() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            parse(list_session_recordings(temp.path())),
            json!({"count": 0, "recordings": []})
        );
    }

    #[test]
    fn measured_sidecar_timing_sets_duration() {
        let temp = tempfile::tempdir().unwrap();
        let log = temp.path().join("m.log");
        fs::write(
            &log,
            "first\nDECEPTICON_PROMPT_END_xx\nsecond\nDECEPTICON_PROMPT_END_xx\n",
        )
        .unwrap();
        fs::write(
            temp.path().join("m.log.events"),
            "1000.0 dispatched\n1003.5 dispatched\n",
        )
        .unwrap();
        let exported = parse(export_session_asciicast(
            temp.path(),
            "m",
            log.to_str().unwrap(),
            "",
        ));
        assert_eq!(exported["timing_quality"], "measured");
        assert_eq!(exported["duration_seconds"], 3.5);
    }

    #[test]
    fn capture_round_trip_list_and_get() {
        let temp = tempfile::tempdir().unwrap();
        let captured = capture(temp.path(), json!({"exchange_id": "x-100"}));
        assert_eq!(captured["captured"], true);
        assert_eq!(captured["finding"]["attached"], true);
        assert_eq!(captured["exchange"]["id"], "x-100");
        assert_eq!(
            captured["exchange"]["request_sha256"],
            "fdab2598251ddf28ddd65a252176355be76f6dda970f56de2958ed539380721f"
        );
        assert_eq!(
            captured["exchange"]["response_sha256"],
            "b6e04d0762cb6547e9468651f79796a51c341f087aaa2dcb91b1fd54d02a1bd9"
        );
        let fetched = parse(get_http_exchange(
            temp.path(),
            &json!({"exchange_id": "x-100"}),
        ));
        assert_eq!(
            fetched["exchange"]["response_body"],
            "{\"owner\":\"victim\",\"order\":42}"
        );
        let listed = parse(list_http_exchanges(
            temp.path(),
            &json!({"host": "api.example.com"}),
        ));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["exchanges"][0]["id"], "x-100");
        assert!(listed["exchanges"][0].get("response_body").is_none());
    }

    #[test]
    fn duplicate_exchange_id_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            capture(temp.path(), json!({"exchange_id": "x-dup"}))["captured"],
            true
        );
        assert_eq!(
            capture(temp.path(), json!({"exchange_id": "x-dup"}))["error"],
            "exchange already exists: x-dup"
        );
    }

    #[test]
    fn verify_quotes_and_tamper_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        capture(temp.path(), json!({"exchange_id": "x-200"}));
        let verified = parse(verify_finding_evidence(
            temp.path(),
            &json!({"finding_id": "FIND-001", "quotes": "\"owner\":\"victim\""}),
        ));
        assert_eq!(verified["verified"], true);
        let failed = parse(verify_finding_evidence(
            temp.path(),
            &json!({"finding_id": "FIND-001", "quotes": "owner is definitely victim"}),
        ));
        assert_eq!(failed["verified"], false);
        assert_eq!(
            failed["missing_quotes"],
            json!(["owner is definitely victim"])
        );

        capture(
            temp.path(),
            json!({"exchange_id": "x-300", "finding_id": "FIND-003"}),
        );
        let path = temp.path().join("evidence/exchanges/x-300.json");
        let mut record: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        record["response_body"] = json!("{\"owner\":\"admin\"}");
        fs::write(&path, record.to_string()).unwrap();
        let tampered = parse(verify_finding_evidence(
            temp.path(),
            &json!({"finding_id": "FIND-003", "quotes": "{\"owner\":\"admin\"}"}),
        ));
        assert_eq!(tampered["verified"], false);
        assert_eq!(tampered["tampered_exchanges"], json!(["x-300"]));
    }

    #[test]
    fn loads_python_written_exchange_record() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("evidence/exchanges");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("x-100.json"),
            r#"{
  "agent": "",
  "captured_at": 1798297930.1839828,
  "finding_id": "FIND-001",
  "host": "api.example.com",
  "id": "x-100",
  "method": "GET",
  "objective_id": "",
  "request_body": "",
  "request_headers": {},
  "request_sha256": "fdab2598251ddf28ddd65a252176355be76f6dda970f56de2958ed539380721f",
  "response_body": "{\"owner\":\"victim\",\"order\":42}",
  "response_headers": {},
  "response_sha256": "b6e04d0762cb6547e9468651f79796a51c341f087aaa2dcb91b1fd54d02a1bd9",
  "response_status": 200,
  "tags": [],
  "url": "https://api.example.com/orders/1"
}"#,
        )
        .unwrap();
        let fetched = parse(get_http_exchange(
            temp.path(),
            &json!({"exchange_id": "x-100"}),
        ));
        assert_eq!(fetched["exchange"]["id"], "x-100");
        assert_eq!(
            fetched["exchange"]["response_body"],
            "{\"owner\":\"victim\",\"order\":42}"
        );
    }

    #[test]
    fn header_stringify_and_sorted_digest_match_python() {
        let temp = tempfile::tempdir().unwrap();
        let captured = capture(
            temp.path(),
            json!({
                "exchange_id": "x-hdr",
                "finding_id": "",
                "request_headers_json": "{\"B\":2,\"A\":1,\"flag\":true,\"empty\":null}",
            }),
        );
        assert_eq!(captured["captured"], true);
        assert_eq!(captured["exchange"]["request_headers"]["flag"], "True");
        assert_eq!(captured["exchange"]["request_headers"]["empty"], "None");
        assert_eq!(captured["exchange"]["request_headers"]["A"], "1");
        assert_eq!(
            captured["exchange"]["request_sha256"],
            "81732e0b0ffed8e830b6ebadf956fb57d351741e3b9be8e918beb958c8377972"
        );
        let fetched = parse(get_http_exchange(
            temp.path(),
            &json!({"exchange_id": "x-hdr"}),
        ));
        assert_eq!(fetched["exchange"]["id"], "x-hdr");
    }

    #[test]
    fn nested_header_values_stringify_like_python_str() {
        let temp = tempfile::tempdir().unwrap();
        let captured = capture(
            temp.path(),
            json!({
                "url": "https://api.example.com/orders/2",
                "exchange_id": "x-nested",
                "finding_id": "",
                "request_headers_json": "{\"X-List\":[1,2],\"X-Obj\":{\"a\":1},\"X-Float\":1.0}",
            }),
        );
        assert_eq!(captured["captured"], true);
        assert_eq!(captured["exchange"]["request_headers"]["X-List"], "[1, 2]");
        assert_eq!(captured["exchange"]["request_headers"]["X-Obj"], "{'a': 1}");
        assert_eq!(captured["exchange"]["request_headers"]["X-Float"], "1.0");
        assert_eq!(
            captured["exchange"]["request_sha256"],
            "b27e5232bfb15f6a6195a3dbbf359560806a7a1c0bede4b5054f086f6a393804"
        );
        let fetched = parse(get_http_exchange(
            temp.path(),
            &json!({"exchange_id": "x-nested"}),
        ));
        assert_eq!(fetched["exchange"]["id"], "x-nested");
    }

    #[test]
    fn host_split_matches_python_once_and_lower() {
        let temp = tempfile::tempdir().unwrap();
        let captured = capture(
            temp.path(),
            json!({
                "exchange_id": "x-host",
                "finding_id": "",
                "url": "https://user@Host.Example:8443/path",
            }),
        );
        assert_eq!(captured["exchange"]["host"], "user@host.example:8443");
        let listed = parse(list_http_exchanges(
            temp.path(),
            &json!({"host": "USER@HOST.EXAMPLE:8443"}),
        ));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["exchanges"][0]["id"], "x-host");
    }

    #[test]
    fn list_missing_dir_and_zero_limit_match_python() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            parse(list_http_exchanges(temp.path(), &json!({}))),
            json!({"total": 0, "exchanges": []})
        );
        capture(temp.path(), json!({"exchange_id": "x-lim"}));
        let listed = parse(list_http_exchanges(temp.path(), &json!({"limit": 0})));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["invalid"], json!([]));
    }

    #[test]
    fn verify_without_quotes_is_not_verified() {
        let temp = tempfile::tempdir().unwrap();
        capture(temp.path(), json!({"exchange_id": "x-nq"}));
        let verified = parse(verify_finding_evidence(
            temp.path(),
            &json!({"finding_id": "FIND-001"}),
        ));
        assert_eq!(verified["verified"], false);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_exchange_is_missing_on_get_and_tampered_on_verify() {
        let temp = tempfile::tempdir().unwrap();
        capture(temp.path(), json!({"exchange_id": "x-real"}));
        let link = temp.path().join("evidence/exchanges/x-link.json");
        std::os::unix::fs::symlink(temp.path().join("evidence/exchanges/x-real.json"), &link)
            .unwrap();
        let fetched = parse(get_http_exchange(
            temp.path(),
            &json!({"exchange_id": "x-link"}),
        ));
        assert_eq!(fetched["error"], "exchange not found: x-link");
        let verified = parse(verify_finding_evidence(
            temp.path(),
            &json!({
                "finding_id": "FIND-001",
                "exchange_ids": "x-link",
                "quotes": "\"owner\":\"victim\""
            }),
        ));
        assert_eq!(verified["verified"], false);
        assert_eq!(verified["tampered_exchanges"], json!(["x-link"]));
    }

    #[test]
    fn attach_rejects_missing_exchange() {
        let temp = tempfile::tempdir().unwrap();
        let result = parse(attach_finding_evidence(
            temp.path(),
            &json!({"finding_id": "FIND-002", "exchange_ids": "x-missing"}),
        ));
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("exchange not found")
        );
    }

    #[test]
    fn attach_rejects_non_object_link_entry() {
        let temp = tempfile::tempdir().unwrap();
        capture(temp.path(), json!({"exchange_id": "x-bad"}));
        std::fs::create_dir_all(temp.path().join("findings")).unwrap();
        std::fs::write(links_path(temp.path()), r#"{"findings":{"FIND-003":"x"}}"#).unwrap();
        let result = parse(attach_finding_evidence(
            temp.path(),
            &json!({"finding_id": "FIND-003", "exchange_ids": "x-bad"}),
        ));
        assert_eq!(result["error"], "evidence links are malformed");
    }

    #[cfg(unix)]
    #[test]
    fn manifest_walk_skips_directory_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("a.cast.manifest.json"), "{}").unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join("out")).unwrap();
        let mut found = Vec::new();
        collect_manifests(temp.path(), &mut found);
        assert!(found.is_empty(), "{found:?}");
    }
}
