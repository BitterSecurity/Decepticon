use std::fs;
use std::path::Path;
use std::process::Command;

use decepticon_sandbox_scanner::{ScanOptions, scan_shard};
use serde_json::{Value, json};
use tempfile::TempDir;

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn corpus() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "routes/app.py", b"from flask import request\nimport os\ndef ping():\n    host = request.args.get('host')\n    os.system(f'ping -c 1 {host}')\n");
    write(root.path(), "routes/search.py", b"import sqlite3\ndef search(q, cursor):\n    cursor.execute(\"SELECT * FROM products WHERE name='\" + q + \"'\")\n");
    write(
        root.path(),
        "src/env.js",
        b"const apiKey = process.env.API_KEY;\nchild_process.exec(apiKey);\n",
    );
    write(root.path(), "tests/noise.py", b"os.system('echo hi')\n");
    write(root.path(), "vendor/legacy.py", b"pickle.loads(data)\n");
    write(root.path(), "src/binary.py", b"os.system(1)\0");
    write(root.path(), "src/oversize.py", vec![b'x'; 512 * 1024 + 1]);
    root
}

fn options(root: &Path) -> ScanOptions {
    ScanOptions {
        root: root.into(),
        shard_idx: 0,
        shard_total: 1,
        extensions: String::new(),
        max_files: 5000,
        max_hits: 400,
    }
}

fn normalized(mut output: Value, root: &Path) -> Value {
    for hit in output["hits"].as_array_mut().unwrap() {
        let path = hit["path"]
            .as_str()
            .unwrap()
            .replace(root.to_str().unwrap(), "$ROOT");
        hit["path"] = json!(path);
    }
    output
}

fn expected(name: &str) -> Value {
    let fixtures: Value =
        serde_json::from_str(include_str!("../fixtures/legacy_scan_shard.json")).unwrap();
    fixtures[name].clone()
}

#[test]
fn matches_python_oracle_across_every_sink_pattern() {
    let root = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("code_exec.py", "eval(foo)\n"),
        ("os_exec.py", "os.system(foo)\n"),
        ("sql.py", "query(\"SELECT x FROM y\")\n"),
        ("ssrf.py", "requests.get(url)\n"),
        (
            "deserialize.py",
            "pickle.loads(data)\nyaml.load_safe(data)\n",
        ),
        ("xss.py", "element.innerHTML = x\n"),
        ("path.py", "send_file(request.x)\n"),
        ("ssti.py", "render_template_string(x)\n"),
        ("crypto.py", "MD5(x)\n"),
        ("auth.py", "verify=False\n"),
        ("secret_hardcode.py", "api_key=\"ABCDEFGHIJKLMNOP\"\n"),
        ("xxe.py", "etree.parse(x)\n"),
    ] {
        write(root.path(), name, content);
    }
    let actual = normalized(
        serde_json::to_value(scan_shard(&options(root.path())).unwrap()).unwrap(),
        root.path(),
    );
    let expected: Value =
        serde_json::from_str(include_str!("../fixtures/legacy_patterns.json")).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(actual["hits_returned"], 13);
}

#[test]
fn preserves_python_source_pattern_order() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "source.py",
        "request.args\nos.environ\nsys.argv\nsys.stdin\nread_text\nsocket.recv\nos.system(1)\n",
    );
    let response = scan_shard(&options(root.path())).unwrap();
    assert_eq!(response.hits.len(), 1);
    assert_eq!(response.hits[0].score, 1.0);
    assert_eq!(
        response.hits[0].source_hits,
        ["http_param", "env", "cli", "stdin", "file_read", "network"]
    );
}

#[test]
fn matches_python_oracle_for_polyglot_tree_shards_and_hit_cap() {
    let root = corpus();
    let mut scan = options(root.path());
    for (name, index, total, max_hits) in [
        ("all", 0, 1, 400),
        ("shard0", 0, 2, 400),
        ("shard1", 1, 2, 400),
        ("maxhits2", 0, 1, 2),
    ] {
        scan.shard_idx = index;
        scan.shard_total = total;
        scan.max_hits = max_hits;
        let actual = normalized(
            serde_json::to_value(scan_shard(&scan).unwrap()).unwrap(),
            root.path(),
        );
        assert_eq!(actual, expected(name), "{name}");
    }
}

#[test]
fn c_family_calls_are_judged_by_their_arguments() {
    let cases: Value =
        serde_json::from_str(include_str!("../fixtures/c_family_cases.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "case.cc", case["code"].as_str().unwrap());
        let mut hits = scan_shard(&options(root.path())).unwrap().hits;
        hits.sort_by_key(|hit| hit.line);
        let actual: Vec<Value> = hits
            .iter()
            .map(|hit| json!([hit.line, hit.sink_kind, hit.score]))
            .collect();
        assert_eq!(json!(actual), case["hits"], "{}", case["name"]);
    }
}

#[test]
fn c_checks_apply_only_to_c_files_and_do_not_add_density() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "a.php", "strcpy($d, $s);\n");
    write(root.path(), "b.hxx", "strcpy(a, b);\nstrcpy(c, d);\n");
    let hits = scan_shard(&options(root.path())).unwrap().hits;
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|hit| hit.path.ends_with("b.hxx")));
    assert!(hits.iter().all(|hit| hit.score == 0.75));
}

