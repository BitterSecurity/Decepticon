//! Engagement ZIP export and import.
//!
//! Python also tries to add `kg_snapshot.cypher`, but `_state.py` has no
//! `get_graph`, so its bundles never hold one and neither do these.

pub(crate) mod reader;
pub(crate) mod writer;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Local, Utc};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

use super::export::{ExportError, Json, decode_utf8, dump, mkdir_p, parse_json};
use crate::python_call::Args;
use crate::python_tool::{UNBOUND, error_json, now_seconds, pretty, python_error};
use reader::Archive;
use writer::{Member, WriteError, Writer};

const EXPORT_DOC: &str = "Export the complete engagement as a portable ZIP bundle.\n\nWHEN TO USE: At the end of an engagement, or when the operator requests\na deliverable package. Bundles workspace files, evidence chain, KG\nsnapshot, and engagement metadata.\n\nThe ZIP contains:\n- workspace/ — all files from the engagement workspace\n- evidence/ — asciicast recordings and chain-of-custody manifest\n- kg_snapshot.cypher — Neo4j Cypher export of the engagement's attack graph\n- metadata.json — engagement metadata (slug, timestamps, agent versions)\n- plan/ — RoE, CONOPS, OPPLAN, threat profile documents\n\nArgs:\n    output_path: Where to write the ZIP. Defaults to workspace/export/<slug>-<timestamp>.zip\n\nReturns:\n    JSON with the export path, file count, and total size.";
const IMPORT_DOC: &str = "Import a previously exported engagement ZIP bundle.\n\nWHEN TO USE: To replay or continue a previous engagement, or to\nreview a colleague's engagement findings.\n\nArgs:\n    zip_path: Path to the engagement ZIP file.\n    target_workspace: Where to extract. Defaults to /workspace/imported/<slug>";
/// Unix mode bits of the metadata entry, `?rw-------`.
const METADATA_MODE: u32 = 0o600;

fn failure(kind: &'static str, message: impl Into<String>) -> ExportError {
    ExportError {
        kind,
        message: message.into(),
    }
}

struct Exporter {
    writer: Writer,
    /// The bundle itself, when it is written inside the workspace.
    output: Option<PathBuf>,
    file_count: u64,
    total_bytes: u64,
}

impl Exporter {
    /// Adds the files of `dir` and then its subdirectories, as `os.walk` does:
    /// unreadable directories are skipped and linked ones are not entered.
    fn add_directory(&mut self, dir: &Path, name: &str) -> Result<(), ExportError> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Ok(());
        };
        let mut subdirectories = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(entry_name) = entry.file_name().into_string() else {
                return Err(failure("UnicodeEncodeError", "surrogates not allowed"));
            };
            let entry_name = format!("{name}/{entry_name}");
            if !path.is_dir() {
                self.add_file(&path, &entry_name)?;
            } else if !entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                subdirectories.push((path, entry_name));
            }
        }
        for (path, entry_name) in subdirectories {
            // Python skips every top-level directory that starts with "export".
            if !entry_name.starts_with("workspace/export") {
                self.add_directory(&path, &entry_name)?;
            }
        }
        Ok(())
    }

    fn add_file(&mut self, path: &Path, name: &str) -> Result<(), ExportError> {
        let Ok(metadata) = fs::metadata(path) else {
            return Ok(());
        };
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let member = Member::new(name, file_mode(&metadata), modified.into(), metadata.len())?;
        let Ok(file) = File::open(path) else {
            return Ok(());
        };
        // The bundle grows while it is read, so its own copy ends at the size
        // it had when it was opened. Python reads on until the disk is full.
        let is_output = self.output.is_some() && fs::canonicalize(path).ok() == self.output;
        let limit = if is_output { metadata.len() } else { u64::MAX };
        match self.writer.add(member, &mut file.take(limit)) {
            Ok(()) => {}
            Err(WriteError::Source) => return Ok(()),
            Err(WriteError::Archive(error)) => return Err(error),
        }
        if let Ok(metadata) = fs::metadata(path) {
            self.total_bytes += metadata.len();
        }
        self.file_count += 1;
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn file_mode(metadata: &fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(metadata)
}

#[cfg(not(unix))]
pub(crate) fn file_mode(metadata: &fs::Metadata) -> u32 {
    if metadata.permissions().readonly() {
        0o100444
    } else {
        0o100666
    }
}

fn export(workspace: &str, output_path: &str) -> Result<String, ExportError> {
    let root = Path::new(workspace);
    if !root.exists() {
        return Ok(pretty(
            &json!({"error": "workspace not found", "path": workspace}),
        ));
    }
    let root: PathBuf = root.components().collect();
    let slug = root
        .file_name()
        .map_or("engagement".into(), |name| name.to_string_lossy());
    let output = if output_path.is_empty() {
        let directory = root.join("export");
        mkdir_p(&directory)?;
        let file = format!("{slug}-{}.zip", now_seconds() as u64);
        directory.join(file).to_string_lossy().into_owned()
    } else {
        output_path.to_owned()
    };
    let mut exporter = Exporter {
        writer: Writer::create(Path::new(&output))?,
        output: fs::canonicalize(&output).ok(),
        file_count: 0,
        total_bytes: 0,
    };
    let added = exporter
        .add_directory(&root, "workspace")
        .and_then(|()| add_metadata(&mut exporter, &slug, workspace));
    // Python closes the archive, which completes it, before a failure leaves.
    let closed = exporter.writer.finish();
    added.and(closed)?;
    let megabytes = exporter.total_bytes as f64 / (1024.0 * 1024.0);
    let megabytes: f64 = format!("{megabytes:.2}")
        .parse()
        .map_err(|_| failure("ValueError", "size is not a number"))?;
    Ok(pretty(&json!({
        "exported": true,
        "path": output,
        "file_count": exporter.file_count,
        "total_bytes": exporter.total_bytes,
        "total_mb": megabytes,
    })))
}

fn add_metadata(exporter: &mut Exporter, slug: &str, workspace: &str) -> Result<(), ExportError> {
    let metadata = json!({
        "slug": slug,
        "exported_at": now_seconds(),
        "exported_at_iso": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "file_count": exporter.file_count,
        "workspace_path": workspace,
    });
    let text = crate::research::traces::python_ensure_ascii(&pretty(&metadata));
    let now: DateTime<Local> = Local::now();
    let member = Member::new("metadata.json", METADATA_MODE, now, text.len() as u64)?;
    match exporter.writer.add(member, &mut text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(WriteError::Archive(error)) => Err(error),
        Err(WriteError::Source) => Err(failure("OSError", "metadata could not be read")),
    }
}

/// Counts what `rglob("*")` lists as files: linked files count, linked
/// directories are not entered.
fn count_files(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                count_files(&path)
            } else {
                u64::from(path.is_file())
            }
        })
        .sum()
}

