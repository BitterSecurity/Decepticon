use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::json;

use super::files::write_atomic;
use super::*;
use crate::python_text::parity::in_workspace;
use crate::python_tool::parity::read_fixture;
use crate::python_tool::python_error;

fn fixture() -> Value {
    read_fixture(include_str!(
        "../../../fixtures/parity-units/runtime_shutdown.json"
    ))
}

fn write_files(case: &Value, root: &Path) {
    for (name, text) in case["files"].as_object().into_iter().flatten() {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text.as_str().unwrap()).unwrap();
    }
}

fn collect_files(root: &Path, directory: &Path, files: &mut BTreeMap<String, String>) {
    let time = regex::Regex::new(r#"("(?:saved_at|ts)": )[\d.]+"#).unwrap();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(root, &path, files);
            continue;
        }
        let name = path.strip_prefix(root).unwrap().to_str().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let text = time.replace_all(&text, "${1}\"<time>\"").into_owned();
        files.insert(name.replace('\\', "/"), text);
    }
}

fn files_after(root: &Path) -> Value {
    let mut files = BTreeMap::new();
    collect_files(root, root, &mut files);
    json!(files)
}

fn provider(state: Value) -> StateProvider {
    Arc::new(move || Ok(state.clone()))
}

fn in_time() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

#[test]
fn checkpoints_match_recorded_python_results() {
    let fixture = fixture();
    let cases = fixture["flushes"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap();
        write_files(case, directory.path());
        let mut state = in_workspace(&case["state"], root);
        if state.get("knowledge_graph") == Some(&json!("<kg>")) {
            state["knowledge_graph"] = fixture["knowledge_graph"].clone();
        }
        let result = run_flush(Some(&provider(state)), "SIGINT", in_time());
        let line = result.summary_line("SIGINT").replace(root, "<workspace>");
        let found = json!({"line": line, "files": files_after(directory.path())});
        assert_eq!(found, case["expected"], "{}", case["name"]);
    }
}

#[test]
fn a_checkpoint_needs_a_provider_and_time() {
    let nothing = run_flush(None, "SIGINT", in_time());
    assert!(nothing.workspace.is_none() && nothing.errors.is_empty());

    let failing: StateProvider = Arc::new(|| Err(python_error("RuntimeError", "no 'state'")));
    let failed = run_flush(Some(&failing), "SIGINT", in_time());
    assert_eq!(
        failed.errors,
        [r#"state_provider failed: RuntimeError("no 'state'")"#]
    );

    let directory = tempfile::tempdir().unwrap();
    let state = json!({"workspace_path": directory.path().to_str(), "objectives": []});
    let late = run_flush(Some(&provider(state)), "SIGINT", Instant::now());
    assert!(!late.opplan_written && late.errors.is_empty());
    assert_eq!(files_after(directory.path()), json!({}));
}

#[test]
fn a_hanging_part_does_not_stop_the_next() {
    let mut result = FlushResult::default();
    let start = Instant::now();
    let deadline = start + Duration::from_millis(200);
    let hung = result.step("findings", deadline, || {
        thread::sleep(Duration::from_secs(5));
        Ok(1)
    });
    assert_eq!(hung, None);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].starts_with("findings: timed out after 0."));

    assert_eq!(result.step("opplan", in_time(), || Ok(2)), Some(2));
    let broken: Option<()> = result.step("event", in_time(), || panic!("broken part"));
    assert_eq!(broken, None);
    assert_eq!(result.errors[1], "event: panic");
}

#[test]
fn an_atomic_write_leaves_no_temporary_file() {
    let directory = tempfile::tempdir().unwrap();
    write_atomic(&directory.path().join("out/file.md"), "hello\n").unwrap();
    assert_eq!(
        files_after(directory.path()),
        json!({"out/file.md": "hello\n"})
    );
}

