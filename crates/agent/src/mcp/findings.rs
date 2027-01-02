use std::path::Path;

use serde_json::{Value, json};

use super::workspace::{resolve_workspace_path_at, valid_label};

const SEVERITY_TO_LEVEL: [(&str, &str); 4] = [
    ("critical", "error"),
    ("high", "error"),
    ("medium", "warning"),
    ("low", "note"),
];

pub(crate) fn engagement_findings(
    engagement_name: &str,
    include_sarif: bool,
    runtime_root: &Path,
) -> Result<Value, String> {
    if !valid_label(engagement_name) {
        return Ok(empty_findings(engagement_name));
    }
    let workspace = resolve_workspace_path_at(engagement_name, runtime_root)?;
    let graph_path = Path::new(&workspace).join("graph.json");
    if graph_path.exists() {
        let text = std::fs::read_to_string(&graph_path)
            .map_err(|error| format!("cannot read graph.json: {error}"))?;
        let graph: Value =
            serde_json::from_str(&text).map_err(|error| format!("invalid graph.json: {error}"))?;
        let results = sarif_results(&graph);
        let mut counts = serde_json::Map::new();
        for result in &results {
            let level = result
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_owned();
            let next = counts.get(&level).and_then(Value::as_u64).unwrap_or(0) + 1;
            counts.insert(level, json!(next));
        }
        return Ok(json!({
            "engagement_name": engagement_name,
            "available": true,
            "result_count": results.len(),
            "level_counts": counts,
            "sarif": if include_sarif { json!(sarif_doc(engagement_name, results)) } else { Value::Null },
        }));
    }
    let canonical = load_canonical(&workspace);
    if canonical.is_empty() {
        return Ok(empty_findings(engagement_name));
    }
    let mut counts = serde_json::Map::new();
    for (_, level) in &canonical {
        let next = counts.get(level).and_then(Value::as_u64).unwrap_or(0) + 1;
        counts.insert(level.clone(), json!(next));
    }
    Ok(json!({
        "engagement_name": engagement_name,
        "available": true,
        "result_count": canonical.len(),
        "level_counts": counts,
        "sarif": Value::Null,
    }))
}

pub(crate) fn findings_available(engagement_name: &str, runtime_root: &Path) -> bool {
    if !valid_label(engagement_name) {
        return false;
    }
    let Ok(workspace) = resolve_workspace_path_at(engagement_name, runtime_root) else {
        return false;
    };
    Path::new(&workspace).join("graph.json").exists() || !load_canonical(&workspace).is_empty()
}

fn empty_findings(engagement_name: &str) -> Value {
    json!({
        "engagement_name": engagement_name,
        "available": false,
        "result_count": 0,
        "level_counts": {},
        "sarif": Value::Null,
    })
}

fn load_canonical(workspace: &str) -> Vec<(String, String)> {
    let dir = Path::new(workspace).join("findings");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    let mut names: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    names.sort();
    for path in names {
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        if let Some(level) = parse_finding(&path) {
            parsed.push((path.display().to_string(), level));
        }
    }
    parsed
}

fn parse_finding(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".md")?;
    let mut severity = SEVERITY_TO_LEVEL
        .iter()
        .find(|(known, _)| stem.starts_with(&format!("{known}_")))
        .map(|(known, _)| (*known).to_owned())
        .or_else(|| stem.starts_with("FIND-").then(|| "info".to_owned()))?;
    if let Ok(text) = std::fs::read_to_string(path)
        && text.starts_with("---")
    {
        let mut lines = text.lines();
        lines.next();
        let mut front = Vec::new();
        for line in lines {
            if line == "---" {
                break;
            }
            front.push(line);
        }
        if let Ok(meta) = serde_yaml::from_str::<Value>(&front.join("\n"))
            && let Some(declared) = meta.get("severity").and_then(Value::as_str)
        {
            let declared = declared.to_ascii_lowercase();
            if SEVERITY_TO_LEVEL
                .iter()
                .any(|(known, _)| *known == declared)
            {
                severity = declared;
            }
        }
    }
    Some(level_for(&severity).to_owned())
}

fn level_for(severity: &str) -> &'static str {
    SEVERITY_TO_LEVEL
        .iter()
        .find(|(known, _)| *known == severity)
        .map(|(_, level)| *level)
        .unwrap_or("none")
}

fn sarif_results(graph: &Value) -> Vec<Value> {
    let nodes = graph
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    nodes
        .into_iter()
        .filter(|node| {
            node.get("kind")
                .or_else(|| node.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("finding"))
        })
        .map(|node| {
            let props = node.get("properties").cloned().unwrap_or(json!({}));
            let severity = props
                .get("severity")
                .or_else(|| node.get("severity"))
                .and_then(Value::as_str)
                .unwrap_or("medium");
            json!({
                "ruleId": node.get("id").and_then(Value::as_str).unwrap_or("finding"),
                "level": level_for(&severity.to_ascii_lowercase()),
                "message": { "text": node.get("title").or_else(|| node.get("name")).and_then(Value::as_str).unwrap_or("finding") },
            })
        })
        .collect()
}

fn sarif_doc(engagement_name: &str, results: Vec<Value>) -> Value {
    json!({
        "version": "2.1.0",
        "$schema": "https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.json",
        "runs": [{
            "tool": { "driver": { "name": "Decepticon", "informationUri": "https://decepticon.red" } },
            "invocations": [{ "executionSuccessful": true }],
            "results": results,
            "properties": { "engagement_name": engagement_name }
        }]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_when_runtime_root_is_missing() {
        let error = engagement_findings("eng-a", false, Path::new("/no/such/decepticon-workspace"))
            .unwrap_err();
        assert!(error.contains("not available"));
    }

    #[test]
    fn invalid_label_returns_empty_findings() {
        let root = tempfile::tempdir().unwrap();
        let payload = engagement_findings("../x", false, root.path()).unwrap();
        assert_eq!(payload["available"], false);
    }
}
