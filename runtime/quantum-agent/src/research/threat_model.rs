//! The threat model every agent shares, one file per normalized target.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::evidence::python_repr;
use crate::python_tool::{
    UNBOUND, error_json, now_seconds, object, os_error, pretty, python_error, python_tool, strip,
    text_arg, type_name,
};
use crate::python_url::{UrlParts, urlsplit};

const MAX_SIZE: usize = 512 * 1024;
const MIN_LENGTH: usize = 400;
const MAX_AMENDMENTS: usize = 40;
const REQUIRED_SECTIONS: [&str; 4] = [
    "Overview",
    "Trust Boundaries",
    "Attack Surface",
    "Severity Calibration",
];
/// Schemes for which Python's `urlparse` cuts `;params` off the path.
const PARAMS_SCHEMES: [&str; 16] = [
    "", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu",
    "sip", "sips", "mms", "sftp", "tel",
];

static MODELS_LOCK: Mutex<()> = Mutex::new(());
static CREDENTIALS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("://[^@]+@").expect("valid regex"));
static SCP_REMOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^git@([^:]+):(.+?)(\.git)?$").expect("valid regex"));

fn value_error(message: &str) -> Fail {
    python_error("ValueError", message)
}

/// Splits a URL as Python's `urlparse` does; gives `(netloc, path)`.
fn split_url(target: &str) -> Result<(String, String), Fail> {
    let UrlParts {
        scheme,
        netloc,
        path,
        ..
    } = urlsplit(target)?;
    let mut path = path.as_str();
    if PARAMS_SCHEMES.contains(&scheme.as_str()) {
        let last_segment = path.rfind('/').unwrap_or(0);
        if let Some(params) = path[last_segment..].find(';') {
            path = &path[..last_segment + params];
        }
    }
    // A target without a scheme is not a URL, even when it starts with `//`.
    let netloc = if scheme.is_empty() {
        String::new()
    } else {
        netloc
    };
    Ok((netloc, path.into()))
}

/// The lower-cased host and the port, when the URL has a host.
fn host_and_port(netloc: &str) -> Result<Option<(String, u16)>, Fail> {
    let address = netloc.rsplit('@').next().unwrap_or(netloc);
    let (host, port) = match address.split_once('[') {
        Some((_, bracketed)) => {
            let (host, rest) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            (host, rest.split_once(':').map_or("", |(_, port)| port))
        }
        None => address.split_once(':').unwrap_or((address, "")),
    };
    if host.is_empty() {
        return Ok(None);
    }
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(value_error(&format!(
            "Port could not be cast to integer value as {}",
            python_repr(&json!(port))
        )));
    }
    let digits = port.trim_start_matches('0');
    let port = if digits.is_empty() {
        0
    } else {
        digits
            .parse()
            .map_err(|_| value_error("Port out of range 0-65535"))?
    };
    Ok(Some((host.to_lowercase(), port)))
}

/// Git remotes, URLs and paths of one target collapse to one key.
fn normalize_target(target: &str) -> Result<String, Fail> {
    let mut target = CREDENTIALS.replace_all(strip(target), "://").into_owned();
    if let Some(remote) = SCP_REMOTE.captures(&target) {
        target = format!("https://{}/{}", &remote[1], &remote[2]);
    }
    let target = target.strip_suffix(".git").unwrap_or(&target);
    let (netloc, path) = split_url(target)?;
    if let Some((host, port)) = host_and_port(&netloc)? {
        let port = match port {
            0 | 80 | 443 => String::new(),
            port => format!(":{port}"),
        };
        return Ok(format!("{host}{port}{}", path.trim_end_matches('/')));
    }
    let local = if target.is_empty() { "." } else { target };
    if let Ok(resolved) = fs::canonicalize(local) {
        return Ok(resolved.to_string_lossy().into_owned());
    }
    Ok(target.to_lowercase().trim_matches('/').into())
}

fn model_file(workspace: &Path, key: &str) -> PathBuf {
    let safe: String = key
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => ch,
            _ => '_',
        })
        .take(200)
        .collect();
    workspace.join("threat_models").join(format!("{safe}.json"))
}

fn write_model(path: &Path, model: &Value) -> Result<(), Fail> {
    let staged = path.with_extension("tmp");
    fs::write(&staged, pretty(model)).map_err(os_error)?;
    fs::rename(&staged, path).map_err(os_error)
}

fn get(workspace: &Path, target: &str) -> Result<String, Fail> {
    let normalized = normalize_target(target)?;
    let path = model_file(workspace, &normalized);
    if !path.exists() {
        return Ok(pretty(
            &json!({"exists": false, "target": target, "normalized": normalized}),
        ));
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return Ok(error_json(error.to_string())),
    };
    let text = String::from_utf8(bytes)
        .map_err(|error| python_error("UnicodeDecodeError", error.to_string()))?;
    match serde_json::from_str(&text) {
        Ok(Value::Object(model)) => {
            let mut reply = Map::from_iter([("exists".to_string(), json!(true))]);
            reply.extend(model);
            Ok(pretty(&Value::Object(reply)))
        }
        Ok(other) => Err(python_error(
            "TypeError",
            format!("'{}' object is not a mapping", type_name(&other)),
        )),
        Err(error) => Ok(error_json(error.to_string())),
    }
}

