use std::collections::BTreeSet;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use decepticon_quantum_runtime::engagement::scope::normalize_scope;
use decepticon_quantum_runtime::trusted_state;
use serde_json::{Value, json};

use super::workspace::resolve_workspace_path_at;

const MAX_DISCOVERED: usize = 500;

#[derive(Debug)]
pub(crate) enum ProvisionError {
    Binding(String),
    Scope(String),
}

pub(crate) async fn provision_engagement(
    engagement_name: &str,
    targets: &[String],
    out_of_scope: &[String],
    runtime_root: &Path,
) -> Result<String, ProvisionError> {
    let workspace_path = resolve_workspace_path_at(engagement_name, runtime_root)
        .map_err(ProvisionError::Binding)?;
    materialize_engagement_roe(engagement_name, targets, out_of_scope, &workspace_path)
        .await
        .map_err(ProvisionError::Scope)?;
    Ok(workspace_path)
}

async fn materialize_engagement_roe(
    engagement_name: &str,
    targets: &[String],
    out_of_scope: &[String],
    workspace_path: &str,
) -> Result<(), String> {
    let trusted = trusted_state::directory(Path::new(workspace_path))?;
    materialize_engagement_roe_at(
        engagement_name,
        targets,
        out_of_scope,
        workspace_path,
        trusted.as_deref(),
    )
    .await
}

