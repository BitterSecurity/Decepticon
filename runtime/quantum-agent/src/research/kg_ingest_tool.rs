//! Workspace-backed KG ingestion for Quantum agents, plus an unattached
//! local Nmap XML ingest ToolRef.
//!
//! The workspace `kg_ingest` tool uses a host-supplied backend and trusted
//! writer. It never opens a host path or runs a scanner. The unattached
//! `kg_ingest_nmap_xml` tool reads a local XML artifact and writes the
//! engagement graph the way the Python research tool does.

use std::str::FromStr;
use std::sync::Arc;

use indexmap::IndexMap;
use neo4rs::{BoltType, ConfigBuilder, Graph, Row, query};
use quantum_agent_harness::backends::{BackendCx, DownloadResponse, Fut};
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::OnceCell;

use super::kg_candidate::engagement;
use super::kg_ingest::{self, ParsedScan, ScannerKind};
use super::kg_record::{
    CANONICAL_EDGE_KINDS, CANONICAL_KINDS, IngestWriter, Neo4jObservationStore,
};
use crate::reporting::kg::{Edge, KnowledgeGraph, Node};
use crate::workspace::WorkspaceScope;

const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
const AVAILABLE: &[&str] = &[
    "api_spec",
    "httpx_jsonl",
    "nmap_xml",
    "nuclei_jsonl",
    "sarif",
];

struct TrustedProvenance<'a> {
    role: &'a str,
    episode: &'a str,
}

fn artifact_path(path: &str) -> Result<&str, &'static str> {
    if path.len() > 4096
        || !path.starts_with("/workspace/")
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .skip(1)
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("path must name a file beneath /workspace without traversal");
    }
    Ok(path)
}

fn with_summary(scanner_kind: &str, path: &str, summary: &Value) -> Value {
    let mut output = json!({"scanner":scanner_kind,"path":path});
    if let Some(fields) = summary.as_object() {
        for (key, value) in fields {
            output[key] = value.clone();
        }
    }
    output
}

fn error(scanner_kind: &str, path: &str, message: impl Into<String>) -> Value {
    json!({"scanner":scanner_kind,"path":path,"error":message.into()})
}

fn owned_engagement(cx: &BackendCx) -> Result<&str, String> {
    let name = cx
        .state
        .get("engagement_name")
        .and_then(Value::as_str)
        .ok_or("trusted engagement name is missing")?;
    if name != name.trim() {
        return Err("trusted engagement label is invalid".into());
    }
    let graph_name = engagement(&cx.state)?;
    if graph_name != name
        || cx
            .state
            .get("kg_engagement")
            .is_some_and(|value| value.as_str() != Some(name))
    {
        return Err("kg_engagement does not match engagement_name".into());
    }
    let workspace = cx
        .state
        .get("workspace_path")
        .and_then(Value::as_str)
        .ok_or("engagement workspace is missing")?;
    if workspace != "/workspace" && workspace != format!("/workspace/{name}") {
        return Err("engagement workspace mismatch".into());
    }
    if let Some(context) = cx.context.as_ref() {
        let object = context.as_object().ok_or("run config is invalid")?;
        if let Some(configurable) = object.get("configurable") {
            let fields = configurable.as_object().ok_or("run config is invalid")?;
            for (key, expected) in [
                ("engagement_name", name),
                ("kg_engagement", graph_name),
                ("workspace_path", workspace),
            ] {
                if fields
                    .get(key)
                    .is_some_and(|value| value.as_str() != Some(expected))
                {
                    return Err("run config and engagement state mismatch".into());
                }
            }
        }
    }
    Ok(graph_name)
}

fn parse_error_summary(kind: Option<ScannerKind>, message: String) -> Value {
    match kind {
        Some(ScannerKind::NmapXml) if message.starts_with("nmap xml parse failed:") => {
            json!({"error":message,"hosts":0,"services":0})
        }
        Some(ScannerKind::Sarif) if message.starts_with("sarif parse failed:") => {
            json!({"error":message,"ingested":0})
        }
        None if message.starts_with("API document parse failed:") => {
            json!({"error":message,"operations":0})
        }
        _ => json!({"error":format!("adapter failure: {message}")}),
    }
}

fn downloaded_content(
    response: DownloadResponse,
    path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response.path != path {
        return Err("workspace backend returned a different path".into());
    }
    if let Some(error) = response.error {
        return Err(format!("workspace download failed: {error}"));
    }
    let content = response
        .content
        .ok_or("workspace backend returned no file content")?;
    if content.len() > max_bytes {
        return Err(format!("artifact exceeds the {max_bytes}-byte limit"));
    }
    Ok(content)
}

