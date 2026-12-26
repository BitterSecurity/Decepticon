//! Diff-scoped testing: what changed between two git refs, and what to test.

use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};
use tokio::process::Command;
use tokio::time::timeout;

use super::probe_host::{ProbeCall, probe_tool};
use super::python_text::{iterate, split_lines, text_method};
use crate::evidence::python_repr;
use crate::python_tool::{
    UNBOUND, error_json, item, object, os_error, pretty, python_error, strip, text_arg, truthy,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const SECURITY_WORDS: [&str; 22] = [
    "auth",
    "login",
    "session",
    "token",
    "password",
    "crypto",
    "permission",
    "access",
    "security",
    "middleware",
    "guard",
    "policy",
    "rbac",
    "acl",
    "oauth",
    "jwt",
    "cors",
    "csrf",
    "sanitiz",
    "validat",
    "escap",
    "encod",
];
const CONFIG_ENDINGS: [&str; 9] = [
    ".env",
    ".env.example",
    "docker-compose.yml",
    "dockerfile",
    ".yaml",
    ".yml",
    ".toml",
    ".ini",
    ".cfg",
];
const ROUTE_WORDS: [&str; 7] = [
    "route",
    "controller",
    "handler",
    "endpoint",
    "api",
    "view",
    "resolver",
];
const CODE_EXTENSIONS: [&str; 10] = [
    ".py", ".js", ".ts", ".go", ".rs", ".java", ".rb", ".php", ".cs", ".sol",
];
/// Words in a file name, and the tests each group calls for.
const NAME_TESTS: [(&[&str], &[&str]); 6] = [
    (
        &["auth", "login", "session", "password"],
        &[
            "authentication_bypass",
            "session_fixation",
            "credential_exposure",
        ],
    ),
    (
        &["api", "route", "controller", "handler"],
        &[
            "injection",
            "idor",
            "broken_access_control",
            "rate_limiting",
        ],
    ),
    (
        &["upload", "file"],
        &["file_upload_bypass", "path_traversal"],
    ),
    (&["template", "render", "view"], &["xss", "ssti"]),
    (
        &["query", "sql", "db", "model"],
        &["sql_injection", "nosql_injection"],
    ),
    (&["redirect", "url", "link"], &["open_redirect", "ssrf"]),
];

fn contains_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

/// Python `Path(path).suffix`.
fn suffix(path: &str) -> &str {
    let name = path
        .split('/')
        .rfind(|part| !part.is_empty() && *part != ".")
        .unwrap_or("");
    match name.rfind('.') {
        Some(at) if at > 0 && at + 1 < name.len() => &name[at..],
        _ => "",
    }
}

fn is_security_relevant(path: &str, extension: &str) -> bool {
    let path = path.to_lowercase();
    contains_any(&path, &SECURITY_WORDS)
        || CONFIG_ENDINGS.iter().any(|ending| path.ends_with(ending))
        || contains_any(&path, &ROUTE_WORDS)
        || CODE_EXTENSIONS.contains(&extension)
}

fn status_name(status: &str) -> &str {
    match status.chars().next() {
        Some('A') => "added",
        Some('M') => "modified",
        Some('D') => "deleted",
        Some('R') => "renamed",
        _ => status,
    }
}

/// The changes in `git diff --name-status` output.
fn parse_changes(output: &str) -> Vec<Value> {
    split_lines(strip(output))
        .into_iter()
        .filter_map(|line| line.split_once('\t'))
        .map(|(status, file)| {
            let extension = suffix(file);
            json!({
                "status": status_name(status),
                "file": file,
                "extension": extension,
                "security_relevant": is_security_relevant(file, extension),
            })
        })
        .collect()
}

/// Runs git, or gives the text of the error that Python reports.
async fn git_diff(workspace: &Path, range: &str) -> Result<Result<Output, String>, Fail> {
    if !workspace.exists() {
        return Ok(Err(format!(
            "[Errno 2] No such file or directory: '{}'",
            workspace.display()
        )));
    }
    let args = ["diff", "--name-status", range];
    let output = Command::new("git")
        .args(args)
        .current_dir(workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match timeout(GIT_TIMEOUT, output).await {
        Err(_) => Ok(Err(format!(
            "Command '{}' timed out after 30 seconds",
            python_repr(&json!(["git", args[0], args[1], args[2]]))
        ))),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(Err("[Errno 2] No such file or directory: 'git'".into()))
        }
        Ok(Err(error)) => Err(os_error(error)),
        Ok(Ok(output)) => Ok(Ok(output)),
    }
}

async fn get_diff_scope(call: &ProbeCall, args: &Map<String, Value>) -> Result<String, Fail> {
    let Some(workspace) = &call.workspace else {
        return Ok(error_json(UNBOUND));
    };
    let base = text_arg(args, "diff_base", "main");
    let head = text_arg(args, "diff_head", "HEAD");
    let output = match git_diff(workspace, &format!("{base}...{head}")).await? {
        Ok(output) => output,
        Err(message) => return Ok(error_json(message)),
    };
    let decode = |bytes: Vec<u8>| {
        String::from_utf8(bytes)
            .map_err(|error| python_error("UnicodeDecodeError", error.to_string()))
    };
    let stdout = decode(output.stdout)?;
    let stderr = decode(output.stderr)?;
    if !output.status.success() {
        return Ok(error_json(format!("git diff failed: {}", strip(&stderr))));
    }
    let changes = parse_changes(&stdout);
    let priority: Vec<_> = changes
        .iter()
        .filter(|change| change["security_relevant"] == true)
        .map(|change| change["file"].clone())
        .collect();
    Ok(pretty(&json!({
        "total_changes": changes.len(),
        "security_relevant": priority.len(),
        "diff_base": base,
        "diff_head": head,
        "changes": changes,
        "priority_files": priority,
    })))
}

/// Python gives these in no fixed order; here each keeps its first position.
fn suggested_tests(path: &str, is_solidity: bool) -> Vec<&'static str> {
    let mut tests: Vec<&str> = Vec::new();
    for (words, group) in NAME_TESTS {
        if contains_any(path, words) {
            tests.extend(group);
        }
    }
    if is_solidity {
        tests.extend(["reentrancy", "access_control", "integer_overflow"]);
    }
    if tests.is_empty() {
        tests.push("general_code_review");
    }
    tests
}

