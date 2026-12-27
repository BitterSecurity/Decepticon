//! Compares the commands with recorded runs of the Python ones.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use base64::Engine;
use serde_json::Value;

use super::argparse::{Parser, Stop};
use super::{Console, run};
use crate::reporting::engagement_zip::reader::Archive;

const ARGUMENTS: &str = include_str!("../../fixtures/cli_argument_cases.json");
const CASES: &str = include_str!("../../fixtures/cli_cases.json");

fn strings(value: &Value) -> Vec<String> {
    let items = value.as_array().unwrap().iter();
    items
        .map(|item| item.as_str().unwrap().to_owned())
        .collect()
}

/// Whether `parser` treats the arguments of `case` as Python did.
fn check_arguments(parser: &'static Parser, case: &Value) -> Result<(), String> {
    let args = strings(&case["args"]);
    let result = parser.parse(&args);
    let Some(expected) = case["values"].as_object() else {
        let same = match &result {
            Err(Stop::Help(help)) => case["code"] == 0 && case["stdout"] == *help,
            Err(Stop::Usage(text)) => case["code"] == 2 && case["stderr"] == *text,
            Ok(_) => false,
        };
        return same
            .then_some(())
            .ok_or(format!("{args:?} gave {result:?}, not {case}"));
    };
    let Ok(parsed) = &result else {
        return Err(format!("{args:?} gave {result:?}, not {case}"));
    };
    let same = expected.iter().all(|(name, value)| match value {
        Value::Bool(set) => parsed.is_set(name) == *set,
        Value::String(text) if matches!(name.as_str(), "command" | "action") => {
            parsed.command == Some(text.as_str())
        }
        text => parsed.get(name) == text.as_str(),
    });
    let given = parsed.names().all(|name| expected.contains_key(name));
    (same && given)
        .then_some(())
        .ok_or(format!("{args:?} gave {parsed:?}, not {case}"))
}

#[test]
fn arguments_are_read_as_recorded() {
    let recorded: Value = serde_json::from_str(ARGUMENTS).unwrap();
    let parsers: [(&str, &'static Parser); 4] = [
        ("zip", &super::zip::PARSER),
        ("view", &super::view::PARSER),
        ("export-transcript", &super::transcript::PARSER),
        ("blue-engagement", &super::blue_engagement::PARSER),
    ];
    let mut wrong = Vec::new();
    for (name, parser) in parsers {
        let cases = recorded[name].as_array().unwrap();
        assert!(cases.len() > 90);
        wrong.extend(
            cases
                .iter()
                .filter_map(|case| check_arguments(parser, case).err()),
        );
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn write_input(path: &Path, content: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let field = |name: &str| content[name].as_str();
    if let Some(target) = field("link") {
        return std::os::unix::fs::symlink(target, path).unwrap();
    }
    let bytes = match field("b64") {
        Some(text) => base64::engine::general_purpose::STANDARD
            .decode(text)
            .unwrap(),
        None => content.as_str().or(field("text")).unwrap().into(),
    };
    fs::write(path, bytes).unwrap();
    let mode = content["mode"].as_u64().unwrap_or(0o644);
    let mode = std::os::unix::fs::PermissionsExt::from_mode(u32::try_from(mode).unwrap());
    fs::set_permissions(path, mode).unwrap();
}

/// Names, modes and texts of the entries in an archive.
fn archive_state(path: &Path) -> Option<Value> {
    let mut archive = Archive::open(path).ok()?;
    let mut entries = Vec::new();
    for index in 0..archive.entries().len() {
        let target = tempfile::tempdir().unwrap();
        archive
            .extract(index, target.path().to_str().unwrap())
            .ok()?;
        let entry = &archive.entries()[index];
        let text = fs::read_to_string(target.path().join(entry.name())).unwrap_or_default();
        entries.push(serde_json::json!([entry.name(), entry.mode(), text]));
    }
    Some(entries.into())
}

/// Everything below `dir`, as the recording script describes it.
fn state(root: &Path, dir: &Path, found: &mut BTreeMap<String, Value>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        if let Ok(target) = fs::read_link(&path) {
            found.insert(name, format!("link:{}", target.display()).into());
        } else if path.is_dir() {
            state(root, &path, found);
            found.insert(name + "/", Value::Null);
        } else {
            let text = || String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
            let content = archive_state(&path).unwrap_or_else(|| text().into());
            found.insert(name, content);
        }
    }
}

struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    after: BTreeMap<String, Value>,
}

async fn replay(case: &Value) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    for (name, content) in case["files"].as_object().into_iter().flatten() {
        if name.ends_with('/') {
            fs::create_dir_all(root.join(name)).unwrap();
        } else {
            write_input(&root.join(name), content);
        }
    }
    let place = |text: &str| text.replace("{root}", root.to_str().unwrap());
    let args: Vec<_> = strings(&case["args"])
        .iter()
        .map(|arg| place(arg))
        .collect();
    let mut env = std::collections::HashMap::from([("HOME".to_owned(), place("{root}/nohome"))]);
    for (name, value) in case["env"].as_object().into_iter().flatten() {
        env.insert(name.clone(), place(value.as_str().unwrap()));
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env,
    };
    let code = run(&args, &mut console).await.unwrap();
    let text = |bytes| {
        let text = String::from_utf8(bytes).unwrap();
        text.replace(root.to_str().unwrap(), "{root}")
    };
    let mut after = BTreeMap::new();
    state(&root, &root, &mut after);
    let (stdout, stderr) = (text(out), text(err));
    Outcome {
        code,
        stdout,
        stderr,
        after,
    }
}