async fn ingest(
    scanner_kind: &str,
    path: &str,
    backend: &BackendRef,
    writer: &dyn IngestWriter,
    cx: &mut BackendCx,
    provenance: TrustedProvenance<'_>,
    max_bytes: usize,
) -> Value {
    let engagement = match owned_engagement(cx) {
        Ok(engagement) => engagement.to_owned(),
        Err(error) => return self::error(scanner_kind, path, error),
    };
    let kind = if scanner_kind == "api_spec" {
        None
    } else {
        match ScannerKind::from_str(scanner_kind) {
            Ok(kind) => Some(kind),
            Err(_) => {
                return json!({
                    "error":format!("unknown scanner_kind: '{scanner_kind}'"),
                    "available":AVAILABLE,
                });
            }
        }
    };
    let path = match artifact_path(path) {
        Ok(path) => path,
        Err(error) => return self::error(scanner_kind, path, error),
    };
    let scope = match WorkspaceScope::new(
        cx.state.get("workspace_path").and_then(Value::as_str),
        false,
    ) {
        Ok(scope) => scope,
        Err(error) => return self::error(scanner_kind, path, error),
    };
    // The Backend exposes virtual paths even when the caller supplied the
    // accepted already-scoped absolute form.
    let virtual_path = match scope
        .real(Some(path))
        .ok()
        .and_then(|real| scope.virtual_path(&real))
    {
        Some(virtual_path) => virtual_path,
        None => return self::error(scanner_kind, path, "invalid workspace artifact path"),
    };
    let (parent, _) = virtual_path
        .rsplit_once('/')
        .expect("validated absolute file path");
    let listing = match backend.ls(cx, parent).await {
        Ok(listing) => listing,
        Err(error) => {
            return self::error(
                scanner_kind,
                path,
                format!("workspace listing failed: {error}"),
            );
        }
    };
    if let Some(error) = listing.error {
        return self::error(
            scanner_kind,
            path,
            format!("workspace listing failed: {error}"),
        );
    }
    let Some(info) = listing
        .entries
        .unwrap_or_default()
        .into_iter()
        .find(|entry| entry.path == virtual_path && !entry.is_dir)
    else {
        return json!({"error":format!("file not found: {path}"),"scanner":scanner_kind});
    };
    if info.size > max_bytes as u64 {
        return self::error(
            scanner_kind,
            path,
            format!("artifact exceeds the {max_bytes}-byte limit"),
        );
    }
    let requested = [virtual_path.clone()];
    let downloaded = backend.download_files(cx, &requested).await;
    if downloaded.len() != 1 {
        return self::error(
            scanner_kind,
            path,
            "workspace backend returned an invalid file count",
        );
    }
    let response = downloaded
        .into_iter()
        .next()
        .expect("checked response count");
    let content = match downloaded_content(response, &virtual_path, max_bytes) {
        Ok(content) => content,
        Err(error) => return self::error(scanner_kind, path, error),
    };
    let parsed: ParsedScan = match kind {
        Some(kind) => kg_ingest::parse(kind, &content),
        None => kg_ingest::parse_api_spec(path, &content),
    }
    .unwrap_or_else(|error| ParsedScan {
        observations: Vec::new(),
        summary: parse_error_summary(kind, error),
    });
    let mut output = with_summary(scanner_kind, path, &parsed.summary);
    if parsed.summary.get("error").is_some() || parsed.observations.is_empty() {
        return output;
    }
    match writer
        .record_parsed(
            &parsed.observations,
            &engagement,
            provenance.role,
            provenance.episode,
        )
        .await
    {
        Ok(records) => output["records"] = records,
        Err(error) => return self::error(scanner_kind, path, format!("adapter failure: {error}")),
    }
    output
}

fn tool_with_writer(
    backend: BackendRef,
    writer: Arc<dyn IngestWriter>,
    created_by: String,
) -> Result<ToolRef, String> {
    if created_by.trim().is_empty() {
        return Err("created_by must be a non-empty trusted role".into());
    }
    Ok(tool_fn(
        "kg_ingest",
        "Ingest an artifact from this engagement's workspace into the graph.",
        json!({"type":"object","properties":{
            "scanner_kind":{"type":"string"},"path":{"type":"string"}
        },"required":["scanner_kind","path"]}),
        move |args, runtime| {
            let backend = backend.clone();
            let writer = writer.clone();
            let created_by = created_by.clone();
            async move {
                let scanner_kind = args
                    .get("scanner_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let episode = if runtime.tool_call_id.is_empty() {
                    "no-tool-call-id"
                } else {
                    &runtime.tool_call_id
                };
                let mut cx = BackendCx::new(
                    &runtime.state,
                    runtime.store(),
                    runtime.ctx.context().cloned(),
                );
                let output = ingest(
                    scanner_kind,
                    path,
                    &backend,
                    writer.as_ref(),
                    &mut cx,
                    TrustedProvenance {
                        role: &created_by,
                        episode,
                    },
                    MAX_ARTIFACT_BYTES,
                )
                .await;
                Ok::<_, Fail>(Value::String(output.to_string()))
            }
        },
    )
    .into_ref())
}

/// Build an unregistered KG ingestion tool with host-owned workspace and role.
/// The host must pass its engagement-scoped OpenShell backend for production.
pub fn neo4j_tool(
    backend: BackendRef,
    writer: Arc<Neo4jObservationStore>,
    role: String,
) -> Result<ToolRef, String> {
    tool_with_writer(backend, writer, role)
}

const NMAP_XML_DOC: &str = "Ingest Nmap XML output into the knowledge graph.\n\n\
This creates host/service nodes and adds entrypoint nodes for common web\n\
ports so chain planning can start from externally reachable surfaces.";

const LEGACY_ENGAGEMENT: &str = "legacy";
const KG_UNAVAILABLE_GUIDANCE: &str = "The knowledge-graph backend is not configured for this run (no reachable Neo4j). Do NOT retry kg_* tools — record this observation to a workspace file instead (e.g. write it into your findings / recon notes).";
const NODE_QUERY: &str = "MATCH (n) WHERE n.engagement = $engagement \
RETURN labels(n)[0] AS kind, n.key AS key, n.label AS label, properties(n) AS props, \
coalesce(n.firstseen, 0.0) AS created_at, coalesce(n.lastupdated, 0.0) AS updated_at";
const EDGE_QUERY: &str = "MATCH (a)-[r]->(b) \
WHERE a.engagement = $engagement AND r.engagement = $engagement AND b.engagement = $engagement \
RETURN labels(a)[0] AS src_kind, a.key AS src_key, labels(b)[0] AS dst_kind, b.key AS dst_key, \
type(r) AS kind, coalesce(r.weight, 1.0) AS weight, properties(r) AS props, \
coalesce(r.firstseen, 0.0) AS created_at";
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

#[derive(Clone, Debug)]
struct XmlElement {
    name: String,
    attrs: IndexMap<String, String>,
    children: Vec<XmlElement>,
    text: String,
}

