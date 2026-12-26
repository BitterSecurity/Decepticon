//! Repeats recorded runs of the Go launcher: the same files, programs and
//! servers must lead to the same output, calls, requests and changed files.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde::Deserialize;

/// `$ROOT` stands for the directory of the run, `$PORT` for the server and
/// `$PID` for the launcher.
#[derive(Deserialize)]
struct Setup {
    name: String,
    args: Vec<String>,
    #[serde(default)]
    dirs: Vec<String>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    bin: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    stdin: String,
    #[serde(default)]
    http: Vec<(String, u16, String)>,
    launcher: Option<String>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
    /// The mode and content of new and changed files, `None` for deleted ones.
    changes: Files<Option<String>>,
    requests: Vec<String>,
}

type Files<T> = BTreeMap<String, T>;

#[derive(Deserialize)]
struct Scenario {
    setup: Setup,
    result: Outcome,
}

type Requests = Arc<Mutex<Vec<String>>>;

fn answer(stream: TcpStream, replies: &[(String, u16, String)], requests: &Requests) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim().to_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    reader.read_exact(&mut vec![0; length]).unwrap();
    let Some(request) = line.trim().strip_suffix(" HTTP/1.1") else {
        return;
    };
    requests.lock().unwrap().push(request.to_string());
    let reply = replies.iter().find(|(wanted, _, _)| wanted == request);
    let (status, body) = reply.map_or((404, ""), |(_, status, body)| (*status, body));
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status} \r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn serve(replies: Vec<(String, u16, String)>) -> (String, Requests) {
    let requests = Requests::default();
    if replies.is_empty() {
        return ("$PORT".to_string(), requests);
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            answer(stream.unwrap(), &replies, &seen);
        }
    });
    (port, requests)
}

fn list(root: &Path, dir: &Path, launcher: &str, files: &mut Files<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let metadata = path.symlink_metadata().unwrap();
        let mode = metadata.permissions().mode() & 0o777;
        if name == "bin" {
            continue;
        }
        let state = if metadata.is_symlink() {
            format!("-> {}", path.read_link().unwrap().display())
        } else if metadata.is_dir() {
            list(root, &path, launcher, files);
            format!("{mode:o} dir")
        } else if name == launcher {
            "launcher".to_string()
        } else {
            let content = std::fs::read(&path).unwrap_or_else(|_| b"?".to_vec());
            format!("{mode:o} {}", String::from_utf8_lossy(&content))
        };
        files.insert(name, state);
    }
}

fn prepare(setup: &Setup, root: &Path, launcher: &str, fill: impl Fn(&str) -> String) {
    let dirs = ["home/.decepticon", "bin", "tmp"].map(String::from);
    for dir in dirs.iter().chain(&setup.dirs) {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let write = |path: &Path, content: &str, mode| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, fill(content)).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for (path, content) in &setup.files {
        write(&root.join(path), content, 0o600);
    }
    for (name, script) in &setup.bin {
        write(&root.join("bin").join(name), script, 0o755);
    }
    let launcher = root.join(launcher);
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_decepticon"), launcher).unwrap();
}

fn run(setup: Setup) -> Outcome {
    // Short, because the path of a socket has a limit.
    let dir = tempfile::Builder::new()
        .prefix("sc")
        .tempdir_in("/tmp")
        .unwrap();
    let root = dir.path();
    let name = root.to_str().unwrap();
    let (port, requests) = serve(setup.http.clone());
    let fill = |text: &str| text.replace("$ROOT", name).replace("$PORT", &port);
    let default = "home/.local/bin/decepticon".to_string();
    let launcher = setup.launcher.clone().unwrap_or(default);
    prepare(&setup, root, &launcher, fill);
    let mut before = Files::new();
    list(root, root, &launcher, &mut before);

    let mut child = Command::new(root.join(&launcher))
        .args(setup.args.iter().map(|arg| fill(arg)))
        .current_dir(root)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("PATH", root.join("bin"))
        .env("TERM", "dumb")
        .envs(setup.env.iter().map(|(key, value)| (key, fill(value))))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let moved = format!("decepticon-remove-{}", child.id());
    let hide = |text: &str| {
        let text = text.replace(name, "$ROOT").replace(&port, "$PORT");
        text.replace(&moved, "decepticon-remove-$PID")
    };
    // A launcher that asks nothing closes the pipe early.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(setup.stdin.as_bytes());
    let output = child.wait_with_output().unwrap();

    let mut after = Files::new();
    list(root, root, &launcher, &mut after);
    let mut changes = Files::new();
    for (path, state) in &after {
        if before.get(path) != Some(state) {
            changes.insert(hide(path), Some(hide(state)));
        }
    }
    for path in before.keys().filter(|path| !after.contains_key(*path)) {
        changes.insert(hide(path), None);
    }
    let requests = requests.lock().unwrap().clone();
    Outcome {
        code: output.status.code().unwrap(),
        stdout: hide(&String::from_utf8(output.stdout).unwrap()),
        stderr: hide(&String::from_utf8(output.stderr).unwrap()),
        changes,
        requests,
    }
}

#[test]
fn every_scenario_has_the_same_result() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/scenarios");
    let mut failed = Vec::new();
    for file in std::fs::read_dir(golden).unwrap() {
        let path = file.unwrap().path();
        let scenarios = std::fs::read_to_string(&path).unwrap();
        let scenarios: Vec<Scenario> = serde_json::from_str(&scenarios).unwrap();
        assert!(!scenarios.is_empty(), "{}", path.display());
        for Scenario { setup, result } in scenarios {
            let name = setup.name.clone();
            let got = run(setup);
            if got != result {
                println!("{name}\nGo:   {result:#?}\nRust: {got:#?}");
                failed.push(name);
            }
        }
    }
    assert!(failed.is_empty(), "different: {failed:#?}");
}