fn save(workspace: &Path, target: &str, content: &str) -> Result<String, Fail> {
    let length = content.chars().count();
    if length < MIN_LENGTH {
        return Ok(error_json(format!(
            "content too short ({length} chars, min {MIN_LENGTH})"
        )));
    }
    if content.len() > MAX_SIZE {
        return Ok(error_json(format!("content exceeds {MAX_SIZE} bytes")));
    }
    let lowered = content.to_lowercase();
    let missing: Vec<_> = REQUIRED_SECTIONS
        .into_iter()
        .filter(|section| !lowered.contains(&section.to_lowercase()))
        .collect();
    if !missing.is_empty() {
        return Ok(pretty(&json!({
            "error": format!("missing required sections: {}", python_repr(&json!(missing))),
            "required": REQUIRED_SECTIONS,
        })));
    }
    let normalized = normalize_target(target)?;
    fs::create_dir_all(workspace.join("threat_models")).map_err(os_error)?;
    write_model(
        &model_file(workspace, &normalized),
        &json!({
            "target": target,
            "normalized_key": normalized,
            "content": content,
            "created_at": now_seconds(),
            "amendments": [],
        }),
    )?;
    Ok(pretty(
        &json!({"saved": true, "target": target, "size": length}),
    ))
}

fn amend(workspace: &Path, target: &str, args: &Map<String, Value>) -> Result<String, Fail> {
    let addendum = text_arg(args, "addendum", "");
    if strip(addendum).is_empty() {
        return Ok(error_json("empty addendum"));
    }
    let path = model_file(workspace, &normalize_target(target)?);
    if !path.exists() {
        return Ok(error_json(
            "no threat model exists for this target; use save_threat_model first",
        ));
    }
    let text = fs::read_to_string(&path).map_err(os_error)?;
    let mut model: Value = serde_json::from_str(&text)
        .map_err(|error| python_error("JSONDecodeError", error.to_string()))?;
    object(&model)?;
    if model.get("amendments").is_none() {
        model["amendments"] = json!([]);
    }
    let amendments = match &mut model["amendments"] {
        Value::Array(amendments) => amendments,
        other => {
            let kind = match other {
                Value::String(_) | Value::Object(_) => "AttributeError",
                _ => "TypeError",
            };
            return Err(python_error(kind, "amendments is not a list"));
        }
    };
    if amendments.len() >= MAX_AMENDMENTS {
        return Ok(error_json(format!(
            "max amendments ({MAX_AMENDMENTS}) reached; re-save the full model"
        )));
    }
    amendments.push(json!({
        "text": addendum,
        "agent": text_arg(args, "agent_name", ""),
        "added_at": now_seconds(),
    }));
    let total = amendments.len();
    write_model(&path, &model)?;
    Ok(pretty(&json!({"amended": true, "total_amendments": total})))
}

fn call(name: &str, workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let Some(workspace) = workspace else {
        return Ok(error_json(UNBOUND));
    };
    let _guard = MODELS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target = text_arg(args, "target", "");
    match name {
        "get_threat_model" => get(workspace, target),
        "save_threat_model" => save(workspace, target, text_arg(args, "content", "")),
        "amend_threat_model" => amend(workspace, target, args),
        _ => Err(value_error(&format!("unknown tool: {name}"))),
    }
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        python_tool(
            "get_threat_model",
            "Retrieve the shared threat model for a target.\n\nWHEN TO USE: Before starting any testing on a target. Read the shared\nthreat model to understand trust boundaries, attack surface, and\nseverity calibration agreed by the team.",
            &[("target", None)],
            call,
        ),
        python_tool(
            "save_threat_model",
            "Save or replace the shared threat model for a target.\n\nWHEN TO USE: After initial reconnaissance, create the canonical threat\nmodel that all agents will reference. Must include 4 sections:\nOverview, Trust Boundaries, Attack Surface, Severity Calibration.\n\nArgs:\n    target: The target identifier\n    content: The threat model text (min 400 chars, must contain all 4 required sections)",
            &[("target", None), ("content", None)],
            call,
        ),
        python_tool(
            "amend_threat_model",
            "Append an amendment to the existing threat model.\n\nWHEN TO USE: When new information surfaces during testing that changes\nthe threat model (new trust boundary, attack surface expansion, etc.).\nAmendments are append-only and attributed.",
            &[
                ("target", None),
                ("addendum", None),
                ("agent_name", Some(json!(""))),
            ],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn threat_model_tools_match_recorded_python_calls() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/threat_model.json"),
            &tools(),
            call,
        );
    }

    #[test]
    fn existing_local_path_resolves_to_one_key() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("a")).unwrap();
        let indirect = root.path().join("a").join("..").join("a");
        assert_eq!(
            normalize_target(indirect.to_str().unwrap()).unwrap(),
            normalize_target(root.path().join("a").to_str().unwrap()).unwrap()
        );
    }

    #[test]
    fn corrupt_model_is_reported_not_treated_as_absent() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir(workspace.path().join("threat_models")).unwrap();
        fs::write(workspace.path().join("threat_models/x.json"), "{").unwrap();
        let reply: Value = serde_json::from_str(&get(workspace.path(), "x").unwrap()).unwrap();
        assert!(reply["error"].is_string(), "{reply}");
        assert!(reply.get("exists").is_none());
    }

    #[tokio::test]
    async fn graph_call_saves_in_the_bound_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let content = REQUIRED_SECTIONS.join("\n").repeat(8);
        let args = json!({"target": "https://Example.com/", "content": content});
        let reply = parity::invoke_in_graph(
            tools(),
            "save_threat_model",
            args.clone(),
            Some(workspace.path()),
        )
        .await;
        assert!(reply.contains("\"saved\": true"), "{reply}");
        assert!(
            workspace
                .path()
                .join("threat_models/example.com.json")
                .is_file()
        );
        let unbound = parity::invoke_in_graph(tools(), "save_threat_model", args, None).await;
        assert!(unbound.contains(UNBOUND), "{unbound}");
    }
}