impl XmlElement {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(String::as_str)
    }

    fn find(&self, path: &str) -> Option<&XmlElement> {
        self.findall(path).into_iter().next()
    }

    fn findall(&self, path: &str) -> Vec<&XmlElement> {
        if let Some((parent, child)) = path.split_once('/') {
            let mut found = Vec::new();
            for node in self.children.iter().filter(|node| node.name == parent) {
                found.extend(node.children.iter().filter(|item| item.name == child));
            }
            return found;
        }
        if let Some((tag, attr, value)) = parse_attr_predicate(path) {
            return self
                .children
                .iter()
                .filter(|node| node.name == tag && node.attr(attr) == Some(value))
                .collect();
        }
        self.children
            .iter()
            .filter(|node| node.name == path)
            .collect()
    }
}

fn parse_attr_predicate(path: &str) -> Option<(&str, &str, &str)> {
    let (tag, rest) = path.split_once("[@")?;
    let rest = rest.strip_suffix(']')?;
    let (attr, value) = rest.split_once('=')?;
    let value = value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .or_else(|| {
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
        })?;
    Some((tag, attr, value))
}

trait GraphStore: Send + Sync {
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>>;
    fn save<'a>(
        &'a self,
        engagement: &'a str,
        graph: &'a KnowledgeGraph,
        episode: &'a str,
    ) -> Fut<'a, Result<(), String>>;
}

#[derive(Default)]
struct Neo4jGraphStore {
    graph: OnceCell<Graph>,
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn unavailable(detail: String) -> String {
    python_json(&json!({
        "error": "knowledge_graph_unavailable",
        "detail": detail,
        "guidance": KG_UNAVAILABLE_GUIDANCE,
    }))
}

fn parse_error(detail: impl AsRef<str>) -> String {
    python_json(&json!({"error": format!("failed to parse nmap xml: {}", detail.as_ref())}))
}

fn sha1_16(input: &str) -> String {
    let digest = Sha1::digest(input.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn node_id(kind: &str, key: &str) -> String {
    sha1_16(&format!("{kind}::{key}"))
}

fn edge_id(src: &str, dst: &str, kind: &str) -> String {
    sha1_16(&format!("{src}->{kind}->{dst}::"))
}

fn python_os_error(path: &str, error: &std::io::Error) -> String {
    if let Some(code) = error.raw_os_error() {
        let message = match code {
            2 => "No such file or directory".to_owned(),
            13 => "Permission denied".to_owned(),
            21 => "Is a directory".to_owned(),
            _ => error
                .to_string()
                .split(" (os error")
                .next()
                .unwrap_or("I/O error")
                .to_owned(),
        };
        return format!("[Errno {code}] {message}: '{path}'");
    }
    error.to_string()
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

fn parse_nmap_args(args: &Map<String, Value>) -> Result<(String, String), Fail> {
    let path = match args.get("path") {
        None => {
            return Err(Fail::Py(
                "ValidationError",
                "1 validation error for kg_ingest_nmap_xml\npath\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing".into(),
            ));
        }
        Some(Value::String(path)) => path.clone(),
        Some(other) => {
            return Err(Fail::Py(
                "ValidationError",
                format!(
                    "1 validation error for kg_ingest_nmap_xml\npath\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type",
                    pydantic_input(other),
                    pydantic_type(other)
                ),
            ));
        }
    };
    let scanner_hint = match args.get("scanner_hint") {
        None => "nmap".to_owned(),
        Some(Value::String(hint)) => hint.clone(),
        Some(other) => {
            return Err(Fail::Py(
                "ValidationError",
                format!(
                    "1 validation error for kg_ingest_nmap_xml\nscanner_hint\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type",
                    pydantic_input(other),
                    pydantic_type(other)
                ),
            ));
        }
    };
    Ok((path, scanner_hint))
}

fn pydantic_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn pydantic_input(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{text}'"),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

/// Deeper elements are refused, so that a report cannot overflow the stack.
const MAX_XML_DEPTH: usize = 500;

struct XmlCursor<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    depth: usize,
}

impl<'a> XmlCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            line: 1,
            col: 0,
            depth: 0,
        }
    }

    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn starts_with(&self, token: &str) -> bool {
        self.text[self.pos..].starts_with(token)
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        if byte == b'\n' {
            self.line += 1;
            self.col = 0;
        } else {
            self.col += 1;
        }
        Some(byte)
    }

    fn error(&self, message: &str) -> String {
        format!("{message}: line {}, column {}", self.line, self.col)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.bump();
        }
    }
}

fn parse_xml_document(text: &str) -> Result<XmlElement, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut cursor = XmlCursor::new(text);
    skip_misc(&mut cursor)?;
    if cursor.eof() {
        return Err(cursor.error("no element found"));
    }
    if cursor.peek() != Some(b'<') {
        return Err(cursor.error("syntax error"));
    }
    let root = parse_element(&mut cursor)?;
    skip_misc(&mut cursor)?;
    if !cursor.eof() {
        return Err(cursor.error("junk after document element"));
    }
    Ok(root)
}

fn skip_misc(cursor: &mut XmlCursor<'_>) -> Result<(), String> {
    loop {
        cursor.skip_ws();
        if cursor.starts_with("<!--") {
            parse_comment(cursor)?;
            continue;
        }
        if cursor.starts_with("<?") {
            parse_pi(cursor)?;
            continue;
        }
        if cursor.starts_with("<!DOCTYPE") || cursor.starts_with("<!doctype") {
            parse_doctype(cursor)?;
            continue;
        }
        break;
    }
    Ok(())
}

fn parse_comment(cursor: &mut XmlCursor<'_>) -> Result<(), String> {
    let start_line = cursor.line;
    let start_col = cursor.col;
    for _ in 0..4 {
        cursor.bump();
    }
    while !cursor.eof() {
        if cursor.starts_with("-->") {
            cursor.bump();
            cursor.bump();
            cursor.bump();
            return Ok(());
        }
        cursor.bump();
    }
    Err(format!(
        "unclosed token: line {start_line}, column {start_col}"
    ))
}

