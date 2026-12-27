//! Repeats recorded runs of the Go launcher: the same files, programs and
//! servers must lead to the same output, calls, requests and changed files.
#![cfg(unix)]

mod support;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

/// `$ROOT` stands for the directory of the run, `$PORT` for the server, `$PID`
/// for the launcher. The names in `VARYING` stand for what differs by itself.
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
    /// What to answer once each text has appeared, instead of `stdin`.
    #[serde(default)]
    answers: Vec<(String, String)>,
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
        } else if name.contains("/run/opscontrol") && name.contains(".pid") {
            format!("{mode:o} ?")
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

/// Answers the questions of the launcher and returns what it wrote. An answer
/// must wait for its question, because each question discards earlier input.
fn talk(child: &mut Child, setup: &Setup, hide: &dyn Fn(&str) -> String) -> (String, String) {
    let mut stdin = child.stdin.take();
    if setup.answers.is_empty() {
        // A launcher that asks nothing closes the pipe early.
        let _ = stdin.take().unwrap().write_all(setup.stdin.as_bytes());
    }
    let errors = support::read(child.stderr.take().unwrap());
    let mut stdout = child.stdout.take().unwrap().take(support::OUTPUT_LIMIT);
    let (sender, chunks) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 65536];
        while let Ok(count @ 1..) = stdout.read(&mut buffer) {
            sender.send(buffer[..count].to_vec()).unwrap();
        }
    });
    let mut answers = setup.answers.iter();
    let mut next = answers.next();
    let (mut output, mut seen) = (Vec::new(), 0);
    loop {
        match chunks.recv_timeout(Duration::from_secs(60)) {
            Ok(chunk) => output.extend(chunk),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => child.kill().unwrap(),
        }
        while let Some((question, answer)) = next {
            // An answer keeps the output from growing, so nothing is skipped.
            if !hide(&String::from_utf8_lossy(&output[seen..])).contains(question.as_str()) {
                break;
            }
            seen = output.len();
            stdin
                .as_mut()
                .unwrap()
                .write_all(answer.as_bytes())
                .unwrap();
            next = answers.next();
        }
        if next.is_none() {
            stdin = None;
        }
    }
    assert_eq!(next, None, "{}: never asked", setup.name);
    let errors = errors.join().unwrap();
    (
        String::from_utf8(output).unwrap(),
        String::from_utf8(errors).unwrap(),
    )
}

/// A start leaves its infrastructure daemon running.
fn stop_daemon(root: &Path) {
    let Ok(files) = std::fs::read_dir(root.join("home/.decepticon/run")) else {
        return;
    };
    let files = files.map(|file| file.unwrap().path());
    for file in files.filter(|file| file.extension().is_some_and(|name| name == "pid")) {
        let pid = std::fs::read_to_string(file).unwrap();
        let pid = pid.trim();
        let command = Command::new("ps").args(["-o", "args=", "-p", pid]).output();
        let command = String::from_utf8(command.unwrap().stdout).unwrap();
        if command.starts_with(root.to_str().unwrap()) {
            let killed = Command::new("kill").args(["-9", pid]).status().unwrap();
            assert!(killed.success());
        }
    }
}

/// What no two runs share.
static VARYING: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    let masks = [
        (r"(OS       ).*", "${1}$$OS"),
        (r"\b20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ", "$$TIME"),
        (r"\b(?:[0-9a-f]{64}|[0-9a-f]{48})\b", "$$SECRET"),
        (r"(\.desktop-compose-)\d+", "${1}$$N"),
    ];
    masks.map(|(pattern, name)| (Regex::new(pattern).unwrap(), name))
});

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
    // Not within a longer number or key, which may hold the same digits.
    let port_shown = Regex::new(&format!(r"\b{}\b", regex::escape(&port))).unwrap();
    let hide = |text: &str| {
        let text = text.replace(name, "$ROOT");
        let text = port_shown.replace_all(&text, "$$PORT").into_owned();
        let text = VARYING.iter().fold(text, |text, (pattern, name)| {
            pattern.replace_all(&text, *name).into_owned()
        });
        text.replace(&moved, "decepticon-remove-$PID")
    };
    let (stdout, stderr) = talk(&mut child, &setup, &hide);
    let status = child.wait().unwrap();
    stop_daemon(root);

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
        code: status.code().unwrap(),
        stdout: hide(&stdout),
        stderr: hide(&stderr),
        changes,
        requests,
    }
}

/// The launcher runs LiteLLM as its own user, or as 10001 when that is root, as
/// it was for the recordings.
fn litellm_user() -> String {
    let (user, group) = (rustix::process::geteuid(), rustix::process::getegid());
    if user.is_root() {
        return "LITELLM_USER=10001:10001".to_string();
    }
    format!("LITELLM_USER={}:{}", user.as_raw(), group.as_raw())
}

#[test]
fn every_scenario_has_the_same_result() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/scenarios");
    let mut failed = Vec::new();
    for file in std::fs::read_dir(golden).unwrap() {
        let path = file.unwrap().path();
        let scenarios = std::fs::read_to_string(&path).unwrap();
        let scenarios = scenarios.replace("LITELLM_USER=10001:10001", &litellm_user());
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
