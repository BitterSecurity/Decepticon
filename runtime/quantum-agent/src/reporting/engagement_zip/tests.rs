use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::*;
use crate::python_call::recorded;
use crate::python_tool::parity;

/// Extracts a bundle and gives `{entry name: text}`.
fn extracted(archive: &Path) -> Value {
    let target = tempfile::tempdir().unwrap();
    Archive::open(archive)
        .unwrap()
        .extract_all(target.path().to_str().unwrap())
        .unwrap();
    recorded::files_after(target.path())
}

fn zip_files(files: &Value) -> Vec<String> {
    let names = files.as_object().unwrap().keys();
    names
        .filter(|name| name.ends_with(".zip"))
        .cloned()
        .collect()
}

fn replay(case: &Value, root: &Path) -> Value {
    let args: Map<String, Value> = case["args"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| {
            let text = value.as_str().unwrap();
            (
                name.clone(),
                json!(text.replace("<workspace>", root.to_str().unwrap())),
            )
        })
        .collect();
    let archive = root.join("in.zip");
    if let Some(data) = case["archive"].as_str() {
        fs::write(&archive, STANDARD.decode(data).unwrap()).unwrap();
    }
    let tool = case["tool"].as_str().unwrap();
    let mut actual = recorded::outcome(call(tool, root.to_str(), &args));
    if tool == "import_engagement_zip" {
        if archive.exists() {
            fs::remove_file(&archive).unwrap();
        }
        actual["files_after"] = recorded::files_after(root);
        return actual;
    }
    let archives = zip_files(&recorded::files_after(root));
    actual["archives"] = json!(archives);
    if let Some(name) = archives.first() {
        let entries = extracted(&root.join(name));
        let directory = central_directory(&root.join(name));
        actual["entries"] = entries
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, text)| {
                let (method, mode) = directory[name];
                let mode = (name == "metadata.json").then_some(mode);
                (name.clone(), json!([method, mode, text]))
            })
            .collect::<Map<_, _>>()
            .into();
    }
    actual
}

/// Compression method and Unix mode of each entry, read without the reader
/// under test. The archives here have no comment and no ZIP64 fields.
fn central_directory(archive: &Path) -> BTreeMap<String, (u16, u32)> {
    let data = fs::read(archive).unwrap();
    let short = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]);
    let long = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let end = data.len() - 22;
    let mut at = long(end + 16) as usize;
    let mut entries = BTreeMap::new();
    for _ in 0..short(end + 10) {
        assert_eq!(&data[at..at + 4], b"PK\x01\x02");
        let name = at + 46..at + 46 + usize::from(short(at + 28));
        let next = name.end + usize::from(short(at + 30)) + usize::from(short(at + 32));
        let name = String::from_utf8(data[name].to_vec()).unwrap();
        entries.insert(name, (short(at + 10), long(at + 38) >> 16));
        at = next;
    }
    entries
}

#[cfg(unix)]
#[test]
fn file_modes_are_kept() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("run.sh");
    fs::write(&script, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
    let (reply, _) = exported(directory.path(), "");
    let entries = central_directory(Path::new(reply["path"].as_str().unwrap()));
    assert_eq!(entries["workspace/run.sh"], (8, 0o100_750));
}

#[test]
fn bundle_tools_match_recorded_python_calls() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/parity-units/engagement_zip.json"
    ))
    .unwrap();
    parity::assert_specs_match(&fixture, &tools());
    for case in fixture["cases"].as_array().unwrap() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("acme");
        fs::create_dir(&root).unwrap();
        recorded::write_files(&root, &case["files"]);
        let actual = replay(case, &root);
        assert_eq!(
            recorded::mask(&actual, root.to_str().unwrap()),
            case["expected"],
            "{}",
            case["name"]
        );
        assert!(
            zip_files(&recorded::files_after(directory.path())).len() <= 1,
            "{} wrote outside the workspace",
            case["name"]
        );
    }
}

fn exported(root: &Path, output: &str) -> (Value, Value) {
    let reply = export(root.to_str().unwrap(), output).unwrap();
    let reply: Value = serde_json::from_str(&reply).unwrap();
    let entries = extracted(Path::new(reply["path"].as_str().unwrap()));
    (reply, entries)
}