fn parse_pi(cursor: &mut XmlCursor<'_>) -> Result<(), String> {
    let start_line = cursor.line;
    let start_col = cursor.col;
    cursor.bump();
    cursor.bump();
    while !cursor.eof() {
        if cursor.starts_with("?>") {
            cursor.bump();
            cursor.bump();
            return Ok(());
        }
        cursor.bump();
    }
    Err(format!(
        "unclosed token: line {start_line}, column {start_col}"
    ))
}

fn parse_doctype(cursor: &mut XmlCursor<'_>) -> Result<(), String> {
    let start_line = cursor.line;
    let start_col = cursor.col;
    while !cursor.eof() {
        if cursor.peek() == Some(b'>') {
            cursor.bump();
            return Ok(());
        }
        cursor.bump();
    }
    Err(format!(
        "unclosed token: line {start_line}, column {start_col}"
    ))
}

fn parse_element(cursor: &mut XmlCursor<'_>) -> Result<XmlElement, String> {
    let start_line = cursor.line;
    let start_col = cursor.col;
    if cursor.bump() != Some(b'<') {
        return Err(format!(
            "syntax error: line {start_line}, column {start_col}"
        ));
    }
    let name = parse_name(cursor).ok_or_else(|| {
        if cursor.eof() {
            format!("unclosed token: line {start_line}, column {start_col}")
        } else {
            cursor.error("not well-formed (invalid token)")
        }
    })?;
    let mut attrs = IndexMap::new();
    loop {
        cursor.skip_ws();
        match cursor.peek() {
            None => {
                return Err(format!(
                    "unclosed token: line {start_line}, column {start_col}"
                ));
            }
            Some(b'>') => {
                cursor.bump();
                break;
            }
            Some(b'/') => {
                cursor.bump();
                if cursor.peek() != Some(b'>') {
                    return Err(cursor.error("not well-formed (invalid token)"));
                }
                cursor.bump();
                return Ok(XmlElement {
                    name,
                    attrs,
                    children: Vec::new(),
                    text: String::new(),
                });
            }
            Some(_) => {
                let attr_name = parse_name(cursor)
                    .ok_or_else(|| cursor.error("not well-formed (invalid token)"))?;
                cursor.skip_ws();
                if cursor.peek() != Some(b'=') {
                    return Err(cursor.error("not well-formed (invalid token)"));
                }
                cursor.bump();
                cursor.skip_ws();
                let quote = cursor.peek();
                if quote != Some(b'"') && quote != Some(b'\'') {
                    return Err(cursor.error("not well-formed (invalid token)"));
                }
                let quote = quote.unwrap();
                cursor.bump();
                let mut value = String::new();
                loop {
                    match cursor.peek() {
                        None => {
                            return Err(format!(
                                "unclosed token: line {start_line}, column {start_col}"
                            ));
                        }
                        Some(byte) if byte == quote => {
                            cursor.bump();
                            break;
                        }
                        Some(b'&') => value.push_str(&parse_entity(cursor)?),
                        Some(_) => {
                            let ch = cursor.text[cursor.pos..].chars().next().unwrap();
                            value.push(ch);
                            for _ in 0..ch.len_utf8() {
                                cursor.bump();
                            }
                        }
                    }
                }
                attrs.insert(attr_name, value);
            }
        }
    }
    let mut children = Vec::new();
    let mut text = String::new();
    loop {
        if cursor.eof() {
            return Err(cursor.error("no element found"));
        }
        if cursor.starts_with("</") {
            cursor.bump();
            cursor.bump();
            let end_line = cursor.line;
            let end_col = cursor.col;
            let end_name = parse_name(cursor).unwrap_or_default();
            cursor.skip_ws();
            if cursor.peek() != Some(b'>') {
                return Err(if cursor.eof() {
                    format!("unclosed token: line {start_line}, column {start_col}")
                } else {
                    cursor.error("not well-formed (invalid token)")
                });
            }
            cursor.bump();
            if end_name != name {
                return Err(format!("mismatched tag: line {end_line}, column {end_col}"));
            }
            return Ok(XmlElement {
                name,
                attrs,
                children,
                text,
            });
        }
        if cursor.starts_with("<!--") {
            parse_comment(cursor)?;
            continue;
        }
        if cursor.starts_with("<?") {
            parse_pi(cursor)?;
            continue;
        }
        if cursor.starts_with("<![CDATA[") {
            for _ in 0..9 {
                cursor.bump();
            }
            while !cursor.eof() && !cursor.starts_with("]]>") {
                let ch = cursor.text[cursor.pos..].chars().next().unwrap();
                if children.is_empty() {
                    text.push(ch);
                }
                for _ in 0..ch.len_utf8() {
                    cursor.bump();
                }
            }
            if cursor.eof() {
                return Err(cursor.error("unclosed token"));
            }
            cursor.bump();
            cursor.bump();
            cursor.bump();
            continue;
        }
        if cursor.peek() == Some(b'<') {
            cursor.depth += 1;
            if cursor.depth >= MAX_XML_DEPTH {
                return Err(cursor.error("elements are nested too deeply"));
            }
            children.push(parse_element(cursor)?);
            cursor.depth -= 1;
            continue;
        }
        if cursor.peek() == Some(b'&') {
            let decoded = parse_entity(cursor)?;
            if children.is_empty() {
                text.push_str(&decoded);
            }
            continue;
        }
        let ch = cursor.text[cursor.pos..].chars().next().unwrap();
        if children.is_empty() {
            text.push(ch);
        }
        for _ in 0..ch.len_utf8() {
            cursor.bump();
        }
    }
}

fn parse_name(cursor: &mut XmlCursor<'_>) -> Option<String> {
    let start = cursor.pos;
    let first = cursor.peek()?;
    if !is_name_start(first) {
        return None;
    }
    cursor.bump();
    while cursor.peek().is_some_and(is_name_char) {
        cursor.bump();
    }
    Some(cursor.text[start..cursor.pos].to_owned())
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b':'
}

