//! The binary that REA has open, and the calls on it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::evidence::{member, output_directory, result_text, store, trace_references};
use super::files::{TemporaryDirectory, digest_file, pin, validated_source};
use super::mcp::{CallResult, McpClient};
use crate::python_file::read_bytes;
use crate::python_tool::python_error;

const LIFECYCLE_TOOLS: [&str; 4] = [
    "open_binary",
    "close_binary",
    "export_evidence_bundle",
    "import_evidence_bundle",
];

fn failed(message: &str) -> Fail {
    python_error("RuntimeError", message)
}

/// Runs file work outside the threads that answer requests.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Fail> + Send + 'static,
) -> Result<T, Fail> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|error| failed(&error.to_string()))?
}

struct Opened {
    source: PathBuf,
    sha256: String,
    run_id: String,
    available: HashSet<String>,
    /// Evidence that the next bundles must hold.
    required: HashSet<String>,
    /// The copy that REA reads.
    _pinned: TemporaryDirectory,
}

pub(super) struct Session {
    workspace: PathBuf,
    temporary: PathBuf,
    client: McpClient,
    /// Every tool that REA listed, by name.
    tools: Map<String, Value>,
    opened: Option<Opened>,
}

impl Session {
    pub(super) fn new(
        workspace: PathBuf,
        temporary: PathBuf,
        client: McpClient,
        tools: Map<String, Value>,
    ) -> Self {
        Self {
            workspace,
            temporary,
            client,
            tools,
            opened: None,
        }
    }

    /// Closes the binary and ends the REA process, also when closing fails.
    pub(super) async fn stop(&mut self) -> Result<(), Fail> {
        let closed = self.close().await;
        self.opened = None;
        self.client.stop().await;
        closed
    }

    async fn close(&mut self) -> Result<(), Fail> {
        if self.opened.is_none() {
            return Ok(());
        }
        self.persist().await?;
        if self.client.call("close_binary", json!({})).await?.is_error {
            return Err(failed("REA could not close the previous binary"));
        }
        self.opened = None;
        Ok(())
    }

    async fn ensure_open(&mut self, raw: &str) -> Result<&Opened, Fail> {
        let (raw, workspace) = (raw.to_owned(), self.workspace.clone());
        let (source, sha256) = blocking(move || {
            let source = validated_source(&raw, &workspace)?;
            let sha256 = digest_file(&source)?;
            Ok((source, sha256))
        })
        .await?;
        let same = |opened: &Opened| opened.source == source && opened.sha256 == sha256;
        if !self.opened.as_ref().is_some_and(same) {
            self.close().await?;
            self.opened = Some(self.open(source, sha256).await?);
        }
        let opened = self.opened.as_ref();
        opened.ok_or_else(|| failed("REA analysis is not open"))
    }

    async fn open(&self, source: PathBuf, sha256: String) -> Result<Opened, Fail> {
        let (original, expected) = (source.clone(), sha256.clone());
        let temporary = self.temporary.clone();
        let (pinned, copy) = blocking(move || pin(&original, &expected, &temporary)).await?;
        let arguments = json!({"path": copy.to_string_lossy()});
        let opened = self.client.call("open_binary", arguments).await?;
        let identity = opened.structured.as_ref();
        let digest = identity.and_then(|identity| identity["result"]["sha256"].as_str());
        if opened.is_error || digest != Some(sha256.as_str()) {
            return Err(failed("REA opened a different binary"));
        }
        let session = self.client.call("binary_session", json!({})).await?;
        Ok(Opened {
            source,
            sha256,
            run_id: format!("run_{}", Uuid::new_v4().simple()),
            available: available_tools(&session)?,
            required: HashSet::new(),
            _pinned: pinned,
        })
    }

    async fn persist(&self) -> Result<Value, Fail> {
        let opened = self.opened.as_ref();
        let opened = opened.ok_or_else(|| failed("REA analysis is not open"))?;
        let output = output_directory(&self.workspace, &opened.run_id)?;
        let body = self.export().await?;
        let (required, run_id) = (opened.required.clone(), opened.run_id.clone());
        let sha256 = opened.sha256.clone();
        blocking(move || store(&body, &required, &output, &run_id, &sha256)).await
    }

    async fn export(&self) -> Result<Vec<u8>, Fail> {
        let staging = TemporaryDirectory::new(&self.temporary, "decepticon-rea-export-")?;
        let staged = staging.path().join("bundle.json");
        let arguments = json!({"path": staged.to_string_lossy()});
        let exported = self
            .client
            .call("export_evidence_bundle", arguments)
            .await?;
        if exported.is_error || !staged.is_file() {
            return Err(failed("REA Evidence export failed"));
        }
        read_bytes(Path::new(&staged))
    }

