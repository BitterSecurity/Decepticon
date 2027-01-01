//! Unattached Quantum port of Python `get_diff_scope` and `generate_diff_test_plan`.
use crate::python_tool::{item, object, pretty, python_error, strip, truthy, type_name};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
const SCOPE: &str = "get_diff_scope";
const PLAN: &str = "generate_diff_test_plan";
const SCOPE_DOC: &str = "Extract the diff scope between two git refs.\n\nWHEN TO USE: In CI/CD PR scanning mode. Identifies what changed\nso testing can focus on the security-relevant delta.\n\nArgs:\n    diff_base: Base ref (e.g. \"main\", \"origin/main\")\n    diff_head: Head ref (e.g. \"HEAD\", branch name)";
const PLAN_DOC: &str = "Generate a security test plan focused on diff changes.\n\nWHEN TO USE: After get_diff_scope, generate targeted test cases\nfor the changed code.\n\nArgs:\n    diff_json: Output from get_diff_scope";
const PYDANTIC_MISSING: &str = "https://errors.pydantic.dev/2.13/v/missing";
const PYDANTIC_STRING: &str = "https://errors.pydantic.dev/2.13/v/string_type";
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const PATH_MARKERS: &str = "auth login session token password crypto permission access security middleware guard policy rbac acl oauth jwt cors csrf sanitiz validat escap encod";
const CONFIG_SUFFIXES: &str =
    ".env .env.example docker-compose.yml dockerfile .yaml .yml .toml .ini .cfg";
