use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    default: Default,
    trees: Vec<Tree>,
}

#[derive(Deserialize)]
struct Default {
    code: i32,
    scanned: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tree {
    name: String,
    root: String,
    #[serde(default)]
    strict: bool,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    files_hex: BTreeMap<String, String>,
    #[serde(default)]
    links: BTreeMap<String, String>,
    expected: Expected,
}

#[derive(Deserialize)]
struct Expected {
    code: i32,
    stdout: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("fixtures/bias_check.json")).expect("fixture")
}

fn check(directory: &Path, arguments: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_bias_check"))
        .args(arguments)
        .current_dir(directory)
        .output()
        .expect("bias check");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8");
    (output.status.code(), stdout)
}

fn write(root: &Path, name: &str, content: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    fs::write(path, content).expect("file");
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

#[cfg(unix)]
#[test]
fn trees_match_recorded_python_reports() {
    for tree in fixture().trees {
        let directory = tempfile::tempdir().expect("directory");
        for (name, content) in &tree.files {
            write(directory.path(), name, content.as_bytes());
        }
        for (name, content) in &tree.files_hex {
            write(directory.path(), name, &unhex(content));
        }
        for (name, target) in &tree.links {
            std::os::unix::fs::symlink(target, directory.path().join(name)).expect("link");
        }
        let mut arguments = vec!["--root", tree.root.as_str()];
        if tree.strict {
            arguments.push("--strict");
        }
        let (code, stdout) = check(directory.path(), &arguments);
        assert_eq!(stdout, tree.expected.stdout, "{}", tree.name);
        assert_eq!(code, Some(tree.expected.code), "{}", tree.name);
    }
}

#[test]
fn the_default_run_scans_nothing_like_python() {
    let expected = fixture().default;
    let (code, stdout) = check(Path::new("."), &[]);
    assert_eq!(code, Some(expected.code));
    assert_eq!(
        stdout.split(" under ").next(),
        Some(expected.scanned.as_str())
    );
}
