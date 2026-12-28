//! Reads the live session's diagnostics without changing anything.

use std::time::Duration;

use serde_json::Value;

use crate::commands::plan_mode::assert_red_approved;
use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::Request;
use crate::js;
use crate::signal::AbortSignal;
use crate::utils::run_controls::describe_run_controls;
use crate::utils::thread_store::read_thread_snapshot;

const UNREADABLE: &str = "unavailable (checkpoint read failed or session scope mismatch)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginResolution {
    pub source: String,
    pub value: Option<String>,
    pub enabled: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDoctor {
    pub controls: String,
    pub scope: String,
    pub checkpoint: String,
    pub opplan_revision: String,
    pub workflow_pins: Vec<String>,
    pub pending: String,
    pub bundles: String,
    pub plugin_resolution: Option<PluginResolution>,
}

fn strings(values: &[Value]) -> impl Iterator<Item = String> + '_ {
    values.iter().filter_map(Value::as_str).map(String::from)
}

fn plugin_resolution(value: &Value) -> Option<PluginResolution> {
    Some(PluginResolution {
        source: value["source"].as_str()?.into(),
        value: value["value"].as_str().map(Into::into),
        enabled: strings(value["enabled"].as_array()?).collect(),
    })
}

/// A workflow snapshot's identity, without its content.
fn pin(value: &Value) -> Option<String> {
    let parsed = value.as_str().and_then(|text| js::parse(text).ok());
    let snapshot = parsed.as_ref().unwrap_or(value);
    let text = |name: &str| snapshot.get(name)?.as_str();
    let (id, version, digest) = (text("id")?, text("version")?, text("sha256")?);
    let is_digest = digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    is_digest.then(|| format!("{id}@{version} sha256:{digest}"))
}

async fn read_bundles(host: &Host) -> Result<(String, Option<PluginResolution>)> {
    let api_url = host.env.api_url();
    let request = Request::get(format!("{api_url}/_decepticon/bundles"));
    let response = host
        .fetch_api(
            request,
            &api_url,
            &AbortSignal::timeout(Duration::from_secs(10)),
        )
        .await?;
    if !response.ok() {
        return Err(Error::new(format!("HTTP {}", response.status())));
    }
    let data = response.json().await?;
    let bundles = data["bundles"]
        .as_array()
        .ok_or_else(|| Error::new("Invalid bundle response"))?;
    let describe = |bundle: &Value| {
        let state = if bundle["enabled"].as_bool()? {
            "enabled"
        } else {
            "disabled"
        };
        Some(format!("{}: {state}", bundle["name"].as_str()?))
    };
    let listed: Vec<String> = bundles.iter().filter_map(describe).take(64).collect();
    let listed = if listed.is_empty() {
        "none registered".into()
    } else {
        listed.join(", ")
    };
    Ok((listed, plugin_resolution(&data["resolution"])))
}

pub async fn read_session_doctor(host: &Host, thread_id: Option<&str>) -> SessionDoctor {
    let scope = match assert_red_approved(&host.env) {
        Ok(()) => "machine scope ready (runtime enforces targets and authorized windows)",
        Err(_) => "machine scope unavailable or invalid; Red remains gated",
    };
    let snapshot = async {
        match thread_id {
            Some(id) => read_thread_snapshot(host, id).await,
            None => Ok(Value::Null),
        }
    };
    let (snapshot, bundles) = futures::join!(snapshot, read_bundles(host));
    let missing = if snapshot.is_err() {
        UNREADABLE
    } else {
        "not yet recorded"
    };
    let readable = snapshot.is_ok();
    let state = snapshot.unwrap_or_default();
    let values = &state["values"];
    let pins = [
        &values["workflow_snapshot"],
        &values["planning_workflow_snapshot"],
    ];
    let (bundles, plugin_resolution) =
        bundles.unwrap_or_else(|_| ("unavailable (runtime bundle read failed)".into(), None));
    SessionDoctor {
        scope: scope.into(),
        controls: describe_run_controls(values.get("run_controls")),
        checkpoint: state["checkpoint"]["checkpoint_id"]
            .as_str()
            .unwrap_or(missing)
            .into(),
        opplan_revision: match &values["plan_revision"] {
            revision @ Value::Number(_) => js::string(revision),
            _ => missing.into(),
        },
        workflow_pins: pins.into_iter().filter_map(pin).collect(),
        pending: if readable {
            pending(&state)
        } else {
            missing.into()
        },
        bundles,
        plugin_resolution,
    }
}

fn pending(state: &Value) -> String {
    let list = |name: &str| {
        state[name]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let next: Vec<String> = strings(list("next")).take(32).collect();
    let next = if next.is_empty() {
        "none".into()
    } else {
        next.join(", ")
    };
    format!("{} task(s); next {next}", list("tasks").len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pins_only_snapshots_with_a_sha256_digest() {
        let digest = "0a".repeat(32);
        let snapshot = |sha: &str| json!({"id": "red", "version": "2", "sha256": sha});
        let shown = Some(format!("red@2 sha256:{digest}"));
        assert_eq!(pin(&snapshot(&digest)), shown);
        assert_eq!(pin(&json!(snapshot(&digest).to_string())), shown);
        assert_eq!(pin(&snapshot(&digest.to_uppercase())), None);
        assert_eq!(pin(&snapshot("0a")), None);
        assert_eq!(pin(&json!({"id": "red", "sha256": digest})), None);
        assert_eq!(pin(&json!("not json")), None);
    }
}