#[test]
fn missing_workspace_is_reported() {
    let reply = export("/no/such/workspace", "").unwrap();
    assert!(reply.contains("workspace not found"), "{reply}");
}

#[test]
fn import_defaults_to_the_shared_directory() {
    let target = default_target(Path::new("/x/not.a.zip"));
    assert_eq!(target, "/workspace/imported/not.a");
}

#[cfg(unix)]
#[test]
fn links_are_followed_to_files_and_not_to_directories() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("acme");
    fs::create_dir(&root).unwrap();
    fs::create_dir(directory.path().join("outside")).unwrap();
    fs::write(directory.path().join("outside/f.txt"), "linked").unwrap();
    symlink(directory.path().join("outside"), root.join("dir")).unwrap();
    symlink(directory.path().join("outside/f.txt"), root.join("file")).unwrap();
    symlink(directory.path().join("missing"), root.join("broken")).unwrap();
    let (reply, entries) = exported(&root, "");
    assert_eq!(reply["file_count"], 1);
    assert_eq!(entries["workspace/file"], "linked");
    assert_eq!(entries.as_object().unwrap().len(), 2, "{entries}");
}

#[cfg(unix)]
#[test]
fn old_timestamps_fail_and_leave_a_complete_archive() {
    let directory = tempfile::tempdir().unwrap();
    let old = directory.path().join("old.txt");
    fs::write(&old, "x").unwrap();
    let file = File::options().write(true).open(&old).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
    let output = tempfile::tempdir().unwrap();
    let output = output.path().join("o.zip");
    let error = export(directory.path().to_str().unwrap(), output.to_str().unwrap());
    assert_eq!(error.unwrap_err().kind, "ValueError");
    assert_eq!(extracted(&output), json!({}));
}

#[test]
fn bundle_inside_the_workspace_does_not_grow_forever() {
    let root = tempfile::tempdir().unwrap();
    // Incompressible data that is larger than the compressor's buffers.
    let noise: Vec<u8> = (0u32..60_000)
        .flat_map(|n| {
            use sha2::Digest;
            sha2::Sha256::digest(n.to_le_bytes()).to_vec()
        })
        .collect();
    fs::write(root.path().join("noise"), &noise).unwrap();
    let output = root.path().join("bundle.zip");
    let reply = export(root.path().to_str().unwrap(), output.to_str().unwrap()).unwrap();
    assert!(reply.contains("\"exported\": true"));
    assert!(fs::metadata(&output).unwrap().len() < 3 * noise.len() as u64);
}

#[test]
fn large_data_round_trips() {
    let root = tempfile::tempdir().unwrap();
    let text: String = (0..200_000).map(|n| format!("{n} ")).collect();
    fs::write(root.path().join("t.txt"), &text).unwrap();
    let (reply, entries) = exported(root.path(), "");
    assert_eq!(entries["workspace/t.txt"], text);
    assert_eq!(reply["total_bytes"], text.len());
}

#[tokio::test]
async fn graph_calls_export_the_bound_workspace_and_import_it() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("acme");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    let archive = directory.path().join("b.zip");
    let args = json!({"output_path": archive.to_str().unwrap()});
    let reply =
        parity::invoke_in_graph(tools(), "export_engagement_zip", args.clone(), Some(&root)).await;
    assert!(reply.contains("\"file_count\": 1"), "{reply}");
    let unbound = parity::invoke_in_graph(tools(), "export_engagement_zip", args, None).await;
    assert!(unbound.contains(UNBOUND), "{unbound}");
    let target = directory.path().join("in");
    let args = json!({"zip_path": archive.to_str().unwrap(), "target_workspace": target.to_str().unwrap()});
    let reply = parity::invoke_in_graph(tools(), "import_engagement_zip", args, None).await;
    assert!(reply.contains("\"imported\": true"), "{reply}");
    assert_eq!(fs::read(target.join("workspace/a.txt")).unwrap(), b"a");
}