fn is_name_char(byte: u8) -> bool {
    is_name_start(byte) || byte.is_ascii_digit() || byte == b'-' || byte == b'.'
}

fn parse_entity(cursor: &mut XmlCursor<'_>) -> Result<String, String> {
    let line = cursor.line;
    let col = cursor.col;
    cursor.bump();
    if cursor.starts_with("#x") || cursor.starts_with("#X") {
        cursor.bump();
        cursor.bump();
        let start = cursor.pos;
        while cursor.peek().is_some_and(|byte| byte.is_ascii_hexdigit()) {
            cursor.bump();
        }
        if cursor.peek() != Some(b';') {
            return Err(format!("unclosed token: line {line}, column {col}"));
        }
        let digits = &cursor.text[start..cursor.pos];
        cursor.bump();
        let value = u32::from_str_radix(digits, 16)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| format!("reference to invalid character: line {line}, column {col}"))?;
        return Ok(value.to_string());
    }
    if cursor.peek() == Some(b'#') {
        cursor.bump();
        let start = cursor.pos;
        while cursor.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            cursor.bump();
        }
        if cursor.peek() != Some(b';') {
            return Err(format!("unclosed token: line {line}, column {col}"));
        }
        let digits = &cursor.text[start..cursor.pos];
        cursor.bump();
        let value = digits
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| format!("reference to invalid character: line {line}, column {col}"))?;
        return Ok(value.to_string());
    }
    let start = cursor.pos;
    while cursor
        .peek()
        .is_some_and(|byte| is_name_char(byte) || is_name_start(byte))
    {
        cursor.bump();
    }
    let name = &cursor.text[start..cursor.pos];
    if cursor.peek() != Some(b';') {
        return Err(format!("unclosed token: line {line}, column {col}"));
    }
    cursor.bump();
    match name {
        "amp" => Ok("&".into()),
        "lt" => Ok("<".into()),
        "gt" => Ok(">".into()),
        "quot" => Ok("\"".into()),
        "apos" => Ok("'".into()),
        _ => Err(format!("undefined entity: line {line}, column {col}")),
    }
}

fn forbidden_entity(text: &str) -> Option<String> {
    let upper = text.to_ascii_uppercase();
    let start = upper.find("<!ENTITY")?;
    let rest = text[start + 8..].trim_start();
    let name = rest
        .split(|ch: char| ch.is_whitespace() || ch == '>' || ch == '[')
        .next()
        .unwrap_or("");
    Some(format!(
        "EntitiesForbidden(name='{name}', system_id=None, public_id=None)"
    ))
}

fn read_nmap_xml(path: &str) -> Result<XmlElement, Fail> {
    let bytes = std::fs::read(path).map_err(|error| python_os_error(path, &error));
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => return Err(Fail::Py("ParseError", error)),
    };
    let text = String::from_utf8_lossy(&bytes);
    if let Some(detail) = forbidden_entity(&text) {
        return Err(Fail::Py("EntitiesForbidden", detail));
    }
    parse_xml_document(&text).map_err(|error| Fail::Py("ParseError", error))
}

fn python_int(value: &str) -> Option<i64> {
    value.trim().parse().ok()
}

fn is_web_port(port: i64) -> bool {
    matches!(
        port,
        80 | 81 | 443 | 3000 | 5000 | 7001 | 8000 | 8008 | 8080 | 8443 | 8888
    )
}

fn is_nse_vuln_script(script_id: &str, output: &str) -> bool {
    let sid = script_id.to_lowercase();
    const EXACT: &[&str] = &["vulners", "vulscan", "http-shellshock", "ms-sql-info"];
    const PREFIXES: &[&str] = &[
        "vuln",
        "http-vuln-",
        "smb-vuln-",
        "ssl-",
        "sslv2",
        "tls-",
        "ftp-vuln-",
        "rdp-vuln-",
        "rmi-vuln-",
        "cve",
    ];
    if EXACT.contains(&sid.as_str()) || PREFIXES.iter().any(|prefix| sid.starts_with(prefix)) {
        return true;
    }
    if output.contains("VULNERABLE") {
        return true;
    }
    static CVE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    CVE.get_or_init(|| Regex::new(r"CVE-\d{4}-\d{4,}").expect("cve"))
        .is_match(output)
}

fn nse_severity(output: &str) -> &'static str {
    let upper = output.to_uppercase();
    if upper.contains("CRITICAL") {
        "critical"
    } else if upper.contains("HIGH") || upper.contains("VULNERABLE") {
        "high"
    } else if upper.contains("MEDIUM") {
        "medium"
    } else if upper.contains("LOW") {
        "low"
    } else {
        "medium"
    }
}

fn upsert_node(graph: &mut KnowledgeGraph, node: Node) -> Node {
    if let Some(existing) = graph.nodes.get_mut(&node.id) {
        for (key, value) in node.props {
            existing.props.insert(key, value);
        }
        existing.label = node.label;
        existing.clone()
    } else {
        graph.nodes.insert(node.id.clone(), node.clone());
        node
    }
}

fn upsert_edge(graph: &mut KnowledgeGraph, edge: Edge) {
    if let Some(existing) = graph.edges.get_mut(&edge.id) {
        existing.weight = edge.weight;
        for (key, value) in edge.props {
            existing.props.insert(key, value);
        }
    } else {
        graph.edges.insert(edge.id.clone(), edge);
    }
}

fn make_node(kind: &str, label: &str, key: &str, props: Map<String, Value>) -> Node {
    Node::make(kind, label, key, props)
}

fn make_edge(src: &str, dst: &str, kind: &str, weight: f64) -> Edge {
    Edge {
        id: edge_id(src, dst, kind),
        src: src.to_owned(),
        dst: dst.to_owned(),
        kind: kind.to_owned(),
        weight,
        props: Map::new(),
        created_at: 0.0,
    }
}

