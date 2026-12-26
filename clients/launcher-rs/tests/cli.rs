//! Compares whole runs of the launcher with recorded runs of the Go launcher,
//! in an empty home and without any container program.

use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

#[derive(Debug, PartialEq, Deserialize)]
struct Case {
    args: Vec<String>,
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(args: &[String]) -> Case {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_decepticon"))
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("DECEPTICON_HOME", home.path().join(".decepticon"))
        .env("PATH", home.path())
        .env("TERM", "dumb")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Case {
        args: args.to_vec(),
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

#[test]
fn every_recorded_run_repeats() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/cli");
    let mut failed = Vec::new();
    for file in std::fs::read_dir(golden).unwrap() {
        let path = file.unwrap().path();
        let cases = std::fs::read_to_string(&path).unwrap();
        let cases: Vec<Case> = serde_json::from_str(&cases).unwrap();
        assert!(!cases.is_empty(), "{}", path.display());
        for want in cases {
            let got = run(&want.args);
            if got != want {
                println!("Go:   {want:#?}\nRust: {got:#?}");
                failed.push(want.args.join(" "));
            }
        }
    }
    assert!(failed.is_empty(), "different: {failed:#?}");
}