/// Python uses this fixed directory, not the bound workspace.
fn default_target(archive: &Path) -> String {
    let stem = archive
        .file_stem()
        .map_or("".into(), |stem| stem.to_string_lossy());
    format!("/workspace/imported/{stem}")
}

fn import(zip_path: &str, target: &str) -> Result<String, ExportError> {
    let archive = Path::new(if zip_path.is_empty() { "." } else { zip_path });
    if !archive.exists() {
        return Ok(pretty(
            &json!({"error": "ZIP file not found", "path": zip_path}),
        ));
    }
    let target = if target.is_empty() {
        default_target(archive)
    } else {
        target.to_owned()
    };
    let root = Path::new(&target);
    mkdir_p(root)?;
    Archive::open(archive)?.extract_all(&target)?;

    let metadata = match fs::read(root.join("metadata.json")) {
        Ok(bytes) => parse_json(&decode_utf8(&bytes)?).ok(),
        Err(_) => None,
    };
    let reply = Json::Object(vec![
        ("imported".into(), Json::Bool(true)),
        ("target_workspace".into(), Json::String(target.clone())),
        (
            "file_count".into(),
            Json::Int(count_files(root).to_string()),
        ),
        (
            "original_metadata".into(),
            metadata.unwrap_or(Json::Object(vec![])),
        ),
    ]);
    Ok(dump(&reply, false))
}

fn call(name: &str, workspace: Option<&str>, args: &Map<String, Value>) -> Result<String, Fail> {
    let args = Args::new(name, args);
    let result = match name {
        "export_engagement_zip" => {
            let output = args.text("output_path", "")?;
            let Some(workspace) = workspace else {
                return Ok(error_json(UNBOUND));
            };
            export(workspace, output)
        }
        "import_engagement_zip" => import(
            args.required("zip_path")?,
            args.text("target_workspace", "")?,
        ),
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    result.map_err(Fail::from)
}

/// Runs the file work off the async threads; a bundle can be large.
fn bundle_tool(name: &'static str, description: &str, schema: Value) -> ToolRef {
    tool_fn(
        name,
        description,
        schema,
        move |args, runtime: ToolRuntime| async move {
            let workspace = runtime
                .state
                .get("workspace_path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(str::to_owned);
            tokio::task::spawn_blocking(move || call(name, workspace.as_deref(), &args))
                .await
                .map_err(|error| python_error("RuntimeError", error.to_string()))?
                .map(Value::String)
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        bundle_tool(
            "export_engagement_zip",
            EXPORT_DOC,
            json!({
                "type": "object",
                "properties": {"output_path": {"type": "string", "default": ""}},
            }),
        ),
        bundle_tool(
            "import_engagement_zip",
            IMPORT_DOC,
            json!({
                "type": "object",
                "properties": {
                    "zip_path": {"type": "string"},
                    "target_workspace": {"type": "string", "default": ""},
                },
                "required": ["zip_path"],
            }),
        ),
    ]
}

#[cfg(test)]
mod tests;