fn stats_json(graph: &KnowledgeGraph) -> Value {
    let mut counts = Map::new();
    counts.insert("nodes".into(), json!(graph.nodes.len()));
    counts.insert("edges".into(), json!(graph.edges.len()));
    for node in graph.nodes.values() {
        let key = format!("node.{}", node.kind);
        let next = counts.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
        counts.insert(key, json!(next));
    }
    for edge in graph.edges.values() {
        let key = format!("edge.{}", edge.kind);
        let next = counts.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
        counts.insert(key, json!(next));
    }
    Value::Object(counts)
}

fn ingest_nmap(graph: &mut KnowledgeGraph, root: &XmlElement, scanner_hint: &str) -> Value {
    let mut hosts_added = 0;
    let mut services_added = 0;
    let mut entrypoints_added = 0;
    let mut cpes_added = 0;
    let mut vulns_added = 0;
    for host_el in root.findall("host") {
        if let Some(status) = host_el.find("status")
            && !matches!(status.attr("state"), None | Some("up"))
        {
            continue;
        }
        let addr_el = host_el
            .find("address[@addrtype='ipv4']")
            .or_else(|| host_el.find("address"));
        let Some(addr_el) = addr_el else {
            continue;
        };
        let Some(ip) = addr_el.attr("addr").filter(|ip| !ip.is_empty()) else {
            continue;
        };
        let hostname_el = host_el.find("hostnames/hostname");
        let hostname_value = match hostname_el {
            Some(hostname_el) => hostname_el
                .attr("name")
                .map(|name| Value::String(name.to_owned()))
                .unwrap_or(Value::Null),
            None => Value::String(String::new()),
        };
        let hostname = hostname_value.as_str().unwrap_or("").to_owned();
        let host_label = if hostname.is_empty() {
            ip.to_owned()
        } else {
            hostname.clone()
        };
        let mut host_props = Map::new();
        host_props.insert("ip".into(), json!(ip));
        host_props.insert("hostname".into(), hostname_value);
        host_props.insert("source".into(), json!(scanner_hint));
        let host = upsert_node(
            graph,
            make_node("Host", &host_label, &format!("host::{ip}"), host_props),
        );
        hosts_added += 1;
        for port_el in host_el.findall("ports/port") {
            let Some(state_el) = port_el.find("state") else {
                continue;
            };
            if state_el.attr("state") != Some("open") {
                continue;
            }
            let Some(port) = python_int(port_el.attr("portid").unwrap_or("0")) else {
                continue;
            };
            let proto = port_el.attr("protocol").unwrap_or("tcp");
            let service_el = port_el.find("service");
            let (service_name, product, version) = match service_el {
                Some(service_el) => (
                    service_el
                        .attr("name")
                        .map(|value| Value::String(value.to_owned()))
                        .unwrap_or(Value::Null),
                    service_el
                        .attr("product")
                        .map(|value| Value::String(value.to_owned()))
                        .unwrap_or(Value::Null),
                    service_el
                        .attr("version")
                        .map(|value| Value::String(value.to_owned()))
                        .unwrap_or(Value::Null),
                ),
                None => (json!("unknown"), json!(""), json!("")),
            };
            let mut cpe_list = Vec::new();
            if let Some(service_el) = service_el {
                for cpe_el in service_el.findall("cpe") {
                    let cpe_text = cpe_el.text.trim();
                    if !cpe_text.is_empty() {
                        cpe_list.push(cpe_text.to_owned());
                    }
                }
            }
            let mut service_props = Map::new();
            service_props.insert("host".into(), json!(host_label));
            service_props.insert("port".into(), json!(port));
            service_props.insert("protocol".into(), json!(proto));
            service_props.insert("source".into(), json!(scanner_hint));
            service_props.insert("service".into(), service_name);
            service_props.insert("product".into(), product);
            service_props.insert("version".into(), version);
            if !cpe_list.is_empty() {
                service_props.insert("cpe".into(), json!(cpe_list));
            }
            let service_key = format!("service::{host_label}:{port}/{proto}");
            let service = upsert_node(
                graph,
                make_node(
                    "Service",
                    &format!("{host_label}:{port}/{proto}"),
                    &service_key,
                    service_props,
                ),
            );
            upsert_edge(graph, make_edge(&host.id, &service.id, "EXPOSES", 0.6));
            upsert_edge(graph, make_edge(&service.id, &host.id, "HOSTS", 0.6));
            services_added += 1;
            cpes_added += cpe_list.len();
            if is_web_port(port) {
                let scheme = if matches!(port, 443 | 8443) {
                    "https"
                } else {
                    "http"
                };
                let default_port =
                    (scheme == "http" && port == 80) || (scheme == "https" && port == 443);
                let endpoint = if default_port {
                    format!("{scheme}://{host_label}/")
                } else {
                    format!("{scheme}://{host_label}:{port}/")
                };
                let mut ep_props = Map::new();
                ep_props.insert("source".into(), json!(scanner_hint));
                ep_props.insert("host".into(), json!(host_label));
                ep_props.insert("port".into(), json!(port));
                ep_props.insert("scheme".into(), json!(scheme));
                let entrypoint = upsert_node(
                    graph,
                    make_node(
                        "Entrypoint",
                        &endpoint,
                        &format!("entrypoint::{endpoint}"),
                        ep_props,
                    ),
                );
                upsert_edge(
                    graph,
                    make_edge(&service.id, &entrypoint.id, "EXPOSES", 0.5),
                );
                upsert_edge(graph, make_edge(&entrypoint.id, &service.id, "HOSTS", 0.5));
                entrypoints_added += 1;
            }
            for script_el in port_el.findall("script") {
                let script_id = script_el.attr("id").unwrap_or("");
                let script_output = script_el.attr("output").unwrap_or("");
                if !is_nse_vuln_script(script_id, script_output) {
                    continue;
                }
                let vuln_label = format!("[{scanner_hint}:nse:{script_id}] {host_label}:{port}");
                let vuln_key =
                    format!("{scanner_hint}::nse::{script_id}::{host_label}:{port}/{proto}");
                let mut vuln_props = Map::new();
                vuln_props.insert("scanner".into(), json!(scanner_hint));
                vuln_props.insert("rule_id".into(), json!(script_id));
                vuln_props.insert("severity".into(), json!(nse_severity(script_output)));
                vuln_props.insert(
                    "output".into(),
                    json!(script_output.chars().take(2000).collect::<String>()),
                );
                let vuln = upsert_node(
                    graph,
                    make_node("Vulnerability", &vuln_label, &vuln_key, vuln_props),
                );
                upsert_edge(graph, make_edge(&service.id, &vuln.id, "HAS_VULN", 0.4));
                vulns_added += 1;
                static CVE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
                let pattern = CVE.get_or_init(|| Regex::new(r"(CVE-\d{4}-\d{4,})").expect("cve"));
                for capture in pattern.captures_iter(script_output) {
                    let cve_id = capture[1].to_uppercase();
                    let mut cve_props = Map::new();
                    cve_props.insert("source".into(), json!(scanner_hint));
                    let cve_node = upsert_node(
                        graph,
                        make_node("CVE", &cve_id, &format!("cve::{cve_id}"), cve_props),
                    );
                    upsert_edge(graph, make_edge(&vuln.id, &cve_node.id, "MAPS_TO", 1.0));
                }
            }
        }
    }
    json!({
        "ingested": {
            "hosts": hosts_added,
            "services": services_added,
            "entrypoints": entrypoints_added,
            "cpes": cpes_added,
            "vulns": vulns_added,
        },
        "stats": stats_json(graph),
    })
}

