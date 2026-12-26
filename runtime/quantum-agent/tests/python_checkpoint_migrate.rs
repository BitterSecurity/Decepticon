//! CLI behavior of python_checkpoint_migrate that does not need Postgres.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_python_checkpoint_migrate"))
}

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .args(args)
        .output()
        .expect("run python_checkpoint_migrate")
}

#[test]
fn inspect_refuses_a_missing_store() {
    let output = cli(&["inspect", "/tmp/pcm-missing-store-does-not-exist"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("SOURCE is not a stopped .langgraph_api store")
            || stderr.contains("missing"),
        "{stderr}"
    );
}

#[test]
fn inspect_refuses_a_missing_ops_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".langgraph_checkpoint.1.pckl"), b"x").unwrap();
    let output = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(!output.status.success());
}

#[test]
fn inspect_refuses_a_missing_checkpoint_shard() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"x").unwrap();
    let output = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(!output.status.success());
}

#[test]
fn inspect_prints_hashes_and_no_pickle_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join(".langgraph_checkpoint.1.pckl"),
        b"secret-bytes",
    )
    .unwrap();
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"ops-bytes").unwrap();
    let output = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(".langgraph_ops.pckl"));
    assert!(stdout.contains("sha256"));
    assert!(!stdout.contains("secret-bytes"));
    assert!(!stdout.contains("ops-bytes"));
}

#[test]
fn migrate_refuses_a_live_writer_cwd() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".langgraph_checkpoint.1.pckl"), b"x").unwrap();
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"ops").unwrap();
    let mut child = Command::new("sleep")
        .arg("30")
        .current_dir(dir.path())
        .spawn()
        .expect("live writer");
    let output = cli(&[
        "migrate",
        dir.path().to_str().unwrap(),
        "postgresql://pcm:pcm-local@127.0.0.1:1/absent",
    ]);
    let _ = child.kill();
    let _ = child.wait();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("SOURCE is live"), "{stderr}");
}
