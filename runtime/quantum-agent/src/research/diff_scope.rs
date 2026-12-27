//! Unattached diff-scope tools ported from Python `DIFF_SCOPE_TOOLS`.

use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const GET_DIFF_SCOPE: &str = "get_diff_scope";
const GENERATE_DIFF_TEST_PLAN: &str = "generate_diff_test_plan";
const DEFAULT_BASE: &str = "main";
const DEFAULT_HEAD: &str = "HEAD";
const DEFAULT_WORKSPACE: &str = "/workspace";
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

const GET_DIFF_SCOPE_DOC: &str = "Extract the diff scope between two git refs.\n\nWHEN TO USE: In CI/CD PR scanning mode. Identifies what changed\nso testing can focus on the security-relevant delta.\n\nArgs:\n    diff_base: Base ref (e.g. \"main\", \"origin/main\")\n    diff_head: Head ref (e.g. \"HEAD\", branch name)";
const GENERATE_DIFF_TEST_PLAN_DOC: &str = "Generate a security test plan focused on diff changes.\n\nWHEN TO USE: After get_diff_scope, generate targeted test cases\nfor the changed code.\n\nArgs:\n    diff_json: Output from get_diff_scope";

const AUTH_KEYWORDS: &[&str] = &[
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
const CONFIG_SUFFIXES: &[&str] = &[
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
const API_KEYWORDS: &[&str] = &[
    "route",
    "controller",
    "handler",
    "endpoint",
    "api",
    "view",
    "resolver",
];
const CODE_EXTENSIONS: &[&str] = &[
    ".py", ".js", ".ts", ".go", ".rs", ".java", ".rb", ".php", ".cs", ".sol",
];

fn dump(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("diff scope json")
}

fn error_json(message: impl AsRef<str>) -> String {
    dump(&json!({"error": message.as_ref()}))
}

fn workspace() -> PathBuf {
    match env::var_os("DECEPTICON_WORKSPACE_PATH") {
        Some(value) if value.is_empty() => PathBuf::from("."),
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(DEFAULT_WORKSPACE),
    }
}

fn python_strip(text: &str) -> &str {
    text.trim()
}

fn python_suffix(filepath: &str) -> String {
    let trimmed = filepath.trim_end_matches('/');
    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if let Some(index) = name.rfind('.')
        && index > 0
        && index < name.len() - 1
    {
        name[index..].to_owned()
    } else {
        String::new()
    }
}

fn is_security_relevant(filepath: &str, ext: &str) -> bool {
    let fp = filepath.to_lowercase();
    if AUTH_KEYWORDS.iter().any(|keyword| fp.contains(keyword)) {
        return true;
    }
    if CONFIG_SUFFIXES.iter().any(|suffix| fp.ends_with(suffix)) {
        return true;
    }
    if API_KEYWORDS.iter().any(|keyword| fp.contains(keyword)) {
        return true;
    }
    CODE_EXTENSIONS.contains(&ext)
}

fn status_label(status: &str) -> Result<String, Fail> {
    let Some(first) = status.chars().next() else {
        return Err(Fail::Py("IndexError", "string index out of range".into()));
    };
    Ok(match first {
        'A' => "added".into(),
        'M' => "modified".into(),
        'D' => "deleted".into(),
        'R' => "renamed".into(),
        _ => status.to_owned(),
    })
}

fn unquote_git_path(token: &str) -> String {
    let Some(inner) = token
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return token.to_owned();
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        index += 1;
        let Some(&escaped) = bytes.get(index) else {
            return token.to_owned();
        };
        match escaped {
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'v' => out.push(0x0b),
            b'f' => out.push(0x0c),
            b'r' => out.push(b'\r'),
            b'"' | b'\\' => out.push(escaped),
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                let mut digits = 1;
                index += 1;
                while digits < 3 {
                    match bytes.get(index) {
                        Some(digit @ b'0'..=b'7') => {
                            value = (value << 3) + u32::from(digit - b'0');
                            digits += 1;
                            index += 1;
                        }
                        _ => break,
                    }
                }
                if value > 255 {
                    return token.to_owned();
                }
                out.push(value as u8);
                continue;
            }
            _ => return token.to_owned(),
        }
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| token.to_owned())
}

fn take_git_path(input: &str) -> (&str, &str) {
    if let Some(rest) = input.strip_prefix('"') {
        let bytes = rest.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index = index.saturating_add(2),
                b'"' => {
                    let end = 1 + index + 1;
                    return (&input[..end], &input[end..]);
                }
                _ => index += 1,
            }
        }
        return (input, "");
    }
    match input.find('\t') {
        Some(index) => (&input[..index], &input[index..]),
        None => (input, ""),
    }
}

fn decode_name_status_paths(field: &str) -> String {
    let mut rest = field;
    let mut decoded = Vec::new();
    while !rest.is_empty() {
        let (token, next) = take_git_path(rest);
        decoded.push(unquote_git_path(token));
        rest = match next.strip_prefix('\t') {
            Some(after_tab) => after_tab,
            None if next.is_empty() => "",
            None => return field.to_owned(),
        };
    }
    decoded.join("\t")
}