fn field<T: serde::de::DeserializeOwned>(row: &Row, key: &str) -> Result<T, String> {
    row.get(key).map_err(|error| format!("KG {key}: {error}"))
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

fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Bool(true) => true,
    }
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

impl Neo4jGraphStore {
    async fn graph(&self) -> Result<&Graph, String> {
        self.graph
            .get_or_try_init(|| async {
                let required = |key: &str| {
                    std::env::var(key)
                        .ok()
                        .map(|value| value.trim().to_owned())
                        .filter(|value| !value.is_empty())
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
                    .uri(&uri)
                    .user(user)
                    .password(password)
                    .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                        .ok()
                        .map(|value| value.trim().to_owned())
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| "neo4j".into()))
                    .build()
                    .map_err(|error| format!("failed to open Neo4j driver at {uri}: {error}"))?;
                let graph = Graph::connect(config)
                    .await
                    .map_err(|error| format!("failed to open Neo4j driver at {uri}: {error}"))?;
                for kind in CANONICAL_KINDS {
                    let statement = format!(
                        "CREATE CONSTRAINT kg_record_{kind}_key_engagement IF NOT EXISTS \
                         FOR (n:{kind}) REQUIRE (n.key, n.engagement) IS UNIQUE"
                    );
                    graph.run(query(&statement)).await.map_err(|error| {
                        format!("failed to open Neo4j driver at {uri}: {error}")
                    })?;
                }
                Ok(graph)
            })
            .await
    }
}

