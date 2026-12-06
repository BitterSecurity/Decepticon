//! File sealing and verification compatible with the Python evidence manifest.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::evidence_chain::{GENESIS_PREV_HASH, record_hash, record_hmac};

const MANIFEST_NAME: &str = "chain-of-custody.jsonl";
const SEAL_FIELDS: [&str; 4] = ["path", "sha256", "size", "sealed_at"];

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

pub fn tools(default_workspace: PathBuf, key: Option<Vec<u8>>) -> Vec<ToolRef> {
    let seal_workspace = default_workspace.clone();
    let seal_key = key.clone();
    let seal = tool_fn(
        "seal_evidence",
        "Seal every evidence file into the append-only chain-of-custody manifest.",
        json!({"type":"object","properties":{"workspace_path":{"type":"string","default":""}}}),
        move |args, _| {
            let workspace = args
                .get("workspace_path")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| seal_workspace.clone());
            let key = seal_key.clone();
            async move {
                let value = seal_now(&workspace, key.as_deref())
                    .map_err(|error| Fail::Py("OSError", error))?;
                serde_json::to_string_pretty(&value)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))
            }
        },
    )
    .into_ref();
    let check = tool_fn(
        "verify_evidence",
        "Verify evidence hashes, file sizes and chain-of-custody HMAC links.",
        json!({"type":"object","properties":{"workspace_path":{"type":"string","default":""}}}),
        move |args, _| {
            let workspace = args
                .get("workspace_path")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| default_workspace.clone());
            let key = key.clone();
            async move {
                let value = verify(&workspace, key.as_deref())
                    .map_err(|error| Fail::Py("OSError", error))?;
                serde_json::to_string_pretty(&value)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))
            }
        },
    )
    .into_ref();
    vec![seal, check]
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

    #[test]
    fn exports_existing_evidence_tool_names() {
        let tools = tools(PathBuf::from("/workspace"), None);
        let names: Vec<_> = tools.iter().map(|tool| tool.name()).collect();
        assert_eq!(names, ["seal_evidence", "verify_evidence"]);
    }
}
