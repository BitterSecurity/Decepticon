//! Check that cited evidence can be read through the run-scoped backend.

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::BackendRef;
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;

fn normalized_path(reference: &str) -> Result<String, String> {
    if !reference.starts_with("/workspace/") {
        return Err(format!(
            "Evidence path must be under /workspace: {reference}"
        ));
    }
    let mut parts = Vec::new();
    for part in reference.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let path = format!("/{}", parts.join("/"));
    if !path.starts_with("/workspace/") {
        return Err(format!(
            "Evidence path must be under /workspace: {reference}"
        ));
    }
    Ok(path)
}

pub async fn error(
    backend: &BackendRef,
    runtime: &ToolRuntime,
    references: &[String],
) -> Option<String> {
    let workspace = runtime
        .state
        .get("workspace_path")
        .and_then(serde_json::Value::as_str);
    if workspace.is_none_or(str::is_empty) {
        return Some("No engagement workspace backend is configured".into());
    }
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    for reference in references {
        let path = match normalized_path(reference) {
            Ok(path) => path,
            Err(error) => return Some(error),
        };
        match backend.read(&mut cx, &path, 0, 1).await {
            Err(error) => return Some(format!("Cannot read evidence {path}: {error}")),
            Ok(result) => {
                if let Some(error) = result.error {
                    return Some(format!("Cannot read evidence {path}: {error}"));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_only_within_workspace() {
        assert_eq!(
            normalized_path("/workspace/plan/../recon/./proof.md").unwrap(),
            "/workspace/recon/proof.md"
        );
        assert_eq!(
            normalized_path("/workspace/../etc/passwd").unwrap_err(),
            "Evidence path must be under /workspace: /workspace/../etc/passwd"
        );
        assert!(normalized_path("/other/proof.md").is_err());
    }
}
