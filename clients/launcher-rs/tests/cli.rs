//! Compares whole runs of the launcher with recorded runs of the Go launcher,
//! in an empty home and without any container program.

mod support;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;

use serde::Deserialize;

#[derive(Debug, PartialEq, Deserialize)]
struct Case {
    args: Vec<String>,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A run in an empty home with nothing to read.
fn start(home: &Path, args: &[String]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_decepticon"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("DECEPTICON_HOME", home.join(".decepticon"))
        .env("PATH", home)
        .env("TERM", "dumb")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn run(args: &[String]) -> Case {
    let home = tempfile::tempdir().unwrap();
    let mut child = start(home.path(), args);
    let stdout = support::read(child.stdout.take().unwrap());
    let stderr = support::read(child.stderr.take().unwrap());
    let text = |output: JoinHandle<Vec<u8>>| String::from_utf8(output.join().unwrap()).unwrap();
    Case {
        args: args.to_vec(),
        stdout: text(stdout),
        stderr: text(stderr),
        // None, and so different from every recorded run, after a signal.
        code: child.wait().unwrap().code(),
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

/// The memory that a program uses, in megabytes.
#[cfg(target_os = "linux")]
fn memory(child: &Child) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{}/status", child.id())).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS:"));
    let number = line.and_then(|line| line.split_whitespace().nth(1));
    number.unwrap().parse::<u64>().unwrap() / 1024
}

/// Without input the wizard repeats its questions, as the Go launcher does. It
/// must need no more memory for that, and end when nobody reads the output.
#[cfg(target_os = "linux")]
#[test]
fn a_wizard_without_input_needs_no_more_memory_and_ends_with_its_reader() {
    use std::io::Read as _;
    use std::os::unix::process::ExitStatusExt as _;

    let home = tempfile::tempdir().unwrap();
    let mut child = start(home.path(), &["onboard".to_owned()]);
    let mut stdout = child.stdout.take().unwrap();
    let mut read = |megabytes: u64| {
        let mut part = (&mut stdout).take(megabytes << 20);
        let count = std::io::copy(&mut part, &mut std::io::sink()).unwrap();
        assert_eq!(count, megabytes << 20, "the wizard has ended");
    };
    read(4);
    let before = memory(&child);
    read(60);
    let after = memory(&child);
    drop(stdout);
    let status = child.wait().unwrap();
    assert!(after <= before + 8, "from {before} MB to {after} MB");
    const SIGPIPE: i32 = 13;
    assert_eq!(status.signal(), Some(SIGPIPE), "{status}");
}