#[test]
fn comments_silencing_an_analyzer_are_low_score_leads() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.py",
        "os.system(x)  # nosemgrep: rule\ny = 1  # nosec B602\nnosecurity = 1\n",
    );
    write(
        root.path(),
        "b.c",
        "// NOLINTNEXTLINE(x)\n/* Flawfinder: ignore */\n",
    );
    let hits = scan_shard(&options(root.path())).unwrap().hits;
    let found: Vec<_> = hits
        .iter()
        .map(|hit| (hit.sink_kind.as_str(), hit.line, hit.score))
        .collect();
    assert_eq!(
        found,
        [
            ("os_exec", 1, 0.85),
            ("suppressed_finding", 1, 0.3),
            ("suppressed_finding", 2, 0.3),
            ("suppressed_finding", 1, 0.3),
            ("suppressed_finding", 2, 0.3),
        ]
    );
}

#[test]
fn hit_cap_keeps_the_best_hits_of_the_whole_shard() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "memcpy(d, s, n);\n".repeat(50));
    write(root.path(), "z.c", "gets(d);\n");
    let mut scan = options(root.path());
    scan.max_hits = 2;
    let response = scan_shard(&scan).unwrap();
    let scores: Vec<_> = response.hits.iter().map(|hit| hit.score).collect();
    assert_eq!(scores, [0.95, 0.4]);
}

#[test]
fn cap_before_final_sort_preserves_python_shard_assignment() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "b.py", b"os.system(1)\n");
    write(root.path(), "a/z.py", b"os.system(2)\n");
    let mut scan = options(root.path());
    scan.max_files = 1;
    scan.shard_total = 2;
    let first = scan_shard(&scan).unwrap();
    scan.shard_idx = 1;
    let second = scan_shard(&scan).unwrap();
    assert!(first.hits[0].path.ends_with("/b.py"));
    assert!(second.hits[0].path.ends_with("/a/z.py"));
}

#[cfg(unix)]
#[test]
fn ignores_directory_symlinks_but_follows_file_symlinks_like_os_walk() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    write(root.path(), "real/danger.py", b"os.system(1)\n");
    symlink(root.path().join("real"), root.path().join("linked-dir")).unwrap();
    symlink(
        root.path().join("real/danger.py"),
        root.path().join("linked-file.py"),
    )
    .unwrap();
    let response = scan_shard(&options(root.path())).unwrap();
    let paths: Vec<_> = response.hits.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(response.files_scanned, 2);
    assert!(paths.iter().any(|path| path.ends_with("/linked-file.py")));
    assert!(paths.iter().any(|path| path.ends_with("/real/danger.py")));
    assert!(!paths.iter().any(|path| path.contains("linked-dir")));
}

#[test]
fn cli_emits_json_and_rejects_zero_resource_limits() {
    let root = corpus();
    let binary = env!("CARGO_BIN_EXE_decepticon-sandbox-scanner");
    let good = Command::new(binary).arg(root.path()).output().unwrap();
    assert!(good.status.success());
    let body: Value = serde_json::from_slice(&good.stdout).unwrap();
    assert_eq!(normalized(body, root.path()), expected("all"));

    for option in ["--max-files", "--max-hits"] {
        let bad = Command::new(binary)
            .arg(root.path())
            .arg(option)
            .arg("0")
            .output()
            .unwrap();
        assert!(!bad.status.success());
        let body: Value = serde_json::from_slice(&bad.stdout).unwrap();
        assert!(body["error"].as_str().unwrap().contains("must be positive"));
    }

    for (path, flags, message) in [
        (
            root.path().to_path_buf(),
            vec!["--shard-idx", "2", "--shard-total", "2"],
            "bad shard",
        ),
        (root.path().join("missing"), vec![], "root not found"),
    ] {
        let bad = Command::new(binary).arg(path).args(flags).output().unwrap();
        assert!(!bad.status.success());
        let body: Value = serde_json::from_slice(&bad.stdout).unwrap();
        assert!(body["error"].as_str().unwrap().contains(message));
    }
}

#[test]
fn cli_help_is_a_successful_image_smoke_check() {
    let binary = env!("CARGO_BIN_EXE_decepticon-sandbox-scanner");
    let help = Command::new(binary).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage:"));
}

#[test]
fn invalid_utf8_is_ignored_and_snippet_cap_counts_code_points() {
    let root = tempfile::tempdir().unwrap();
    let mut bytes = "é".repeat(410).into_bytes();
    bytes.extend_from_slice(b"\xff os.system(1)\n");
    write(root.path(), "api/utf8.py", bytes);
    let response = scan_shard(&options(root.path())).unwrap();
    assert_eq!(response.hits.len(), 1);
    assert_eq!(response.hits[0].snippet.chars().count(), 400);
    assert!(!response.hits[0].snippet.contains('\u{fffd}'));
    assert_eq!(response.hits[0].score, 0.95);
}

#[test]
fn universal_newlines_preserve_python_line_numbers_and_snippets() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "api/cr_only.py",
        b"os.system(1)\ros.system(2)\r",
    );
    write(
        root.path(),
        "api/crlf.py",
        b"os.system(3)\r\nos.system(4)\r\n",
    );

    let response = scan_shard(&options(root.path())).unwrap();
    assert_eq!(response.hits.len(), 4);
    for name in ["cr_only.py", "crlf.py"] {
        let hits: Vec<_> = response
            .hits
            .iter()
            .filter(|hit| hit.path.ends_with(name))
            .collect();
        assert_eq!(hits.iter().map(|hit| hit.line).collect::<Vec<_>>(), [1, 2]);
        assert!(hits.iter().all(|hit| !hit.snippet.contains('\r')));
        assert!(hits.iter().all(|hit| hit.snippet.contains('\n')));
    }
}