async fn materialize_engagement_roe_at(
    engagement_name: &str,
    targets: &[String],
    out_of_scope: &[String],
    workspace_path: &str,
    trusted: Option<&Path>,
) -> Result<(), String> {
    let expanded = expand_targets(targets).await;
    let scope = normalize_scope(&expanded, out_of_scope)?;
    let workspace = Path::new(workspace_path);
    if let Some(trusted) = trusted {
        // The runtime sees trusted authorization as read-only. It may reuse
        // an already approved scope, but it must not claim that a new
        // workspace-only document grants authority.
        let approved = trusted_state::roe_bytes_from_dir(workspace, trusted).map_err(|error| {
            format!(
                "host-approved RoE is required before MCP can start this engagement: {error}; create or import the scope through the launcher or TUI"
            )
        })?;
        let document: Value = serde_json::from_slice(&approved)
            .map_err(|_| "host-approved RoE is not valid JSON".to_string())?;
        if document.get("engagement_name").and_then(Value::as_str) != Some(engagement_name) {
            return Err("host-approved RoE belongs to a different engagement".into());
        }
        let targets_in = scope_targets(&document, "in_scope")
            .ok_or("host-approved RoE is missing in_scope targets")?;
        let targets_out = scope_targets(&document, "out_of_scope")
            .ok_or("host-approved RoE is missing out_of_scope targets")?;
        if targets_in != scope.in_scope.iter().cloned().collect()
            || targets_out != scope.out_of_scope.iter().cloned().collect()
        {
            return Err(
                "requested targets differ from the host-approved RoE; create a new engagement through the launcher or TUI"
                    .into(),
            );
        }
        return Ok(());
    }
    let plan = PathBuf::from(workspace_path).join("plan");
    std::fs::create_dir_all(&plan)
        .map_err(|error| format!("cannot create plan directory: {error}"))?;
    let destination = plan.join("roe.json");
    if destination.is_symlink() {
        return Err("plan/roe.json must not be a symlink.".into());
    }
    if destination.exists() {
        return Ok(());
    }
    let payload = serde_json::to_vec_pretty(&json!({
        "engagement_name": engagement_name,
        "machine_enforcement": {
            "in_scope": scope.in_scope,
            "out_of_scope": scope.out_of_scope,
        }
    }))
    .map_err(|error| format!("cannot encode RoE: {error}"))?;
    let staged = plan.join(format!(".roe-{}", uuid::Uuid::new_v4()));
    let write_result = (|| {
        let mut file =
            std::fs::File::create(&staged).map_err(|error| format!("cannot stage RoE: {error}"))?;
        file.write_all(&payload)
            .map_err(|error| format!("cannot stage RoE: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("cannot stage RoE: {error}"))?;
        std::fs::rename(&staged, &destination)
            .map_err(|error| format!("cannot publish RoE: {error}"))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    write_result
}

fn scope_targets(document: &Value, key: &str) -> Option<BTreeSet<String>> {
    document
        .get("machine_enforcement")?
        .get(key)?
        .as_array()?
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect()
}

async fn expand_targets(targets: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in targets {
        for fragment in raw.split(|ch: char| ch == ',' || ch.is_whitespace()) {
            if !fragment.is_empty() && !out.iter().any(|item| item == fragment) {
                out.push(fragment.to_owned());
            }
        }
    }
    let originals = out.clone();
    for target in originals {
        let candidate = normalize_candidate(&target);
        let root = if is_plain_hostname(&candidate) {
            candidate.clone()
        } else {
            wildcard_base(&candidate)
        };
        if root.is_empty() {
            continue;
        }
        for host in discover_subdomains(&root).await {
            if (wildcard_base(&candidate).is_empty() || glob_matches(&candidate, &host))
                && !out.iter().any(|item| item == &host)
            {
                out.push(host);
            }
        }
    }
    out
}

async fn discover_subdomains(root: &str) -> Vec<String> {
    let root = root.trim().trim_end_matches('.').to_ascii_lowercase();
    if !is_plain_hostname(&root) {
        return Vec::new();
    }
    let url = format!(
        "https://crt.sh/?q={}&output=json",
        urlencoding_query(&format!("%.{root}"))
    );
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("decepticon-roe/1")
        .build()
    {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let body = match client.get(url).send().await {
        Ok(response) => match response.text().await {
            Ok(text) => text,
            Err(_) => return Vec::new(),
        },
        Err(_) => return Vec::new(),
    };
    let entries: serde_json::Value = match serde_json::from_str(&body) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    let suffix = format!(".{root}");
    let mut found = Vec::new();
    if let Some(rows) = entries.as_array() {
        for entry in rows {
            let name_value = entry
                .get("name_value")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            for name in name_value.split('\n') {
                let host = name
                    .trim()
                    .trim_start_matches("*.")
                    .trim_end_matches('.')
                    .to_ascii_lowercase();
                if host.is_empty() || host.contains('*') {
                    continue;
                }
                if (host == root || host.ends_with(&suffix))
                    && !found.iter().any(|item| item == &host)
                {
                    found.push(host);
                    if found.len() >= MAX_DISCOVERED {
                        return found;
                    }
                }
            }
        }
    }
    found
}

fn urlencoding_query(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn is_plain_hostname(target: &str) -> bool {
    if target.is_empty()
        || target.contains('*')
        || target.contains('?')
        || target.contains('/')
        || target.contains("://")
    {
        return false;
    }
    target.parse::<IpAddr>().is_err() && target.contains('.')
}

fn normalize_candidate(target: &str) -> String {
    normalize_scope(&[target.to_owned()], &[])
        .ok()
        .and_then(|scope| scope.in_scope.into_iter().next())
        .unwrap_or_else(|| target.trim().to_ascii_lowercase())
}

fn wildcard_base(pattern: &str) -> String {
    let value = pattern.trim();
    let Some(base) = value.strip_prefix("*.") else {
        return String::new();
    };
    let base = base.trim_end_matches('.').to_ascii_lowercase();
    if base.is_empty() || base.contains(['*', '?', ':', '/']) || base.split('.').any(str::is_empty)
    {
        String::new()
    } else {
        base
    }
}

fn glob_matches(pattern: &str, host: &str) -> bool {
    let Some(base) = pattern.strip_prefix("*.") else {
        return pattern == host;
    };
    host.ends_with(&format!(".{base}")) && host != base
}

pub(crate) fn materialize_blue_config(blue_target: &str) -> Result<(), String> {
    let _ = blue_target;
    Err(
        "Blue engagement configuration requires the AutoBot package. Install it with: pip install decepticon[blue]  (or install autobot from the BitterSecurity/AutoBot repository)"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_roe_and_does_not_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let path = provision_engagement("eng-a", &["192.0.2.10".into()], &[], root.path())
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        let roe = PathBuf::from(&path).join("plan/roe.json");
        let first = std::fs::read_to_string(&roe).unwrap();
        assert!(first.contains("192.0.2.10"));
        std::fs::write(&roe, "{\"reviewed\":true}").unwrap();
        provision_engagement("eng-a", &["192.0.2.77".into()], &[], root.path())
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            std::fs::read_to_string(&roe).unwrap(),
            "{\"reviewed\":true}"
        );
    }

    #[tokio::test]
    async fn refuses_when_no_target_can_be_derived() {
        let root = tempfile::tempdir().unwrap();
        let error = provision_engagement("eng-a", &["*..".into()], &[], root.path())
            .await
            .unwrap_err();
        let ProvisionError::Scope(message) = error else {
            panic!("empty scope must be a scope error");
        };
        assert!(message.contains("in-scope") || message.contains("scope"));
    }

    #[tokio::test]
    async fn trusted_scope_must_exist_before_mcp_reports_success() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace/eng-a");
        let trusted = root.path().join("trusted/eng-a");
        let path = workspace.to_str().unwrap();
        let targets = ["192.0.2.10".to_owned()];
        let error = materialize_engagement_roe_at("eng-a", &targets, &[], path, Some(&trusted))
            .await
            .unwrap_err();
        assert!(error.contains("host-approved RoE"));
        assert!(!workspace.join("plan/roe.json").exists());

        std::fs::create_dir_all(workspace.join("plan")).unwrap();
        std::fs::create_dir_all(&trusted).unwrap();
        let approved = br#"{"engagement_name":"eng-a","machine_enforcement":{"in_scope":["192.0.2.10"],"out_of_scope":[]}}"#;
        std::fs::write(workspace.join("plan/roe.json"), approved).unwrap();
        std::fs::write(trusted.join("roe.json"), approved).unwrap();
        materialize_engagement_roe_at("eng-a", &targets, &[], path, Some(&trusted))
            .await
            .expect("matching host-approved scope may be reused");

        let different = ["192.0.2.77".to_owned()];
        let error = materialize_engagement_roe_at("eng-a", &different, &[], path, Some(&trusted))
            .await
            .unwrap_err();
        assert!(error.contains("requested targets differ"));

        let wrong_name = br#"{"engagement_name":"eng-b","machine_enforcement":{"in_scope":["192.0.2.10"],"out_of_scope":[]}}"#;
        std::fs::write(workspace.join("plan/roe.json"), wrong_name).unwrap();
        std::fs::write(trusted.join("roe.json"), wrong_name).unwrap();
        let error = materialize_engagement_roe_at("eng-a", &targets, &[], path, Some(&trusted))
            .await
            .unwrap_err();
        assert!(error.contains("different engagement"));

        std::fs::write(workspace.join("plan/roe.json"), b"changed by sandbox").unwrap();
        assert!(
            materialize_engagement_roe_at("eng-a", &targets, &[], path, Some(&trusted))
                .await
                .is_err()
        );
    }

    #[test]
    fn blue_target_fails_closed_without_autobot() {
        let error = materialize_blue_config("lab").unwrap_err();
        assert!(error.contains("AutoBot"));
    }
}
