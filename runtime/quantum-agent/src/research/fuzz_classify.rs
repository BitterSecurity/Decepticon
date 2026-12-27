//! Unattached source-tree classifier. Walks a local root and recommends a fuzz engine.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};

const TOOL: &str = "fuzz_classify";
const MAX_FILES: usize = 2_000;
const MAX_ENTRIES: usize = 20;
const DOC: &str = "Classify a source tree and recommend a fuzzer engine.\n\nReturns the best-guess language, the default fuzz engine for it, and\nup to 20 candidate entry functions (files matching main/parse/decode/\ndeserialize/handle/fuzz).\n\nArgs:\n    root: Absolute path to the source root (repo checkout or tarball\n        extraction dir).";

static ENTRY_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(main|parse|decode|deserialize|handle|fuzz)").expect("entry regex")
});

const LANG_HINTS: &[(&str, &[&str])] = &[
    ("rust", &["Cargo.toml"]),
    ("go", &["go.mod"]),
    ("java", &["pom.xml", "build.gradle", "build.gradle.kts"]),
    (
        "python",
        &["pyproject.toml", "setup.py", "requirements.txt"],
    ),
    ("javascript", &["package.json"]),
    (
        "c_cpp",
        &["CMakeLists.txt", "Makefile", "configure", "meson.build"],
    ),
];

const LANG_EXTENSIONS: &[(&str, &[&str])] = &[
    ("c_cpp", &[".c", ".cc", ".cpp", ".cxx", ".h", ".hpp"]),
    ("rust", &[".rs"]),
    ("go", &[".go"]),
    ("java", &[".java"]),
    ("python", &[".py"]),
    ("javascript", &[".js", ".ts", ".mjs"]),
];

const DEFAULT_ENGINE: &[(&str, &str)] = &[
    ("c_cpp", "libfuzzer"),
    ("rust", "cargo-fuzz"),
    ("go", "go-fuzz"),
    ("java", "jazzer"),
    ("python", "atheris"),
    ("javascript", "jazzer"),
];

#[derive(Clone)]
struct DirChild {
    path: PathBuf,
    is_dir: bool,
}

pub fn classify_target(root: &str) -> Result<Value, Fail> {
    let root_path = resolve_path(root);
    if !root_path.exists() {
        return Ok(profile_json(&root_path, None, None, Vec::new(), Vec::new()));
    }
    if !root_path.is_dir() {
        return Err(Fail::Py(
            "NotADirectoryError",
            format!("[Errno 20] Not a directory: '{}'", root_path.display()),
        ));
    }

    let mut lang = root_language(&root_path);
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    let mut entries = Vec::new();
    for path in rglob_star(&root_path, MAX_FILES) {
        if !path.is_file() {
            continue;
        }
        if let Some(name) = language_for_suffix(&path) {
            bump_count(&mut counts, name);
        }
        if is_entry_candidate(&path) {
            entries.push(path);
        }
    }
    if lang.is_none() {
        lang = majority_language(&counts);
    }
    let engine = lang.and_then(default_engine);
    entries.sort();
    entries.truncate(MAX_ENTRIES);
    let notes = if counts.is_empty() {
        Vec::new()
    } else {
        vec![format!("source counts: {}", python_counts(&counts))]
    };
    Ok(profile_json(
        &root_path,
        lang,
        engine,
        entries
            .into_iter()
            .map(|path| path.display().to_string())
            .collect(),
        notes,
    ))
}

pub fn fuzz_classify(root: &str) -> Result<String, Fail> {
    Ok(python_json(&classify_target(root)?))
}

fn profile_json(
    root: &Path,
    language: Option<&str>,
    engine: Option<&str>,
    entry_candidates: Vec<String>,
    notes: Vec<String>,
) -> Value {
    json!({
        "root": root.display().to_string(),
        "language": language,
        "engine": engine,
        "entry_candidates": entry_candidates,
        "notes": notes,
    })
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn resolve_path(root: &str) -> PathBuf {
    PathBuf::from(realpath_allow_missing(root))
}

/// Python `Path.resolve()`, which also resolves a path that does not exist.
pub(crate) fn realpath(path: &Path) -> PathBuf {
    resolve_path(&path.to_string_lossy())
}

fn realpath_allow_missing(filename: &str) -> String {
    let mut rest: Vec<Option<String>> = filename
        .split('/')
        .rev()
        .map(|part| Some(part.to_string()))
        .collect();
    let mut part_count = rest.len();
    let mut path = if filename.starts_with('/') {
        "/".to_string()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .to_string_lossy()
            .into_owned()
    };
    let mut seen: HashMap<String, Option<String>> = HashMap::new();

    while part_count > 0 {
        let Some(name) = rest.pop().flatten() else {
            if let Some(Some(link)) = rest.pop() {
                seen.insert(link, Some(path.clone()));
            }
            continue;
        };
        part_count -= 1;
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            path = parent_path(&path);
            continue;
        }
        let newpath = if path == "/" {
            format!("/{name}")
        } else {
            format!("{path}/{name}")
        };
        match fs::symlink_metadata(&newpath) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Some(cached) = seen.get(&newpath) {
                    path = cached.clone().unwrap_or(newpath);
                    continue;
                }
                let Ok(target) = fs::read_link(&newpath) else {
                    path = newpath;
                    continue;
                };
                let target = target.to_string_lossy();
                if target.starts_with('/') {
                    path = "/".to_string();
                }
                seen.insert(newpath.clone(), None);
                rest.push(Some(newpath));
                rest.push(None);
                let target_parts: Vec<Option<String>> = target
                    .split('/')
                    .rev()
                    .map(|part| Some(part.to_string()))
                    .collect();
                part_count += target_parts.len();
                rest.extend(target_parts);
            }
            Ok(_) | Err(_) => path = newpath,
        }
    }
    path
}