#[test]
fn only_the_first_signal_starts_a_checkpoint() {
    let mut shared = Shared {
        provider: None,
        installed: true,
        last_signal: None,
        flushing: false,
    };
    let start = Instant::now();
    assert!(shared.first_signal(start));
    assert!(!shared.first_signal(start + DUPLICATE_SIGNAL_WINDOW));
    assert!(!shared.first_signal(start + DUPLICATE_SIGNAL_WINDOW * 3));
}

/// The signal tests. Each case runs this test binary again as a child process,
/// which installs the handlers and sends itself the signals.
#[cfg(unix)]
mod signals {
    use std::process::{Command, Output, Stdio};

    use super::*;

    const CASE: &str = "DECEPTICON_TEST_SHUTDOWN_CASE";
    const CHILD: &str = "runtime::shutdown::tests::signals::child_process";

    fn state_provider(case: Value) -> StateProvider {
        Arc::new(move || {
            thread::sleep(Duration::from_millis(
                case["delay_ms"].as_u64().unwrap_or(0),
            ));
            match &case["state"] {
                Value::String(_) => Err(python_error("RuntimeError", "no state")),
                state => Ok(state.clone()),
            }
        })
    }

    #[test]
    fn child_process() {
        use rustix::process::{Signal, getpid, kill_process};

        let Some(case) = std::env::var_os(CASE) else {
            return;
        };
        let case: Value = serde_json::from_str(&fs::read_to_string(case).unwrap()).unwrap();
        install_shutdown_handlers(provider(json!({})));
        install_shutdown_handlers(state_provider(case.clone()));
        for signal in case["signals"].as_array().unwrap() {
            let signal = match signal.as_str().unwrap() {
                "SIGINT" => Signal::INT,
                _ => Signal::TERM,
            };
            kill_process(getpid(), signal).unwrap();
            thread::sleep(Duration::from_millis(300));
        }
        thread::sleep(Duration::from_secs(20));
        std::process::exit(99);
    }

    fn run_child(case: &Value) -> Output {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("case.json");
        fs::write(&path, case.to_string()).unwrap();
        Command::new(std::env::current_exe().unwrap())
            .args([CHILD, "--exact", "--nocapture", "--test-threads=1"])
            .env(CASE, path)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The output without what the test harness prints before it.
    fn shutdown_output(output: &Output) -> String {
        let text = String::from_utf8(output.stdout.clone()).unwrap();
        let start = text.find("[shutdown]").unwrap_or(text.len());
        text[start..].to_owned()
    }

    #[test]
    fn exits_match_recorded_python_runs() {
        let fixture = fixture();
        let cases = fixture["signals"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().to_str().unwrap();
            write_files(case, directory.path());
            let output = run_child(&in_workspace(case, root));
            let found = json!({
                "code": output.status.code(),
                "stdout": shutdown_output(&output).replace(root, "<workspace>"),
                "files": files_after(directory.path()),
            });
            assert_eq!(found, case["expected"], "{}", case["name"]);
        }
    }

    #[test]
    fn a_second_signal_exits_at_once() {
        let start = Instant::now();
        let case = json!({"state": {}, "signals": ["SIGINT", "SIGTERM"], "delay_ms": 10_000});
        let output = run_child(&case);
        assert_eq!(output.status.code(), Some(143));
        assert_eq!(shutdown_output(&output), "");
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn a_hanging_provider_delays_the_exit_only_to_the_limit() {
        let start = Instant::now();
        let case = json!({"state": {}, "signals": ["SIGINT"], "delay_ms": 60_000});
        let output = run_child(&case);
        assert_eq!(output.status.code(), Some(130));
        assert_eq!(
            shutdown_output(&output),
            "[shutdown] SIGINT: no workspace; skipped checkpoint\n"
        );
        assert!(start.elapsed() >= MAX_FLUSH);
        assert!(start.elapsed() < MAX_FLUSH + Duration::from_secs(4));
    }
}