fn parse_changes(stdout: &str) -> Result<Vec<Value>, Fail> {
    let mut changes = Vec::new();
    for line in python_strip(stdout).lines() {
        let Some((status, filepath)) = line.split_once('\t') else {
            continue;
        };
        let filepath = decode_name_status_paths(filepath);
        let ext = python_suffix(&filepath);
        let mut change = Map::new();
        change.insert("status".into(), Value::String(status_label(status)?));
        change.insert("file".into(), Value::String(filepath.clone()));
        change.insert("extension".into(), Value::String(ext.clone()));
        change.insert(
            "security_relevant".into(),
            Value::Bool(is_security_relevant(&filepath, &ext)),
        );
        changes.push(Value::Object(change));
    }
    Ok(changes)
}

fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii_control() || c == '\u{7f}' => {
                out.push_str(&format!("\\x{c:02x}", c = c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn errno_message(code: i32, text: &str, filename: &str) -> String {
    format!("[Errno {code}] {text}: {}", python_repr_str(filename))
}

fn timeout_message(diff_base: &str, diff_head: &str) -> String {
    let spec = format!("{diff_base}...{diff_head}");
    format!(
        "Command '['git', 'diff', '--name-status', {}]' timed out after 30 seconds",
        python_repr_str(&spec)
    )
}

enum GitFailure {
    Caught(String),
    Raised(Fail),
}

fn spawn_failure(cwd: &Path, error: std::io::Error) -> GitFailure {
    let filename = cwd.to_string_lossy();
    if !cwd.exists() {
        return GitFailure::Caught(errno_message(2, "No such file or directory", &filename));
    }
    if cwd.is_file() {
        return GitFailure::Raised(Fail::Py(
            "NotADirectoryError",
            errno_message(20, "Not a directory", &filename),
        ));
    }
    if error.kind() == std::io::ErrorKind::NotFound {
        return GitFailure::Caught(errno_message(2, "No such file or directory", "git"));
    }
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return GitFailure::Raised(Fail::Py(
            "PermissionError",
            errno_message(13, "Permission denied", &filename),
        ));
    }
    GitFailure::Raised(Fail::Py("OSError", error.to_string()))
}

struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn decode_utf8(bytes: Vec<u8>) -> Result<String, Fail> {
    String::from_utf8(bytes).map_err(|error| {
        Fail::Py(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode bytes: {error}"),
        )
    })
}

fn run_git(diff_base: &str, diff_head: &str, cwd: &Path) -> Result<GitOutput, GitFailure> {
    let spec = format!("{diff_base}...{diff_head}");
    let mut child = Command::new("git")
        .args(["diff", "--name-status", &spec])
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| spawn_failure(cwd, error))?;
    let mut stdout = child.stdout.take().expect("git stdout");
    let mut stderr = child.stderr.take().expect("git stderr");
    let stdout_thread = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let stderr_thread = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= GIT_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(GitFailure::Caught(timeout_message(diff_base, diff_head)));
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GitFailure::Raised(Fail::Py("OSError", error.to_string())));
            }
        }
    };
    let stdout =
        decode_utf8(stdout_thread.join().unwrap_or_default()).map_err(GitFailure::Raised)?;
    let stderr =
        decode_utf8(stderr_thread.join().unwrap_or_default()).map_err(GitFailure::Raised)?;
    Ok(GitOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

pub fn get_diff_scope(diff_base: &str, diff_head: &str) -> Result<String, Fail> {
    let cwd = workspace();
    let output = match run_git(diff_base, diff_head, &cwd) {
        Ok(output) => output,
        Err(GitFailure::Caught(message)) => return Ok(error_json(message)),
        Err(GitFailure::Raised(error)) => return Err(error),
    };
    if !output.success {
        return Ok(error_json(format!(
            "git diff failed: {}",
            python_strip(&output.stderr)
        )));
    }
    let changes = parse_changes(&output.stdout)?;
    let priority_files: Vec<Value> = changes
        .iter()
        .filter(|change| change["security_relevant"] == Value::Bool(true))
        .map(|change| change["file"].clone())
        .collect();
    let mut root = Map::new();
    root.insert("total_changes".into(), json!(changes.len()));
    root.insert("security_relevant".into(), json!(priority_files.len()));
    root.insert("diff_base".into(), Value::String(diff_base.to_owned()));
    root.insert("diff_head".into(), Value::String(diff_head.to_owned()));
    root.insert("changes".into(), Value::Array(changes));
    root.insert("priority_files".into(), Value::Array(priority_files));
    Ok(dump(&Value::Object(root)))
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if is_python_int(number) => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn attribute_error(value: &Value, attr: &str) -> Fail {
    Fail::Py(
        "AttributeError",
        format!("'{}' object has no attribute '{attr}'", type_name(value)),
    )
}

fn change_items(changes: Option<&Value>) -> Result<Vec<Value>, Fail> {
    match changes {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(Value::Object(map)) => Ok(map.keys().cloned().map(Value::String).collect()),
        Some(Value::String(text)) => Ok(text
            .chars()
            .map(|ch| Value::String(ch.to_string()))
            .collect()),
        Some(other) => Err(Fail::Py(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

fn require_key<'a>(change: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Fail> {
    change
        .get(key)
        .ok_or_else(|| Fail::Py("KeyError", format!("'{key}'")))
}

fn unique_stable(tests: Vec<String>) -> Vec<String> {
    let mut unique = Vec::new();
    for test in tests {
        if !unique.iter().any(|seen| seen == &test) {
            unique.push(test);
        }
    }
    unique
}

fn suggested_tests(filepath: &str, extension: Option<&Value>) -> Vec<String> {
    let fp = filepath.to_lowercase();
    let mut tests = Vec::new();
    if ["auth", "login", "session", "password"]
        .iter()
        .any(|keyword| fp.contains(keyword))
    {
        tests.extend(
            [
                "authentication_bypass",
                "session_fixation",
                "credential_exposure",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    }
    if ["api", "route", "controller", "handler"]
        .iter()
        .any(|keyword| fp.contains(keyword))
    {
        tests.extend(
            [
                "injection",
                "idor",
                "broken_access_control",
                "rate_limiting",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    }
    if ["upload", "file"]
        .iter()
        .any(|keyword| fp.contains(keyword))
    {
        tests.extend(
            ["file_upload_bypass", "path_traversal"]
                .into_iter()
                .map(str::to_owned),
        );
    }
    if ["template", "render", "view"]
        .iter()
        .any(|keyword| fp.contains(keyword))
    {
        tests.extend(["xss", "ssti"].into_iter().map(str::to_owned));
    }
    if ["query", "sql", "db", "model"]
        .iter()
        .any(|keyword| fp.contains(keyword))
    {
        tests.extend(
            ["sql_injection", "nosql_injection"]
                .into_iter()
                .map(str::to_owned),
        );
    }
    if ["redirect", "url", "link"]
        .iter()
        .any(|keyword| fp.contains(keyword))
    {
        tests.extend(["open_redirect", "ssrf"].into_iter().map(str::to_owned));
    }
    if extension.and_then(Value::as_str) == Some(".sol") {
        tests.extend(
            ["reentrancy", "access_control", "integer_overflow"]
                .into_iter()
                .map(str::to_owned),
        );
    }
    if tests.is_empty() {
        tests.push("general_code_review".into());
    }
    unique_stable(tests)
}

pub fn generate_diff_test_plan(diff_json: &str) -> Result<String, Fail> {
    let diff: Value = match serde_json::from_str(diff_json) {
        Ok(value) => value,
        Err(_) => return Ok(error_json("invalid diff_json")),
    };
    let object = diff
        .as_object()
        .ok_or_else(|| attribute_error(&diff, "get"))?;
    let changes = change_items(object.get("changes"))?;
    let mut plan = Vec::new();
    for change in changes {
        let Some(record) = change.as_object() else {
            return Err(attribute_error(&change, "get"));
        };
        if !truthy(record.get("security_relevant")) {
            continue;
        }
        let file_value = require_key(record, "file")?;
        let Some(filepath) = file_value.as_str() else {
            return Err(attribute_error(file_value, "lower"));
        };
        let extension = record.get("extension");
        if extension.is_none() {
            return Err(Fail::Py("KeyError", "'extension'".into()));
        }
        let tests = suggested_tests(filepath, extension);
        let status = require_key(record, "status")?;
        let priority = if status.as_str() == Some("added") {
            "high"
        } else {
            "medium"
        };
        let mut entry = Map::new();
        entry.insert("file".into(), Value::String(filepath.to_owned()));
        entry.insert("change_type".into(), status.clone());
        entry.insert(
            "suggested_tests".into(),
            Value::Array(tests.into_iter().map(Value::String).collect()),
        );
        entry.insert("priority".into(), Value::String(priority.into()));
        plan.push(Value::Object(entry));
    }
    let mut root = Map::new();
    root.insert("total_test_targets".into(), json!(plan.len()));
    root.insert("plan".into(), Value::Array(plan));
    Ok(dump(&Value::Object(root)))
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        None => Some(default),
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(string_type_error(name, value));
            None
        }
    }
}

fn required_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(string_type_error(name, value));
            None
        }
        None => {
            errors.push(missing_error(name, args));
            None
        }
    }
}

fn missing_error(name: &str, args: &Map<String, Value>) -> String {
    format!(
        "{name}\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing",
        truncate_input_value(&python_repr(&Value::Object(args.clone())))
    )
}

fn string_type_error(name: &str, value: &Value) -> String {
    format!(
        "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type",
        truncate_input_value(&python_repr(value)),
        fail_type(value)
    )
}

fn truncate_input_value(repr: &str) -> String {
    if repr.len() <= 50 {
        return repr.to_owned();
    }
    format!("{}...{}", prefix_bytes(repr, 25), suffix_bytes(repr, 24))
}

fn prefix_bytes(text: &str, max_bytes: usize) -> &str {
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &text[..end]
}

fn suffix_bytes(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len();
    for (index, _) in text.char_indices().rev() {
        if text.len() - index > max_bytes {
            break;
        }
        start = index;
    }
    &text[start..]
}

fn is_python_int(number: &serde_json::Number) -> bool {
    let text = number.to_string();
    !text.contains('.') && !text.contains('e') && !text.contains('E')
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if is_python_int(number) => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn validation_error(tool: &str, errors: &[String]) -> Fail {
    let noun = if errors.len() == 1 { "error" } else { "errors" };
    Fail::Py(
        "ValidationError",
        format!(
            "{} validation {noun} for {tool}\n{}",
            errors.len(),
            errors.join("\n")
        ),
    )
}

fn invoke_get_diff_scope(args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let diff_base = optional_str(args, "diff_base", DEFAULT_BASE, &mut errors);
    let diff_head = optional_str(args, "diff_head", DEFAULT_HEAD, &mut errors);
    match (diff_base, diff_head) {
        (Some(diff_base), Some(diff_head)) if errors.is_empty() => {
            get_diff_scope(diff_base, diff_head)
        }
        _ => Err(validation_error(GET_DIFF_SCOPE, &errors)),
    }
}

fn invoke_generate_diff_test_plan(args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let diff_json = required_str(args, "diff_json", &mut errors);
    match diff_json {
        Some(diff_json) if errors.is_empty() => generate_diff_test_plan(diff_json),
        _ => Err(validation_error(GENERATE_DIFF_TEST_PLAN, &errors)),
    }
}

pub fn get_diff_scope_tool() -> ToolRef {
    tool_fn(
        GET_DIFF_SCOPE,
        GET_DIFF_SCOPE_DOC,
        json!({
            "type": "object",
            "properties": {
                "diff_base": {"type": "string", "default": "main"},
                "diff_head": {"type": "string", "default": "HEAD"}
            }
        }),
        |args, _runtime: ToolRuntime| async move { invoke_get_diff_scope(&args).map(Value::String) },
    )
    .into_ref()
}

pub fn generate_diff_test_plan_tool() -> ToolRef {
    tool_fn(
        GENERATE_DIFF_TEST_PLAN,
        GENERATE_DIFF_TEST_PLAN_DOC,
        json!({
            "type": "object",
            "properties": {
                "diff_json": {"type": "string"}
            },
            "required": ["diff_json"]
        }),
        |args, _runtime: ToolRuntime| async move {
            invoke_generate_diff_test_plan(&args).map(Value::String)
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![get_diff_scope_tool(), generate_diff_test_plan_tool()]
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::sync::{Arc, Mutex, MutexGuard};

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde_json::{Value, json};

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    static WORKSPACE_ENV: Mutex<()> = Mutex::new(());

    struct WorkspaceEnv {
        _guard: MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    impl WorkspaceEnv {
        fn set(path: &Path) -> Self {
            let guard = WORKSPACE_ENV
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous = env::var_os("DECEPTICON_WORKSPACE_PATH");
            unsafe { env::set_var("DECEPTICON_WORKSPACE_PATH", path) };
            Self {
                _guard: guard,
                previous,
            }
        }

        fn set_raw(path: &str) -> Self {
            Self::set(Path::new(path))
        }
    }

    impl Drop for WorkspaceEnv {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => env::set_var("DECEPTICON_WORKSPACE_PATH", value),
                    None => env::remove_var("DECEPTICON_WORKSPACE_PATH"),
                }
            }
        }
    }

    struct QuotePathEnv {
        previous: Vec<(String, Option<std::ffi::OsString>)>,
    }

    impl QuotePathEnv {
        fn force_true() -> Self {
            let mut keys = vec![
                "GIT_CONFIG_COUNT".to_owned(),
                "GIT_CONFIG_KEY_0".to_owned(),
                "GIT_CONFIG_VALUE_0".to_owned(),
            ];
            if let Ok(count) = env::var("GIT_CONFIG_COUNT")
                && let Ok(count) = count.parse::<usize>()
            {
                for index in 0..count {
                    keys.push(format!("GIT_CONFIG_KEY_{index}"));
                    keys.push(format!("GIT_CONFIG_VALUE_{index}"));
                }
            }
            keys.sort();
            keys.dedup();
            let previous = keys
                .iter()
                .map(|key| (key.clone(), env::var_os(key)))
                .collect::<Vec<_>>();
            unsafe {
                for (key, _) in &previous {
                    env::remove_var(key);
                }
                env::set_var("GIT_CONFIG_COUNT", "1");
                env::set_var("GIT_CONFIG_KEY_0", "core.quotepath");
                env::set_var("GIT_CONFIG_VALUE_0", "true");
            }
            Self { previous }
        }
    }

    impl Drop for QuotePathEnv {
        fn drop(&mut self) {
            unsafe {
                env::remove_var("GIT_CONFIG_COUNT");
                env::remove_var("GIT_CONFIG_KEY_0");
                env::remove_var("GIT_CONFIG_VALUE_0");
                for (key, value) in &self.previous {
                    match value {
                        Some(value) => env::set_var(key, value),
                        None => env::remove_var(key),
                    }
                }
            }
        }
    }

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("diff scope json")
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    fn git_stdout(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).expect("git stdout utf-8")
    }

    fn init_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-b", "main"]);
        git(repo.path(), &["config", "user.email", "dev@example.com"]);
        git(repo.path(), &["config", "user.name", "Dev"]);
        repo
    }

    fn tests_set(value: &Value) -> Vec<String> {
        let mut tests: Vec<_> = value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned())
            .collect();
        tests.sort();
        tests
    }

    fn expect_fail(result: Result<String, Fail>, kind: &str, needle: &str) {
        match result {
            Err(Fail::Py(got_kind, message)) => {
                assert_eq!(got_kind, kind);
                assert!(message.contains(needle), "{message}");
            }
            other => panic!("expected {kind}, got {other:?}"),
        }
    }

    #[test]
    fn python_suffix_matches_pathlib() {
        let cases = [
            ("foo.py", ".py"),
            ("foo.PY", ".PY"),
            ("foo", ""),
            (".env", ""),
            (".env.example", ".example"),
            ("foo.env", ".env"),
            ("foo.tar.gz", ".gz"),
            ("foo.py.bak", ".bak"),
            ("auth/login.py", ".py"),
            ("Dockerfile", ""),
            ("foo.", ""),
            (".hidden", ""),
            ("old.py\tnew.py", ".py"),
            ("dir/file", ""),
            ("file.JS", ".JS"),
            ("foo.py/", ".py"),
            ("foo.py///", ".py"),
            ("/foo.py/", ".py"),
            ("foo.py/bar.py/", ".py"),
            (".env/", ""),
            ("foo/", ""),
        ];
        for (path, suffix) in cases {
            assert_eq!(python_suffix(path), suffix, "{path}");
        }
    }

    #[test]
    fn security_heuristic_matches_python() {
        let cases = [
            ("auth.py", ".py", true),
            ("AUTH.py", ".py", true),
            ("foo.PY", ".PY", false),
            ("foo.py", ".py", true),
            ("readme.md", ".md", false),
            ("config.yaml", ".yaml", true),
            ("config.YAML", ".YAML", true),
            (".env", "", true),
            (".env.example", ".example", true),
            ("docker-compose.yml", ".yml", true),
            ("Dockerfile", "", true),
            ("dockerfile", "", true),
            ("api/users", "", true),
            ("notes.txt", ".txt", false),
            ("FOO.PY", ".PY", false),
            ("Dockerfile.prod", ".prod", false),
            ("my.dockerfile", ".dockerfile", true),
            ("ENV", "", false),
        ];
        for (path, ext, expected) in cases {
            assert_eq!(is_security_relevant(path, ext), expected, "{path} {ext}");
        }
    }

    #[test]
    fn parse_rename_keeps_tab_in_file_field() {
        let changes = parse_changes("R100\tnotes.txt\tnotes2.txt\n").unwrap();
        assert_eq!(changes[0]["status"], "renamed");
        assert_eq!(changes[0]["file"], "notes.txt\tnotes2.txt");
        assert_eq!(changes[0]["extension"], ".txt");
        let copied = parse_changes("C80\told.py\tnew.py\n").unwrap();
        assert_eq!(copied[0]["status"], "C80");
        let typed = parse_changes("T\tfile.py\n").unwrap();
        assert_eq!(typed[0]["status"], "T");
    }

    #[test]
    fn parse_quoted_unicode_unquotes_before_classification() {
        let changes = parse_changes("A\t\"\\355\\225\\234\\352\\270\\200.py\"\n").unwrap();
        assert_eq!(changes[0]["file"], "한글.py");
        assert_eq!(changes[0]["extension"], ".py");
        assert_eq!(changes[0]["security_relevant"], true);
        let renamed =
            parse_changes("R100\t\"\\355\\225\\234\\352\\270\\200.py\"\tascii.py\n").unwrap();
        assert_eq!(renamed[0]["file"], "한글.py\tascii.py");
        assert_eq!(renamed[0]["extension"], ".py");
        let renamed_both = parse_changes(
            "R100\t\"\\355\\225\\234\\352\\270\\200.py\"\t\"\\355\\225\\234\\352\\270\\2002.py\"\n",
        )
        .unwrap();
        assert_eq!(renamed_both[0]["file"], "한글.py\t한글2.py");
        let renamed_second =
            parse_changes("R100\tascii.py\t\"\\355\\225\\234\\352\\270\\2002.py\"\n").unwrap();
        assert_eq!(renamed_second[0]["file"], "ascii.py\t한글2.py");
        let escaped = parse_changes("A\t\"quote\\\"name.py\"\n").unwrap();
        assert_eq!(escaped[0]["file"], "quote\"name.py");
        assert_eq!(escaped[0]["extension"], ".py");
        assert_eq!(escaped[0]["security_relevant"], true);
    }

    #[test]
    fn live_git_repo_matches_python_rename_oracle() {
        let repo = init_repo();
        fs::write(repo.path().join("notes.txt"), "n\n").unwrap();
        fs::write(repo.path().join("keep.py"), "a=1\n").unwrap();
        fs::write(repo.path().join("gone.md"), "g\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "init"]);
        git(repo.path(), &["checkout", "-b", "feature"]);
        git(repo.path(), &["mv", "notes.txt", "notes2.txt"]);
        fs::write(repo.path().join("keep.py"), "a=2\n").unwrap();
        fs::remove_file(repo.path().join("gone.md")).unwrap();
        fs::write(repo.path().join("FOO.PY"), "print(1)\n").unwrap();
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-m", "feature"]);
        let _env = WorkspaceEnv::set(repo.path());
        let dump = get_diff_scope("main", "HEAD").unwrap();
        assert!(!dump.ends_with('\n'));
        assert!(dump.starts_with("{\n  \"total_changes\": 4"));
        let parsed = parse(&dump);
        let keys: Vec<_> = parsed.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "total_changes",
                "security_relevant",
                "diff_base",
                "diff_head",
                "changes",
                "priority_files"
            ]
        );
        assert_eq!(parsed["total_changes"], 4);
        assert_eq!(parsed["security_relevant"], 1);
        assert_eq!(parsed["priority_files"], json!(["keep.py"]));
        let files: Vec<_> = parsed["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| {
                (
                    change["status"].as_str().unwrap().to_owned(),
                    change["file"].as_str().unwrap().to_owned(),
                    change["extension"].as_str().unwrap().to_owned(),
                    change["security_relevant"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            files,
            [
                ("added".into(), "FOO.PY".into(), ".PY".into(), false),
                ("deleted".into(), "gone.md".into(), ".md".into(), false),
                ("modified".into(), "keep.py".into(), ".py".into(), true),
                (
                    "renamed".into(),
                    "notes.txt\tnotes2.txt".into(),
                    ".txt".into(),
                    false
                ),
            ]
        );
        let plan = parse(&generate_diff_test_plan(&dump).unwrap());
        assert_eq!(plan["total_test_targets"], 1);
        assert_eq!(plan["plan"][0]["file"], "keep.py");
        assert_eq!(plan["plan"][0]["priority"], "medium");
        assert_eq!(
            tests_set(&plan["plan"][0]["suggested_tests"]),
            ["general_code_review"]
        );
    }

    #[test]
    fn unicode_and_spaces_round_trip() {
        let repo = init_repo();
        git(repo.path(), &["config", "core.quotepath", "true"]);
        fs::write(repo.path().join("README.md"), "hello\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "init"]);
        git(repo.path(), &["checkout", "-b", "feature"]);
        fs::write(repo.path().join("한글.py"), "x=1\n").unwrap();
        fs::write(repo.path().join("file with spaces.py"), "x=1\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "feature"]);
        let _quote = QuotePathEnv::force_true();
        let name_status = git_stdout(repo.path(), &["diff", "--name-status", "main...HEAD"]);
        assert!(
            name_status.contains("\\355\\225\\234\\352\\270\\200.py"),
            "{name_status}"
        );
        assert!(!name_status.contains("한글.py"), "{name_status}");
        let _env = WorkspaceEnv::set(repo.path());
        let dump = get_diff_scope("main", "HEAD").unwrap();
        assert!(dump.contains("한글.py"), "{dump}");
        assert!(
            !dump.contains("\\355\\225\\234\\352\\270\\200.py"),
            "{dump}"
        );
        assert!(!dump.contains("\\u"));
        let parsed = parse(&dump);
        assert_eq!(parsed["total_changes"], 2);
        let files: Vec<_> = parsed["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| {
                (
                    change["file"].as_str().unwrap().to_owned(),
                    change["extension"].as_str().unwrap().to_owned(),
                    change["security_relevant"].as_bool().unwrap(),
                )
            })
            .collect();
        assert!(
            files.contains(&("한글.py".into(), ".py".into(), true)),
            "{files:?}"
        );
        assert!(
            files.contains(&("file with spaces.py".into(), ".py".into(), true)),
            "{files:?}"
        );
        let plan = generate_diff_test_plan(&dump).unwrap();
        assert!(plan.contains("한글.py"), "{plan}");
        assert!(plan.contains("path_traversal"));
        assert!(
            !plan.contains("\\355\\225\\234\\352\\270\\200.py"),
            "{plan}"
        );
    }

    #[test]
    fn invalid_ref_and_missing_workspace_return_error_json() {
        let repo = init_repo();
        fs::write(repo.path().join("README.md"), "hello\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "init"]);
        let _env = WorkspaceEnv::set(repo.path());
        let dump = get_diff_scope("no-such-ref", "HEAD").unwrap();
        let parsed = parse(&dump);
        assert!(
            parsed["error"]
                .as_str()
                .unwrap()
                .starts_with("git diff failed: fatal: ambiguous argument 'no-such-ref...HEAD'")
        );
        drop(_env);
        let _missing = WorkspaceEnv::set_raw("/definitely/does/not/exist-diff-scope");
        assert_eq!(
            get_diff_scope("main", "HEAD").unwrap(),
            "{\n  \"error\": \"[Errno 2] No such file or directory: '/definitely/does/not/exist-diff-scope'\"\n}"
        );
    }

    #[test]
    fn workspace_file_raises_not_a_directory() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let _env = WorkspaceEnv::set(file.path());
        expect_fail(
            get_diff_scope("main", "HEAD"),
            "NotADirectoryError",
            "Not a directory",
        );
    }

    #[test]
    fn omitted_defaults_and_same_ref() {
        let repo = init_repo();
        fs::write(repo.path().join("README.md"), "hello\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "init"]);
        let _env = WorkspaceEnv::set(repo.path());
        let omitted = invoke_get_diff_scope(json!({}).as_object().unwrap()).unwrap();
        let explicit = get_diff_scope("main", "HEAD").unwrap();
        assert_eq!(omitted, explicit);
        let same = parse(&get_diff_scope("HEAD", "HEAD").unwrap());
        assert_eq!(same["total_changes"], 0);
        assert_eq!(same["changes"], json!([]));
        let extra = invoke_get_diff_scope(
            json!({"diff_base": "HEAD", "diff_head": "HEAD", "nope": 1})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(parse(&extra)["total_changes"], 0);
    }

    #[test]
    fn generate_diff_test_plan_matches_python_edges() {
        assert_eq!(
            generate_diff_test_plan("not json").unwrap(),
            "{\n  \"error\": \"invalid diff_json\"\n}"
        );
        assert_eq!(
            generate_diff_test_plan("").unwrap(),
            "{\n  \"error\": \"invalid diff_json\"\n}"
        );
        expect_fail(
            generate_diff_test_plan("null"),
            "AttributeError",
            "'NoneType' object has no attribute 'get'",
        );
        expect_fail(
            generate_diff_test_plan("[]"),
            "AttributeError",
            "'list' object has no attribute 'get'",
        );
        expect_fail(
            generate_diff_test_plan("1"),
            "AttributeError",
            "'int' object has no attribute 'get'",
        );
        assert_eq!(
            parse(&generate_diff_test_plan("{}").unwrap())["total_test_targets"],
            0
        );
        expect_fail(
            generate_diff_test_plan("{\"changes\": null}"),
            "TypeError",
            "'NoneType' object is not iterable",
        );
        expect_fail(
            generate_diff_test_plan("{\"changes\": {\"a\": 1}}"),
            "AttributeError",
            "'str' object has no attribute 'get'",
        );
        expect_fail(
            generate_diff_test_plan("{\"changes\": [1]}"),
            "AttributeError",
            "'int' object has no attribute 'get'",
        );
        expect_fail(
            generate_diff_test_plan("{\"changes\": [{\"security_relevant\": true}]}"),
            "KeyError",
            "'file'",
        );
        expect_fail(
            generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": true, \"file\": \"a.py\"}]}",
            ),
            "KeyError",
            "'extension'",
        );
        expect_fail(
            generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": true, \"file\": \"a.py\", \"extension\": \".py\"}]}",
            ),
            "KeyError",
            "'status'",
        );
        expect_fail(
            generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": true, \"file\": 1, \"status\": \"added\", \"extension\": \".py\"}]}",
            ),
            "AttributeError",
            "'int' object has no attribute 'lower'",
        );
        let truthy = parse(
            &generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": \"yes\", \"file\": \"auth.py\", \"status\": \"added\", \"extension\": \".py\"}]}",
            )
            .unwrap(),
        );
        assert_eq!(truthy["total_test_targets"], 1);
        assert_eq!(
            tests_set(&truthy["plan"][0]["suggested_tests"]),
            [
                "authentication_bypass",
                "credential_exposure",
                "session_fixation"
            ]
        );
        let skipped = parse(
            &generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": 0, \"file\": \"auth.py\", \"status\": \"added\", \"extension\": \".py\"}]}",
            )
            .unwrap(),
        );
        assert_eq!(skipped["total_test_targets"], 0);
        let sol = parse(
            &generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": true, \"file\": \"auth.py\", \"status\": \"added\", \"extension\": \".sol\"}]}",
            )
            .unwrap(),
        );
        let mut sol_tests = tests_set(&sol["plan"][0]["suggested_tests"]);
        sol_tests.sort();
        assert_eq!(
            sol_tests,
            [
                "access_control",
                "authentication_bypass",
                "credential_exposure",
                "integer_overflow",
                "reentrancy",
                "session_fixation"
            ]
        );
        let numeric_status = parse(
            &generate_diff_test_plan(
                "{\"changes\": [{\"security_relevant\": true, \"file\": \"a.py\", \"status\": 1, \"extension\": \".py\"}]}",
            )
            .unwrap(),
        );
        assert_eq!(numeric_status["plan"][0]["change_type"], 1);
        assert_eq!(numeric_status["plan"][0]["priority"], "medium");
    }

    #[test]
    fn raise_paths_keep_validation_error() {
        match invoke_get_diff_scope(json!({"diff_base": 1}).as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for get_diff_scope\ndiff_base\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match invoke_get_diff_scope(json!({"diff_base": 1, "diff_head": 2}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert_eq!(
                    message,
                    "2 validation errors for get_diff_scope\ndiff_base\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type\ndiff_head\n  Input should be a valid string [type=string_type, input_value=2, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match invoke_generate_diff_test_plan(json!({}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert_eq!(
                    message,
                    "1 validation error for generate_diff_test_plan\ndiff_json\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match invoke_generate_diff_test_plan(json!({"diff_json": 1}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains("input_value=1, input_type=int"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        assert_eq!(get_diff_scope_tool().name(), "get_diff_scope");
        assert_eq!(
            generate_diff_test_plan_tool().name(),
            "generate_diff_test_plan"
        );
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
        assert_eq!(names, ["get_diff_scope", "generate_diff_test_plan"]);
        let backend: BackendRef = Arc::new(StateBackend);
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        for spec in roster.specs {
            for attached in [
                roles::standard_tools(&spec.name, &[], &[], &[], &backend),
                roles::tools_for_role(&spec.name, &[], &[], &[], &backend),
            ] {
                let attached: Vec<_> = attached
                    .iter()
                    .map(|tool| tool.name().to_string())
                    .collect();
                assert!(
                    !attached.iter().any(|name| name == GET_DIFF_SCOPE),
                    "{} attached {GET_DIFF_SCOPE}",
                    spec.name
                );
                assert!(
                    !attached.iter().any(|name| name == GENERATE_DIFF_TEST_PLAN),
                    "{} attached {GENERATE_DIFF_TEST_PLAN}",
                    spec.name
                );
            }
        }
    }

    async fn invoke_tool_path(name: &str, args: Value, tools: Vec<ToolRef>) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(name, args, "diff-scope-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Inspect the diff.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools,
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Inspect the diff"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("diff-scope-1")
            })
            .unwrap();
        let text = messages::content_text(reply);
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(&text)
            .to_owned()
    }

    #[tokio::test]
    async fn tool_call_path_matches_direct_functions() {
        let repo = init_repo();
        fs::write(repo.path().join("README.md"), "hello\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "init"]);
        git(repo.path(), &["checkout", "-b", "feature"]);
        fs::write(repo.path().join("auth.py"), "x=1\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "feature"]);
        let _env = WorkspaceEnv::set(repo.path());
        let direct = get_diff_scope("main", "HEAD").unwrap();
        let graph = invoke_tool_path(
            GET_DIFF_SCOPE,
            json!({"diff_base": "main", "diff_head": "HEAD"}),
            tools(),
        )
        .await;
        assert_eq!(graph, direct);
        let plan = generate_diff_test_plan(&direct).unwrap();
        let graph_plan = invoke_tool_path(
            GENERATE_DIFF_TEST_PLAN,
            json!({"diff_json": direct}),
            tools(),
        )
        .await;
        let parsed_direct = parse(&plan);
        let parsed_graph = parse(&graph_plan);
        assert_eq!(
            parsed_direct["total_test_targets"],
            parsed_graph["total_test_targets"]
        );
        assert_eq!(
            tests_set(&parsed_direct["plan"][0]["suggested_tests"]),
            tests_set(&parsed_graph["plan"][0]["suggested_tests"])
        );
    }

    #[test]
    fn emit_compare_dumps() {
        let Some(dir) = env::var_os("DIFF_SCOPE_COMPARE_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).unwrap();
        let repo = PathBuf::from(env::var_os("DIFF_SCOPE_COMPARE_REPO").expect("compare repo"));
        let _env = WorkspaceEnv::set(&repo);
        let scope = get_diff_scope("main", "HEAD").unwrap();
        fs::write(dir.join("scope.json"), &scope).unwrap();
        let plan = generate_diff_test_plan(&scope).unwrap();
        fs::write(dir.join("plan.json"), plan).unwrap();
        fs::write(
            dir.join("invalid.json"),
            generate_diff_test_plan("not json").unwrap(),
        )
        .unwrap();
        fs::write(dir.join("missing-workspace.json"), {
            drop(_env);
            let _missing = WorkspaceEnv::set_raw("/definitely/does/not/exist-diff-scope");
            get_diff_scope("main", "HEAD").unwrap()
        })
        .unwrap();
    }
}