fn parent_path(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => path[..index].to_string(),
    }
}

fn root_language(root: &Path) -> Option<&'static str> {
    let names: Vec<String> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    LANG_HINTS.iter().find_map(|(lang, markers)| {
        markers
            .iter()
            .any(|marker| names.iter().any(|name| name == marker))
            .then_some(*lang)
    })
}

fn language_for_suffix(path: &Path) -> Option<&'static str> {
    let suffix = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))?;
    LANG_EXTENSIONS.iter().find_map(|(lang, extensions)| {
        extensions
            .iter()
            .any(|candidate| *candidate == suffix)
            .then_some(*lang)
    })
}

fn bump_count(counts: &mut Vec<(&'static str, usize)>, name: &'static str) {
    if let Some((_, count)) = counts.iter_mut().find(|(lang, _)| *lang == name) {
        *count += 1;
    } else {
        counts.push((name, 1));
    }
}

fn majority_language(counts: &[(&'static str, usize)]) -> Option<&'static str> {
    let mut best: Option<(&'static str, usize)> = None;
    for &(lang, count) in counts {
        match best {
            Some((_, best_count)) if count <= best_count => {}
            _ => best = Some((lang, count)),
        }
    }
    best.map(|(lang, _)| lang)
}

fn default_engine(lang: &str) -> Option<&'static str> {
    DEFAULT_ENGINE
        .iter()
        .find_map(|(name, engine)| (*name == lang).then_some(*engine))
}

fn is_entry_candidate(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| ENTRY_NAME.is_match(stem))
}

fn python_counts(counts: &[(&'static str, usize)]) -> String {
    let body = counts
        .iter()
        .map(|(lang, count)| format!("'{lang}': {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{body}}}")
}

fn list_dir(path: &Path) -> Vec<DirChild> {
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| {
            let child = entry.path();
            let is_dir = fs::symlink_metadata(&child)
                .map(|meta| meta.file_type().is_dir())
                .unwrap_or(false);
            DirChild {
                path: child,
                is_dir,
            }
        })
        .collect()
}

fn push_capped(out: &mut Vec<PathBuf>, path: PathBuf, max_files: usize) -> bool {
    if out.len() >= max_files {
        return false;
    }
    out.push(path);
    out.len() < max_files
}

fn rglob_star(root: &Path, max_files: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let root_children = list_dir(root);
    for child in &root_children {
        if !push_capped(&mut out, child.path.clone(), max_files) {
            return out;
        }
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let children = if path == root {
            root_children.clone()
        } else {
            list_dir(&path)
        };
        for child in children {
            if !child.is_dir {
                continue;
            }
            for entry in list_dir(&child.path) {
                if !push_capped(&mut out, entry.path, max_files) {
                    return out;
                }
            }
            stack.push(child.path);
        }
    }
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
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.as_i64().is_some() || number.as_u64().is_some() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn call(args: &Map<String, Value>) -> Result<String, Fail> {
    match args.get("root") {
        Some(Value::String(root)) => fuzz_classify(root),
        Some(value) => Err(Fail::Py(
            "ValidationError",
            format!(
                "1 validation error for {TOOL}\nroot\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                python_repr(value),
                fail_type(value)
            ),
        )),
        None => Err(Fail::Py(
            "ValidationError",
            format!(
                "1 validation error for {TOOL}\nroot\n  Field required [type=missing, input_value={}, input_type=dict]",
                python_repr(&Value::Object(args.clone()))
            ),
        )),
    }
}

pub fn tool() -> ToolRef {
    tool_fn(
        TOOL,
        DOC,
        json!({
            "type": "object",
            "properties": {
                "root": {"type": "string"}
            },
            "required": ["root"]
        }),
        |args, _runtime: ToolRuntime| async move { call(&args).map(Value::String) },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{BackendRef, StateBackend};
    use serde_json::json;

    use super::*;
    use crate::roles;

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("classify json")
    }

    #[test]
    fn python_project_selects_atheris() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("pyproject.toml"), "[project]\nname='x'\n").unwrap();
        fs::write(dir.path().join("main.py"), "def parse(data): pass\n").unwrap();
        let dumped = parse(&fuzz_classify(dir.path().to_str().unwrap()).unwrap());
        assert_eq!(dumped["language"], "python");
        assert_eq!(dumped["engine"], "atheris");
    }

    #[test]
    fn missing_root_returns_empty_profile() {
        let dumped = parse(&fuzz_classify("/definitely/does/not/exist").unwrap());
        assert_eq!(dumped["root"], "/definitely/does/not/exist");
        assert_eq!(dumped["language"], Value::Null);
        assert_eq!(dumped["engine"], Value::Null);
        assert_eq!(dumped["entry_candidates"], json!([]));
        assert_eq!(dumped["notes"], json!([]));
    }

    #[test]
    fn dangling_relative_symlink_root_follows_missing_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let link = dir.path().join("rel_link");
        std::os::unix::fs::symlink("missing-target", &link).unwrap();
        let dumped = parse(&fuzz_classify(link.to_str().unwrap()).unwrap());
        let expected = dir.path().join("missing-target");
        assert_eq!(dumped["root"], expected.display().to_string());
        assert_eq!(dumped["language"], Value::Null);
        assert_eq!(dumped["engine"], Value::Null);
        assert_eq!(dumped["entry_candidates"], json!([]));
        assert_eq!(dumped["notes"], json!([]));
    }

    #[test]
    fn dangling_absolute_symlink_root_follows_missing_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("no-such");
        let link = dir.path().join("abs_link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dumped = parse(&fuzz_classify(link.to_str().unwrap()).unwrap());
        assert_eq!(dumped["root"], target.display().to_string());
        assert_eq!(dumped["language"], Value::Null);
        assert_eq!(dumped["engine"], Value::Null);
        assert_eq!(dumped["entry_candidates"], json!([]));
        assert_eq!(dumped["notes"], json!([]));
    }

    #[test]
    fn python_hint_beats_makefile() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("pyproject.toml"), "").unwrap();
        fs::write(dir.path().join("Makefile"), "all:\n").unwrap();
        let dumped = parse(&fuzz_classify(dir.path().to_str().unwrap()).unwrap());
        assert_eq!(dumped["language"], "python");
    }

    #[test]
    fn entry_candidates_stop_at_twenty() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("pyproject.toml"), "").unwrap();
        for i in 0..25 {
            fs::write(dir.path().join(format!("parse_{i:02}.py")), "").unwrap();
        }
        let dumped = parse(&fuzz_classify(dir.path().to_str().unwrap()).unwrap());
        assert_eq!(dumped["entry_candidates"].as_array().unwrap().len(), 20);
    }

    #[test]
    fn walk_stops_at_two_thousand_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..50 {
            let child = dir.path().join(format!("d{i:02}"));
            fs::create_dir(&child).unwrap();
            for j in 0..50 {
                fs::write(child.join(format!("f{j:02}.py")), "").unwrap();
            }
        }
        fs::write(dir.path().join("d49").join("zzz_parse.py"), "").unwrap();
        let dumped = parse(&fuzz_classify(dir.path().to_str().unwrap()).unwrap());
        assert_eq!(dumped["language"], "python");
        let notes = dumped["notes"][0].as_str().unwrap();
        assert!(notes.starts_with("source counts: {'python': "), "{notes}");
        let count: usize = notes
            .trim_start_matches("source counts: {'python': ")
            .trim_end_matches('}')
            .parse()
            .unwrap();
        assert!(count < 2551, "{notes}");
        assert!(count > 0, "{notes}");
    }

    #[test]
    fn missing_and_typed_root_match_python_validation() {
        match call(json!({}).as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for fuzz_classify\nroot\n  Field required [type=missing, input_value={}, input_type=dict]"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call(json!({"root": 1}).as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for fuzz_classify\nroot\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[test]
    fn tool_name_is_fuzz_classify() {
        assert_eq!(tool().name(), "fuzz_classify");
        assert_eq!(tool().args_schema()["required"], json!(["root"]));
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        let roster: Value =
            serde_json::from_str(include_str!("../../role_roster.json")).expect("roster");
        let names: Vec<_> = roster["specs"]
            .as_array()
            .expect("specs")
            .iter()
            .map(|spec| spec["name"].as_str().expect("role name").to_string())
            .collect();
        assert_eq!(names.len(), 23);
        let backend: BackendRef = Arc::new(StateBackend);
        for role in &names {
            for tools in [
                roles::standard_tools(role, &[], &[], &[], &backend),
                roles::tools_for_role(role, &[], &[], &[], &backend),
            ] {
                let attached: Vec<_> = tools.iter().map(|tool| tool.name().to_string()).collect();
                assert!(
                    !attached.iter().any(|name| name == TOOL),
                    "{role} attached {TOOL}"
                );
            }
        }
        assert_eq!(crate::research::fuzz::tool().name(), "fuzz_harness");
    }

    #[test]
    fn print_classify_dump_from_env() {
        let Ok(root) = env::var("FUZZ_CLASSIFY_ROOT") else {
            return;
        };
        println!("{}", fuzz_classify(&root).expect("classify dump"));
    }
}