    /// Lists the tools whose name or description holds `query`.
    pub(super) async fn find(
        &mut self,
        raw: &str,
        query: &str,
        cursor: i128,
        limit: i128,
    ) -> Result<Value, Fail> {
        let opened = self.ensure_open(raw).await?;
        let (run_id, sha256) = (opened.run_id.clone(), opened.sha256.clone());
        let available = opened.available.clone();
        let mut names = Vec::new();
        for (name, tool) in &self.tools {
            let offered = available.contains(name) && !LIFECYCLE_TOOLS.contains(&name.as_str());
            if offered && (query.is_empty() || matches_query(name, tool, query)?) {
                names.push(name);
            }
        }
        names.sort();
        let total = names.len();
        let start = usize::try_from(cursor).unwrap_or(total).min(total);
        let count = usize::try_from(limit).unwrap_or(total);
        let end = start.saturating_add(count).min(total);
        let page: Vec<_> = names[start..end]
            .iter()
            .filter_map(|name| self.tools.get(*name))
            .collect();
        Ok(json!({
            "runId": run_id,
            "sourceSha256": sha256,
            "total": total,
            "nextCursor": (end < total).then_some(end),
            "tools": page,
        }))
    }

    /// Calls a tool on the binary and stores the Evidence of the run.
    pub(super) async fn call(
        &mut self,
        raw: &str,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, Fail> {
        let opened = self.ensure_open(raw).await?;
        let available = opened.available.contains(name);
        if !available || !self.tools.contains_key(name) || LIFECYCLE_TOOLS.contains(&name) {
            let message = "REA tool is unavailable for the Ghidra session";
            return Err(python_error("ValueError", message));
        }
        let result = self.client.call(name, arguments.into()).await?;
        if result.is_error {
            let diagnostic: Vec<_> = result.texts().collect();
            return Ok(json!({"isError": true, "diagnostic": diagnostic}));
        }
        let response = result
            .structured
            .ok_or_else(|| failed("REA returned no structured result"))?;
        if name == "trace_native_values" {
            self.materialize(&response).await?;
        }
        let manifest = self.persist().await?;
        let is_evidence = response.get("evidence_id").is_some_and(Value::is_string);
        let field = if is_evidence { "evidence" } else { "result" };
        Ok(json!({"isError": false, "manifest": manifest, field: response}))
    }

    /// Makes REA record the source Evidence that a trace refers to.
    async fn materialize(&mut self, response: &Value) -> Result<(), Fail> {
        let Some(opened) = self.opened.as_mut() else {
            return Err(failed("REA analysis is not open"));
        };
        let (addresses, references) = trace_references(response, &opened.sha256)?;
        for (index, address) in addresses.into_iter().enumerate() {
            let selector = if index == 0 {
                let parameters = member(response, "parameters")?;
                crate::python_tool::object(&parameters)?
                    .get("procedure")
                    .cloned()
                    .unwrap_or_default()
            } else {
                address.into()
            };
            let arguments = json!({"procedure": selector});
            if self
                .client
                .call("analyze_function", arguments)
                .await?
                .is_error
            {
                return Err(failed("REA could not materialize trace source Evidence"));
            }
        }
        opened.required.extend(references);
        Ok(())
    }
}

/// Python fails to join the name with a description that is not there.
fn matches_query(name: &str, tool: &Value, query: &str) -> Result<bool, Fail> {
    let description = tool["description"].as_str().ok_or_else(|| {
        let message = "can only concatenate str (not \"NoneType\") to str";
        python_error("TypeError", message)
    })?;
    let text = format!("{name} {description}").to_lowercase();
    Ok(text.contains(&query.to_lowercase()))
}

fn available_tools(session: &CallResult) -> Result<HashSet<String>, Fail> {
    let state = member(&result_text(session)?, "result")?;
    let rows = crate::python_tool::object(&state)?.get("tool_availability");
    let rows = rows
        .and_then(Value::as_array)
        .filter(|_| !session.is_error)
        .ok_or_else(|| failed("REA did not report available tools"))?;
    let available: HashSet<String> = rows
        .iter()
        .filter(|row| row["available"] == true)
        .filter_map(|row| row["name"].as_str())
        .map(str::to_owned)
        .collect();
    if available.is_empty() {
        return Err(failed("REA reported no available tools"));
    }
    Ok(available)
}