impl GraphStore for Neo4jGraphStore {
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let mut loaded = KnowledgeGraph::default();
            for row in rows(graph, query(NODE_QUERY).param("engagement", engagement)).await? {
                let kind: Value = field(&row, "kind")?;
                let Some(kind) = kind.as_str() else {
                    continue;
                };
                if !CANONICAL_KINDS.contains(&kind) {
                    continue;
                }
                let key_raw = field::<Value>(&row, "key")?;
                let key = if python_truthy(&key_raw) {
                    python_str(&key_raw)
                } else {
                    String::new()
                };
                let label_raw = field::<Value>(&row, "label")?;
                let label = if python_truthy(&label_raw) {
                    python_str(&label_raw)
                } else if !key.is_empty() {
                    key.clone()
                } else {
                    kind.to_owned()
                };
                let raw_props = object_or_empty(field::<Value>(&row, "props")?);
                let mut props = strip_reserved(&raw_props, NODE_RESERVED);
                let mut node = Node::make(kind, &label, &key, std::mem::take(&mut props));
                if let Some(Value::String(legacy)) = raw_props.get("_legacy_id")
                    && !legacy.is_empty()
                {
                    node.id = legacy.clone();
                }
                loaded.nodes.insert(node.id.clone(), node);
            }
            for row in rows(graph, query(EDGE_QUERY).param("engagement", engagement)).await? {
                let kind = field::<Value>(&row, "kind")?;
                let src_kind = field::<Value>(&row, "src_kind")?;
                let dst_kind = field::<Value>(&row, "dst_kind")?;
                let src_key = field::<Value>(&row, "src_key")?;
                let dst_key = field::<Value>(&row, "dst_key")?;
                let (Some(kind), Some(src_kind), Some(dst_kind), Some(src_key), Some(dst_key)) = (
                    kind.as_str(),
                    src_kind.as_str(),
                    dst_kind.as_str(),
                    src_key.as_str(),
                    dst_key.as_str(),
                ) else {
                    continue;
                };
                if !CANONICAL_EDGE_KINDS.contains(&kind)
                    || !CANONICAL_KINDS.contains(&src_kind)
                    || !CANONICAL_KINDS.contains(&dst_kind)
                {
                    continue;
                }
                let src = node_id(src_kind, src_key);
                let dst = node_id(dst_kind, dst_key);
                let weight_raw = field::<Value>(&row, "weight")?;
                let weight = if python_truthy(&weight_raw) {
                    weight_raw.as_f64().unwrap_or(1.0)
                } else {
                    1.0
                };
                let raw_props = object_or_empty(field::<Value>(&row, "props")?);
                let props = strip_reserved(&raw_props, EDGE_RESERVED);
                let edge = Edge {
                    id: edge_id(&src, &dst, kind),
                    src,
                    dst,
                    kind: kind.to_owned(),
                    weight,
                    props,
                    created_at: 0.0,
                };
                loaded.edges.insert(edge.id.clone(), edge);
            }
            Ok(loaded)
        })
    }

    fn save<'a>(
        &'a self,
        engagement: &'a str,
        graph: &'a KnowledgeGraph,
        episode: &'a str,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let neo = self.graph().await?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_secs() as i64)
                .unwrap_or(0);
            let mut nodes_by_kind: IndexMap<String, Vec<Value>> = IndexMap::new();
            for node in graph.nodes.values() {
                let mut props = Map::new();
                for (key, value) in &node.props {
                    if key == "key" || value.is_null() {
                        continue;
                    }
                    props.insert(key.clone(), value.clone());
                }
                props.insert("_legacy_id".into(), json!(node.id));
                let key = node
                    .props
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or(&node.label);
                nodes_by_kind
                    .entry(node.kind.clone())
                    .or_default()
                    .push(json!({
                        "key": key,
                        "label": node.label,
                        "props": props,
                    }));
            }
            for (kind, node_rows) in nodes_by_kind {
                if !CANONICAL_KINDS.contains(&kind.as_str()) {
                    return Err(format!("invalid node label {kind}"));
                }
                let statement = format!(
                    "UNWIND $rows AS row \
                     MERGE (n:{kind} {{key: row.key, engagement: $engagement}}) \
                     ON CREATE SET n.firstseen = $now \
                     SET n.label = row.label, n.lastupdated = $now, \
                         n.created_by = $created_by, n.source_episode_id = $episode, \
                         n += row.props"
                );
                let rows_value = BoltType::try_from(Value::Array(node_rows))
                    .map_err(|error| format!("invalid Neo4j node rows: {error}"))?;
                neo.run(
                    query(&statement)
                        .param("rows", rows_value)
                        .param("engagement", engagement)
                        .param("now", now)
                        .param("created_by", "legacy_shim")
                        .param("episode", episode),
                )
                .await
                .map_err(|error| format!("KG node write failed: {error}"))?;
            }
            for edge in graph.edges.values() {
                if !CANONICAL_EDGE_KINDS.contains(&edge.kind.as_str()) {
                    return Err(format!("invalid edge type {}", edge.kind));
                }
                let src = graph
                    .nodes
                    .get(&edge.src)
                    .ok_or_else(|| format!("missing edge source {}", edge.src))?;
                let dst = graph
                    .nodes
                    .get(&edge.dst)
                    .ok_or_else(|| format!("missing edge destination {}", edge.dst))?;
                let src_key = src
                    .props
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or(&src.label);
                let dst_key = dst
                    .props
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or(&dst.label);
                let statement = format!(
                    "MATCH (s {{key: $src_key, engagement: $engagement}}) \
                     MATCH (d {{key: $dst_key, engagement: $engagement}}) \
                     MERGE (s)-[r:{} {{key: $edge_key, engagement: $engagement}}]->(d) \
                     ON CREATE SET r.firstseen = $now \
                     SET r.lastupdated = $now, r.weight = $weight, \
                         r.created_by = $created_by, r.source_episode_id = $episode, \
                         r += $props",
                    edge.kind
                );
                let props = BoltType::try_from(Value::Object(edge.props.clone()))
                    .map_err(|error| format!("invalid Neo4j edge props: {error}"))?;
                neo.run(
                    query(&statement)
                        .param("src_key", src_key)
                        .param("dst_key", dst_key)
                        .param("edge_key", edge.id.as_str())
                        .param("engagement", engagement)
                        .param("now", now)
                        .param("weight", edge.weight)
                        .param("created_by", "legacy_shim")
                        .param("episode", episode)
                        .param("props", props),
                )
                .await
                .map_err(|error| format!("KG edge write failed: {error}"))?;
            }
            Ok(())
        })
    }
}

async fn run_nmap_xml(
    args: Map<String, Value>,
    state: Value,
    store: Arc<dyn GraphStore>,
) -> Result<String, Fail> {
    let (path, scanner_hint) = parse_nmap_args(&args)?;
    let engagement = engagement_label(&state)?;
    let mut graph = match store.load(&engagement).await {
        Ok(graph) => graph,
        Err(error) if error.starts_with("KGStore missing required env vars") => {
            return Ok(unavailable(error));
        }
        Err(error) => return Err(Fail::Py("ServiceUnavailable", error)),
    };
    let output = match read_nmap_xml(&path) {
        Ok(root) => python_json(&ingest_nmap(&mut graph, &root, &scanner_hint)),
        Err(Fail::Py("ParseError", error)) => parse_error(error),
        Err(error) => return Err(error),
    };
    store
        .save(&engagement, &graph, "legacy")
        .await
        .map_err(|error| Fail::Py("ServiceUnavailable", error))?;
    Ok(output)
}

fn nmap_xml_tool_with_store(store: Arc<dyn GraphStore>) -> ToolRef {
    tool_fn(
        "kg_ingest_nmap_xml",
        NMAP_XML_DOC,
        json!({
            "type": "object",
            "properties": {
                "path": {},
                "scanner_hint": {}
            }
        }),
        move |args, runtime| {
            let store = store.clone();
            async move {
                run_nmap_xml(args, runtime.state.clone(), store)
                    .await
                    .map(Value::String)
            }
        },
    )
    .into_ref()
}

/// Unattached production constructor for local Nmap XML ingest.
pub fn nmap_xml_tool() -> ToolRef {
    nmap_xml_tool_with_store(Arc::new(Neo4jGraphStore::default()))
}

/// Unattached tool list. Role inventories do not register this name.
pub fn nmap_xml_tools() -> Vec<ToolRef> {
    vec![nmap_xml_tool()]
}

#[cfg(test)]
mod tests;