const ROUTE_MARKERS: &str = "route controller handler endpoint api view resolver";
const CODE_EXTS: &str = ".py .js .ts .go .rs .java .rb .php .cs .sol";
fn workspace() -> PathBuf {
    match std::env::var_os("DECEPTICON_WORKSPACE_PATH") {
        None => PathBuf::from("/workspace"),
        Some(value) if value.is_empty() => {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        }
        Some(value) => PathBuf::from(value),
    }
}
fn python_suffix(filepath: &str) -> &str {
    let name = filepath
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(filepath);
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => &name[index..],
        _ => "",
    }
}
fn is_security_relevant(filepath: &str, ext: &str) -> bool {
    let fp = filepath.to_lowercase();
    contains_any(&fp, PATH_MARKERS)
        || CONFIG_SUFFIXES
            .split_whitespace()
            .any(|suffix| fp.ends_with(suffix))
        || contains_any(&fp, ROUTE_MARKERS)
        || CODE_EXTS.split_whitespace().any(|code| code == ext)
}
fn contains_any(haystack: &str, keys: &str) -> bool {
    keys.split_whitespace().any(|key| haystack.contains(key))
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
async fn git_name_status(base: &str, head: &str) -> Result<Result<String, String>, Fail> {
    if base.contains('\0') || head.contains('\0') {
        return Err(python_error("ValueError", "embedded null byte"));
    }
    let cwd = workspace();
    if cwd.is_file() {
        return Err(python_error(
            "NotADirectoryError",
            format!("[Errno 20] Not a directory: '{}'", cwd.to_string_lossy()),
        ));
    }
    if !cwd.exists() {
        return Ok(Err(format!(
            "[Errno 2] No such file or directory: '{}'",
            cwd.to_string_lossy()
        )));
    }
    let spec = format!("{base}...{head}");
    let child = match Command::new("git")
        .args(["diff", "--name-status", &spec])
        .current_dir(&cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Err("[Errno 2] No such file or directory: 'git'".into()));
        }
        Err(error) => return Err(python_error("OSError", error.to_string())),
    };
    match timeout(GIT_TIMEOUT, child.wait_with_output()).await {
        Err(_) => Ok(Err(format!(
            "Command '['git', 'diff', '--name-status', '{spec}']' timed out after 30 seconds"
        ))),
        Ok(Err(error)) => Err(python_error("OSError", error.to_string())),
        Ok(Ok(output)) if !output.status.success() => {
            let stderr = decode_utf8(&output.stderr)?;
            Ok(Err(format!("git diff failed: {}", strip(&stderr))))
        }
        Ok(Ok(output)) => Ok(Ok(decode_utf8(&output.stdout)?)),
    }
}
fn decode_utf8(bytes: &[u8]) -> Result<String, Fail> {
    String::from_utf8(bytes.to_vec())
        .map_err(|error| python_error("UnicodeDecodeError", utf8_decode_message(error.as_bytes())))
}
fn utf8_decode_message(bytes: &[u8]) -> String {
    let mut index = 0;
    while index < bytes.len() {
        let lead = bytes[index];
        let width = match lead {
            0x00..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => {
                return format!(
                    "'utf-8' codec can't decode byte 0x{lead:02x} in position {index}: invalid start byte"
                );
            }
        };
        if index + width > bytes.len() {
            if width > 1 && index + 1 == bytes.len() {
                return format!(
                    "'utf-8' codec can't decode byte 0x{lead:02x} in position {index}: unexpected end of data"
                );
            }
            let end = bytes.len() - 1;
            return format!(
                "'utf-8' codec can't decode bytes in position {index}-{end}: unexpected end of data"
            );
        }
        if bytes[index + 1..index + width]
            .iter()
            .any(|byte| byte & 0xc0 != 0x80)
            || std::str::from_utf8(&bytes[index..index + width]).is_err()
        {
            return format!(
                "'utf-8' codec can't decode byte 0x{lead:02x} in position {index}: invalid continuation byte"
            );
        }
        index += width;
    }
    "'utf-8' codec can't decode byte 0x00 in position 0: invalid start byte".into()
}
const NONFINITE: &str = "__py_nonfinite__";
fn parse_python_json(text: &str) -> Result<Value, ()> {
    if let Ok(value) = serde_json::from_str(text) {
        return Ok(value);
    }
    serde_json::from_str(&rewrite_nonfinite(text)?).map_err(|_| ())
}
fn rewrite_nonfinite(text: &str) -> Result<String, ()> {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut in_str = false;
    let mut escape = false;
    let mut changed = false;
    while let Some(ch) = chars.next() {
        if in_str {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            continue;
        }
        let rest: String = std::iter::once(ch).chain(chars.clone()).collect();
        let token = if rest.starts_with("-Infinity") {
            Some(("-Infinity", "-inf"))
        } else if rest.starts_with("Infinity") {
            Some(("Infinity", "inf"))
        } else if rest.starts_with("NaN") {
            Some(("NaN", "nan"))
        } else {
            None
        };
        if let Some((raw, kind)) = token
            && rest[raw.len()..]
                .chars()
                .next()
                .is_none_or(|next| !next.is_ascii_alphanumeric())
        {
            for _ in 1..raw.len() {
                chars.next();
            }
            out.push_str(&format!("{{\"{NONFINITE}\":\"{kind}\"}}"));
            changed = true;
        } else {
            out.push(ch);
        }
    }
    if changed { Ok(out) } else { Err(()) }
}
fn nonfinite_kind(value: &Value) -> Option<&str> {
    value.get(NONFINITE).and_then(Value::as_str)
}
fn py_type_name(value: &Value) -> &'static str {
    if nonfinite_kind(value).is_some() {
        "float"
    } else {
        type_name(value)
    }
}
fn py_object(value: &Value) -> Result<&Map<String, Value>, Fail> {
    if nonfinite_kind(value).is_some() {
        return Err(python_error(
            "AttributeError",
            "'float' object has no attribute 'get'",
        ));
    }
    object(value).map_err(|_| {
        python_error(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", py_type_name(value)),
        )
    })
}
fn python_number(number: &serde_json::Number) -> String {
    let raw = number.to_string();
    if raw.bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E')) {
        python_float(number.as_f64().unwrap_or(f64::NAN))
    } else {
        raw
    }
}
fn python_float(value: f64) -> String {
    let mut text = format!("{value:?}");
    if let Some((mantissa, exp)) = text.split_once('e') {
        let exp: i32 = exp.parse().unwrap_or(0);
        let sign = if exp < 0 { '-' } else { '+' };
        text = format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    text
}
fn parse_changes(stdout: &str) -> Vec<Value> {
    let mut changes = Vec::new();
    for line in stdout.trim().lines() {
        let Some((status, filepath)) = line.split_once('\t') else {
            continue;
        };
        let ext = python_suffix(filepath);
        changes.push(json!({
            "status": status_name(status),
            "file": filepath,
            "extension": ext,
            "security_relevant": is_security_relevant(filepath, ext),
        }));
    }
    changes
}
async fn run_scope(diff_base: &str, diff_head: &str) -> Result<String, Fail> {
    match git_name_status(diff_base, diff_head).await? {
        Err(error) => Ok(pretty(&json!({ "error": error }))),
        Ok(stdout) => {
            let changes = parse_changes(&stdout);
            let security_files: Vec<_> = changes
                .iter()
                .filter(|change| change["security_relevant"] == true)
                .collect();
            Ok(pretty(&json!({
                "total_changes": changes.len(),
                "security_relevant": security_files.len(),
                "diff_base": diff_base,
                "diff_head": diff_head,
                "changes": changes,
                "priority_files": security_files.iter().map(|change| change["file"].clone()).collect::<Vec<_>>(),
            })))
        }
    }
}
fn push_unique(tests: &mut Vec<&'static str>, names: &[&'static str]) {
    for name in names {
        if !tests.contains(name) {
            tests.push(*name);
        }
    }
}
fn suggested_tests(filepath: &str, ext: &str) -> Vec<&'static str> {
    let fp = filepath.to_lowercase();
    let mut tests = Vec::new();
    let rules: &[(&str, &[&str])] = &[
        (
            "auth login session password",
            &[
                "authentication_bypass",
                "session_fixation",
                "credential_exposure",
            ],
        ),
        (
            "api route controller handler",
            &[
                "injection",
                "idor",
                "broken_access_control",
                "rate_limiting",
            ],
        ),
        ("upload file", &["file_upload_bypass", "path_traversal"]),
        ("template render view", &["xss", "ssti"]),
        ("query sql db model", &["sql_injection", "nosql_injection"]),
        ("redirect url link", &["open_redirect", "ssrf"]),
    ];
    for (keys, names) in rules {
        if contains_any(&fp, keys) {
            push_unique(&mut tests, names);
        }
    }
    if ext == ".sol" {
        push_unique(
            &mut tests,
            &["reentrancy", "access_control", "integer_overflow"],
        );
    }
    if tests.is_empty() {
        tests.push("general_code_review");
    }
    tests
}
fn change_items(changes: Value) -> Result<Vec<Value>, Fail> {
    match changes {
        Value::Array(items) => Ok(items),
        Value::Object(map) => Ok(map.keys().cloned().map(Value::String).collect()),
        Value::String(text) => Ok(text
            .chars()
            .map(|ch| Value::String(ch.to_string()))
            .collect()),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not iterable", py_type_name(&other)),
        )),
    }
}
fn plan_entry(change: &Value) -> Result<Option<Value>, Fail> {
    if !py_object(change)?
        .get("security_relevant")
        .is_some_and(truthy)
    {
        return Ok(None);
    }
    let map = change.as_object().expect("security_relevant came from get");
    let file = item(map, "file")?;
    let filepath = file.as_str().ok_or_else(|| {
        python_error(
            "AttributeError",
            format!("'{}' object has no attribute 'lower'", py_type_name(file)),
        )
    })?;
    let ext = item(map, "extension")?.as_str().unwrap_or("");
    let status = item(map, "status")?;
    Ok(Some(json!({
        "file": filepath,
        "change_type": status,
        "suggested_tests": suggested_tests(filepath, ext),
        "priority": if status.as_str() == Some("added") { "high" } else { "medium" },
    })))
}
fn plan_from_json(diff_json: &str) -> Result<String, Fail> {
    let diff: Value = match parse_python_json(diff_json) {
        Ok(value) => value,
        Err(_) => return Ok(pretty(&json!({ "error": "invalid diff_json" }))),
    };
    let changes = py_object(&diff)?
        .get("changes")
        .cloned()
        .unwrap_or(json!([]));
    let mut plan = Vec::new();
    for change in change_items(changes)? {
        if let Some(entry) = plan_entry(&change)? {
            plan.push(entry);
        }
    }
    Ok(pretty(&json!({
        "total_test_targets": plan.len(),
        "plan": plan,
    })))
}
fn text_arg<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: Option<&'a str>,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match (args.get(name), default) {
        (None, Some(default)) => Some(default),
        (None, None) => {
            errors.push(missing_error(name, args));
            None
        }
        (Some(Value::String(value)), _) => Some(value),
        (Some(value), _) => {
            errors.push(string_type_error(name, value));
            None
        }
    }
}
fn missing_error(name: &str, args: &Map<String, Value>) -> String {
    format!(
        "{name}\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit {PYDANTIC_MISSING}",
        truncate_input_value(&python_repr(&Value::Object(args.clone())))
    )
}
fn string_type_error(name: &str, value: &Value) -> String {
    format!(
        "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit {PYDANTIC_STRING}",
        truncate_input_value(&python_repr(value)),
        match value {
            Value::Number(number) if number.is_i64() || number.is_u64() => "int",
            other => py_type_name(other),
        }
    )
}
fn truncate_input_value(repr: &str) -> String {
    if repr.len() <= 50 {
        return repr.to_owned();
    }
    let mut end = 0;
    for (index, ch) in repr.char_indices() {
        let next = index + ch.len_utf8();
        if next > 25 {
            break;
        }
        end = next;
    }
    let mut start = repr.len();
    for (index, _) in repr.char_indices().rev() {
        if repr.len() - index > 24 {
            break;
        }
        start = index;
    }
    format!("{}...{}", &repr[..end], &repr[start..])
}
fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => python_number(number),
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
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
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
fn parse_scope_args(args: &Map<String, Value>) -> Result<(&str, &str), Fail> {
    let mut errors = Vec::new();
    let diff_base = text_arg(args, "diff_base", Some("main"), &mut errors);
    let diff_head = text_arg(args, "diff_head", Some("HEAD"), &mut errors);
    match (diff_base, diff_head) {
        (Some(diff_base), Some(diff_head)) if errors.is_empty() => Ok((diff_base, diff_head)),
        _ => Err(validation_error(SCOPE, &errors)),
    }
}
fn parse_plan_args(args: &Map<String, Value>) -> Result<&str, Fail> {
    let mut errors = Vec::new();
    match text_arg(args, "diff_json", None, &mut errors) {
        Some(diff_json) if errors.is_empty() => Ok(diff_json),
        _ => Err(validation_error(PLAN, &errors)),
    }
}