fn plan_entry(change: &Map<String, Value>) -> Result<Value, Fail> {
    let file = item(change, "file")?;
    let path = text_method(file, "lower")?.to_lowercase();
    let is_solidity = item(change, "extension")? == ".sol";
    let status = item(change, "status")?;
    Ok(json!({
        "file": file,
        "change_type": status,
        "suggested_tests": suggested_tests(&path, is_solidity),
        "priority": if status == "added" { "high" } else { "medium" },
    }))
}

fn generate_diff_test_plan(args: &Map<String, Value>) -> Result<String, Fail> {
    let Ok(diff) = serde_json::from_str::<Value>(text_arg(args, "diff_json", "")) else {
        return Ok(error_json("invalid diff_json"));
    };
    let changes = object(&diff)?.get("changes").map_or(Ok(vec![]), iterate)?;
    let mut plan = Vec::new();
    for change in &changes {
        let change = object(change)?;
        if change.get("security_relevant").is_some_and(truthy) {
            plan.push(plan_entry(change)?);
        }
    }
    Ok(pretty(
        &json!({"total_test_targets": plan.len(), "plan": plan}),
    ))
}

fn call<'a>(
    name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(async move {
        match name {
            "get_diff_scope" => get_diff_scope(call, args).await,
            _ => generate_diff_test_plan(args),
        }
    })
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        probe_tool(
            "get_diff_scope",
            "Extract the diff scope between two git refs.\n\nWHEN TO USE: In CI/CD PR scanning mode. Identifies what changed\nso testing can focus on the security-relevant delta.\n\nArgs:\n    diff_base: Base ref (e.g. \"main\", \"origin/main\")\n    diff_head: Head ref (e.g. \"HEAD\", branch name)",
            &[("diff_base", Some("main")), ("diff_head", Some("HEAD"))],
            call,
        ),
        probe_tool(
            "generate_diff_test_plan",
            "Generate a security test plan focused on diff changes.\n\nWHEN TO USE: After get_diff_scope, generate targeted test cases\nfor the changed code.\n\nArgs:\n    diff_json: Output from get_diff_scope",
            &[("diff_json", None)],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::probe_host::LocalHost;
    use crate::research::recon_replay as replay;
    use std::sync::Arc;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_diff_scope.json");

    #[tokio::test]
    async fn diff_scope_tools_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools(), call).await;
    }

    #[tokio::test]
    async fn missing_workspace_is_reported() {
        let call = ProbeCall {
            host: Arc::new(LocalHost::default()),
            workspace: Some("/nonexistent/engagement".into()),
        };
        let reply = get_diff_scope(&call, &Map::new()).await.unwrap();
        assert!(reply.contains("[Errno 2] No such file or directory: '/nonexistent/engagement'"));
    }

    #[tokio::test]
    async fn graph_calls_return_the_plan_and_need_a_bound_workspace() {
        let args = json!({"diff_json": r#"{"changes":[{"security_relevant":true,"file":"README","extension":"","status":"added"}]}"#});
        let plan = parity::invoke_in_graph(tools(), "generate_diff_test_plan", args, None).await;
        assert!(plan.contains("general_code_review"), "{plan}");
        let scope = parity::invoke_in_graph(tools(), "get_diff_scope", json!({}), None).await;
        assert!(scope.contains(UNBOUND), "{scope}");
    }
}