/// The parts of `outcome` that differ from the recorded run.
fn differences(case: &Value, outcome: &Outcome) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut check = |name: &str, same: bool, actual: String| {
        if !same {
            wrong.push(format!(
                "{}: {name} {actual}\n  not {}",
                case["name"], case[name]
            ));
        }
    };
    check(
        "code",
        case["code"] == outcome.code,
        outcome.code.to_string(),
    );
    check(
        "stdout",
        case["stdout"] == outcome.stdout,
        outcome.stdout.clone(),
    );
    // Python ends an unexpected error with a traceback; its last line is kept.
    let raised = case["raised"] == true;
    let stderr = if raised {
        outcome.stderr.trim()
    } else {
        &outcome.stderr
    };
    check("stderr", case["stderr"] == *stderr, stderr.to_owned());
    let expected = case["after"].as_object().unwrap();
    let inputs = case["files"].as_object();
    let is_input = |name: &str| inputs.is_some_and(|files| files.contains_key(name));
    for (name, content) in &outcome.after {
        // The archives given as input hold unsafe entries on purpose.
        let unread = is_input(name) && name == "a.zip";
        let same = unread || expected.get(name) == Some(content);
        check("after", same, format!("{name}: {content}"));
    }
    let missing = expected
        .keys()
        .find(|name| !outcome.after.contains_key(*name));
    check("after", missing.is_none(), format!("without {missing:?}"));
    wrong
}

#[tokio::test]
async fn commands_match_the_recorded_runs() {
    let recorded: Value = serde_json::from_str(CASES).unwrap();
    let cases = recorded["cases"].as_array().unwrap();
    assert!(cases.len() > 75);
    let mut wrong = Vec::new();
    for case in cases {
        wrong.extend(differences(case, &replay(case).await));
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Starts `view` for a workspace and gives what it printed while serving.
async fn view(workspace: &Path, options: &[&str]) -> (String, String) {
    let mut args = vec!["view".to_owned(), workspace.to_str().unwrap().to_owned()];
    args.push("--no-open".into());
    args.extend(options.iter().map(|option| (*option).to_owned()));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env: std::collections::HashMap::new(),
    };
    let wait = std::time::Duration::from_millis(300);
    let served = tokio::time::timeout(wait, run(&args, &mut console)).await;
    assert!(served.is_err(), "the viewer must serve until it is stopped");
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out), text(err))
}

#[tokio::test]
async fn view_serves_the_workspace_it_prints() {
    let workspace = tempfile::tempdir().unwrap();
    let path = fs::canonicalize(workspace.path()).unwrap();
    let (out, err) = view(workspace.path(), &["--json"]).await;
    assert_eq!(err, "");
    let details: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(details["workspace"], path.to_str().unwrap());
    assert_eq!(details["host"], "127.0.0.1");
    let url = details["url"].as_str().unwrap();
    let status = url.replace("/?", "/api/status?");
    assert_eq!(reqwest::get(&status).await.unwrap().status(), 200);
    let without_token = status.split_once('?').unwrap().0;
    assert_eq!(reqwest::get(without_token).await.unwrap().status(), 401);

    let (out, _) = view(workspace.path(), &["--host", "localhost"]).await;
    let (address, place) = out.split_once('\n').unwrap();
    assert!(
        address.starts_with("Decepticon viewer: http://localhost:"),
        "{address}"
    );
    assert_eq!(place, format!("Workspace: {}\n", path.display()));
}

#[tokio::test]
async fn view_refuses_to_serve_beyond_loopback() {
    let workspace = tempfile::tempdir().unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env: std::collections::HashMap::new(),
    };
    let path = workspace.path().to_str().unwrap();
    let args = ["view", path, "--no-open", "--host", "0.0.0.0"].map(str::to_owned);
    assert_eq!(run(&args, &mut console).await.unwrap(), 2);
    let err = String::from_utf8(err).unwrap();
    assert!(err.starts_with("warning: binding beyond loopback"), "{err}");
    assert!(err.contains("limited to loopback addresses"), "{err}");
    assert!(out.is_empty());
}