pub fn get_diff_scope() -> ToolRef {
    tool_fn(
        SCOPE,
        SCOPE_DOC,
        json!({ "type": "object" }),
        |args, _runtime| async move {
            let (diff_base, diff_head) = parse_scope_args(&args)?;
            Ok::<_, Fail>(Value::String(run_scope(diff_base, diff_head).await?))
        },
    )
    .into_ref()
}

pub fn generate_diff_test_plan() -> ToolRef {
    tool_fn(
        PLAN,
        PLAN_DOC,
        json!({ "type": "object" }),
        |args, _runtime| async move {
            let diff_json = parse_plan_args(&args)?;
            Ok::<_, Fail>(Value::String(plan_from_json(diff_json)?))
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde_json::json;

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    static WORKSPACE_LOCK: Mutex<()> = Mutex::new(());

    struct WorkspaceGuard {
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for WorkspaceGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe { std::env::set_var("DECEPTICON_WORKSPACE_PATH", value) },
                None => unsafe { std::env::remove_var("DECEPTICON_WORKSPACE_PATH") },
            }
        }
    }

    fn bind_workspace(path: &Path) -> WorkspaceGuard {
        let lock = WORKSPACE_LOCK.lock().expect("workspace lock");
        let previous = std::env::var_os("DECEPTICON_WORKSPACE_PATH");
        unsafe { std::env::set_var("DECEPTICON_WORKSPACE_PATH", path) };
        WorkspaceGuard {
            previous,
            _lock: lock,
        }
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    fn fixture_repo() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-b", "main"]);
        git(root.path(), &["config", "user.email", "dev@example.test"]);
        git(root.path(), &["config", "user.name", "Dev"]);
        std::fs::write(root.path().join("README.md"), "hello\n").unwrap();
        git(root.path(), &["add", "README.md"]);
        git(root.path(), &["commit", "-m", "init"]);
        git(root.path(), &["checkout", "-b", "feat"]);
        std::fs::write(root.path().join("auth.py"), "print(1)\n").unwrap();
        std::fs::write(root.path().join("notes.txt"), "n\n").unwrap();
        std::fs::write(root.path().join("Dockerfile"), "FROM scratch\n").unwrap();
        std::fs::create_dir(root.path().join("app")).unwrap();
        std::fs::write(root.path().join("app/routes.ts"), "export {}\n").unwrap();
        std::fs::write(root.path().join("contract.sol"), "contract C {}\n").unwrap();
        git(root.path(), &["add", "-A"]);
        git(root.path(), &["commit", "-m", "feat"]);
        root
    }

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn sorted_tests(value: &Value) -> BTreeSet<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn recorded_scope_dump_matches_python_fields() {
        let repo = fixture_repo();
        let _guard = bind_workspace(repo.path());
        let dumped = run_scope("main", "feat").await.unwrap();
        let value = parse(&dumped);
        assert_eq!(value["total_changes"], 5);
        assert_eq!(value["security_relevant"], 4);
        assert_eq!(value["diff_base"], "main");
        assert_eq!(value["diff_head"], "feat");
        assert_eq!(value["changes"][0]["file"], "Dockerfile");
        assert_eq!(value["changes"][0]["extension"], "");
        assert_eq!(value["changes"][0]["security_relevant"], true);
        assert_eq!(value["changes"][4]["file"], "notes.txt");
        assert_eq!(value["changes"][4]["security_relevant"], false);
        assert_eq!(
            value["priority_files"],
            json!(["Dockerfile", "app/routes.ts", "auth.py", "contract.sol"])
        );
        assert!(dumped.starts_with("{\n  \"total_changes\": 5,"));
    }

    #[tokio::test]
    async fn rename_keeps_the_tab_separated_paths() {
        let repo = fixture_repo();
        git(repo.path(), &["checkout", "-b", "rename"]);
        git(repo.path(), &["mv", "auth.py", "login.py"]);
        std::fs::remove_file(repo.path().join("notes.txt")).unwrap();
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-m", "rename"]);
        let _guard = bind_workspace(repo.path());
        let dumped = run_scope("feat", "rename").await.unwrap();
        let value = parse(&dumped);
        assert_eq!(value["changes"][0]["status"], "renamed");
        assert_eq!(value["changes"][0]["file"], "auth.py\tlogin.py");
        assert_eq!(value["changes"][1]["status"], "deleted");
    }

    #[tokio::test]
    async fn git_failures_match_python_error_json() {
        let repo = fixture_repo();
        let bad = {
            let _guard = bind_workspace(repo.path());
            run_scope("no-such-ref", "HEAD").await.unwrap()
        };
        assert!(
            parse(&bad)["error"]
                .as_str()
                .unwrap()
                .starts_with("git diff failed: fatal: ambiguous argument 'no-such-ref...HEAD'"),
            "{bad}"
        );
        let missing = {
            let _guard = bind_workspace(Path::new("/tmp/does-not-exist-diff-scope"));
            run_scope("main", "HEAD").await.unwrap()
        };
        assert_eq!(
            parse(&missing)["error"],
            "[Errno 2] No such file or directory: '/tmp/does-not-exist-diff-scope'"
        );
    }

    #[test]
    fn utf8_decode_message_matches_python() {
        assert_eq!(
            utf8_decode_message(b"A\tbad\xff.py\n"),
            "'utf-8' codec can't decode byte 0xff in position 5: invalid start byte"
        );
        assert_eq!(
            utf8_decode_message(b"\xc3"),
            "'utf-8' codec can't decode byte 0xc3 in position 0: unexpected end of data"
        );
        assert_eq!(
            utf8_decode_message(b"\xc3("),
            "'utf-8' codec can't decode byte 0xc3 in position 0: invalid continuation byte"
        );
    }

    #[test]
    fn pathlib_suffix_matches_posix_python() {
        assert_eq!(python_suffix("Dockerfile"), "");
        assert_eq!(python_suffix(".env"), "");
        assert_eq!(python_suffix("foo."), "");
        assert_eq!(python_suffix("file.py/"), ".py");
        assert_eq!(python_suffix("a.b\\c"), ".b\\c");
        assert_eq!(python_suffix("\"a.b\\c\""), ".b\\c\"");
        assert_eq!(python_suffix("auth.py\tlogin.py"), ".py");
    }

    #[tokio::test]
    async fn empty_workspace_env_uses_the_process_cwd() {
        let repo = fixture_repo();
        let previous_cwd = std::env::current_dir().unwrap();
        let _guard = bind_workspace(Path::new(""));
        std::env::set_current_dir(repo.path()).unwrap();
        let dumped = run_scope("main", "feat").await.unwrap();
        std::env::set_current_dir(previous_cwd).unwrap();
        let value = parse(&dumped);
        assert_eq!(value["diff_base"], "main");
        assert!(
            value["priority_files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file == "auth.py"),
            "{dumped}"
        );
    }

    #[tokio::test]
    async fn file_workspace_and_nul_ref_match_python_errors() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let file_error = {
            let _guard = bind_workspace(file.path());
            run_scope("main", "HEAD").await.unwrap_err()
        };
        match file_error {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "NotADirectoryError");
                assert_eq!(
                    message,
                    format!("[Errno 20] Not a directory: '{}'", file.path().display())
                );
            }
            other => panic!("{other:?}"),
        }
        let repo = fixture_repo();
        let nul_error = {
            let _guard = bind_workspace(repo.path());
            run_scope("main\0evil", "HEAD").await.unwrap_err()
        };
        match nul_error {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValueError");
                assert_eq!(message, "embedded null byte");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn plan_matches_python_except_hash_order() {
        let scope = json!({
            "changes": [
                {"status":"added","file":"Dockerfile","extension":"","security_relevant":true},
                {"status":"added","file":"app/routes.ts","extension":".ts","security_relevant":true},
                {"status":"added","file":"auth.py","extension":".py","security_relevant":true},
                {"status":"added","file":"contract.sol","extension":".sol","security_relevant":true},
                {"status":"added","file":"notes.txt","extension":".txt","security_relevant":false}
            ]
        });
        let dumped = plan_from_json(&scope.to_string()).unwrap();
        let value = parse(&dumped);
        assert_eq!(value["total_test_targets"], 4);
        assert_eq!(
            sorted_tests(&value["plan"][0]["suggested_tests"]),
            BTreeSet::from(["file_upload_bypass".into(), "path_traversal".into()])
        );
        assert_eq!(
            sorted_tests(&value["plan"][2]["suggested_tests"]),
            BTreeSet::from([
                "authentication_bypass".into(),
                "credential_exposure".into(),
                "session_fixation".into()
            ])
        );
        assert_eq!(
            plan_from_json("not-json").unwrap(),
            pretty(&json!({"error": "invalid diff_json"}))
        );
        assert_eq!(parse(&plan_from_json("{}").unwrap())["plan"], json!([]));
    }

    #[test]
    fn planner_raises_python_errors() {
        match plan_from_json("[]") {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "AttributeError");
                assert_eq!(message, "'list' object has no attribute 'get'");
            }
            other => panic!("{other:?}"),
        }
        match plan_from_json(r#"{"changes":null}"#) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "TypeError");
                assert_eq!(message, "'NoneType' object is not iterable");
            }
            other => panic!("{other:?}"),
        }
        match plan_from_json("NaN") {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "AttributeError");
                assert_eq!(message, "'float' object has no attribute 'get'");
            }
            other => panic!("{other:?}"),
        }
        let nested = plan_from_json(
            r#"{"changes":[{"security_relevant":true,"file":"auth.py","extension":".py","status":"added","x":NaN}]}"#,
        )
        .unwrap();
        assert_eq!(parse(&nested)["total_test_targets"], 1);
        match plan_from_json(r#"{"changes":[{"security_relevant":true,"file":"a.py"}]}"#) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "KeyError");
                assert_eq!(message, "'extension'");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn validation_errors_match_python() {
        match parse_scope_args(json!({"diff_base": 1}).as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for get_diff_scope\ndiff_base\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
                );
            }
            other => panic!("{other:?}"),
        }
        let args: Value = serde_json::from_str(r#"{"diff_base":1e2}"#).unwrap();
        match parse_scope_args(args.as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert!(
                    message.contains("input_value=100.0, input_type=float"),
                    "{message}"
                );
            }
            other => panic!("{other:?}"),
        }
        match parse_plan_args(json!({}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert_eq!(
                    message,
                    "1 validation error for generate_diff_test_plan\ndiff_json\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        assert_eq!(get_diff_scope().name(), SCOPE);
        assert_eq!(generate_diff_test_plan().name(), PLAN);
        let roster: Value =
            serde_json::from_str(include_str!("../../role_roster.json")).expect("roster");
        let names: Vec<_> = roster["specs"]
            .as_array()
            .expect("specs")
            .iter()
            .map(|spec| spec["name"].as_str().expect("role name").to_string())
            .collect();
        let backend: BackendRef = Arc::new(StateBackend);
        for role in &names {
            for tools in [
                roles::standard_tools(role, &[], &[], &[], &backend),
                roles::tools_for_role(role, &[], &[], &[], &backend),
            ] {
                let attached: Vec<_> = tools.iter().map(|tool| tool.name().to_string()).collect();
                assert!(!attached.iter().any(|name| name == SCOPE), "{role} {SCOPE}");
                assert!(!attached.iter().any(|name| name == PLAN), "{role} {PLAN}");
            }
        }
    }

    #[tokio::test]
    async fn graph_invoke_returns_scope_and_plan() {
        let repo = fixture_repo();
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        SCOPE,
                        json!({"diff_base":"main","diff_head":"feat"}),
                        "scope-1",
                    )],
                ),
                json!("Scoped."),
            ])),
            role: "analyst".into(),
            system_prompt: "Scope the diff.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![get_diff_scope()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let _guard = bind_workspace(repo.path());
        let dumped = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Scope"}]}))
            .await
            .expect("invoke")
            .value;
        let reply = dumped["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("scope-1"))
            .unwrap();
        let text = messages::content_text(reply);
        assert!(text.contains("\"diff_head\": \"feat\""), "{text}");
        assert!(text.contains("auth.py"), "{text}");
    }
}
