mod discovery;
mod lifecycle;
mod picker;
mod replies;
mod requests;
mod resolve;
mod scope;
mod scope_files;
mod threads;
mod wizard;
mod workspace;

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Output of the Go package, see `tests/golden/engagement`.
fn golden(name: &str) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/engagement");
    serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap()
}

fn rows(name: &str) -> Vec<Value> {
    golden(name).as_array().unwrap().clone()
}

fn strings(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

/// The golden files keep every byte of a document as one character.
fn latin(value: &Value) -> Vec<u8> {
    let text = value.as_str().unwrap();
    text.chars().map(|c| u8::try_from(c).unwrap()).collect()
}

fn shared_testdata(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join("packages/decepticon-core/tests/testdata")
        .join(name)
}

fn write_roe(root: &Path, document: impl AsRef<[u8]>) {
    std::fs::create_dir_all(root.join("plan")).unwrap();
    std::fs::write(root.join("plan/roe.json"), document).unwrap();
}

const APPROVED: &str =
    r#"{"machine_enforcement":{"mode":"enforce","in_scope":["example.com"],"out_of_scope":[]}}"#;
