//! HTTP replies, authentication, path containment and limits.

use std::os::unix::fs::{MetadataExt, symlink};

use base64::{Engine, engine::general_purpose::STANDARD};

use super::super::files::{realpath, within};
use super::super::workspace::manager_key;
use super::*;

/// The files that the recorded requests are about.
fn prepare(daemon: &Daemon) {
    let (workspace, outside) = (daemon.workspace(), daemon.outside());
    std::fs::create_dir(workspace.join("dir")).unwrap();
    std::fs::create_dir(outside.join("outdir")).unwrap();
    std::fs::write(outside.join("secret"), "outside secret").unwrap();
    std::fs::write(outside.join("secret2"), "outside secret 2").unwrap();
    for (target, link) in [
        (outside.join("secret"), "link"),
        (outside.join("outdir"), "dirlink"),
        (workspace.join("dir"), "inlink"),
        ("loop".into(), "loop"),
        (outside.join("none"), "dangling"),
    ] {
        symlink(target, workspace.join(link)).unwrap();
    }
    std::fs::hard_link(outside.join("secret2"), workspace.join("hard")).unwrap();
    std::fs::write(workspace.join("ten"), "0123456789").unwrap();
    std::fs::write(workspace.join("empty"), "").unwrap();
    let fifo = std::process::Command::new("mkfifo")
        .arg(workspace.join("fifo"))
        .status();
    assert!(fifo.unwrap().success());
}

/// Fills the recording's placeholders with this daemon's paths.
pub(super) fn filled(daemon: &Daemon, text: &str) -> String {
    let root = daemon.root();
    let root = root.to_str().unwrap();
    let workspace = format!("{root}/{NAME}");
    let slug = |path: &str| {
        let key = manager_key(root, "", path);
        key.trim_end_matches(':').to_owned()
    };
    text.replace("/workspace/.sessions", &format!("{root}/.sessions"))
        .replace("{subslug}", &slug(&format!("{workspace}/sub")))
        .replace("{slug}", &slug(&workspace))
        .replace("{out}", daemon.outside().to_str().unwrap())
        .replace("{ws}", &workspace)
}

/// Hides what differs on every run.
pub(super) fn masked(text: &str) -> String {
    let mask = |text: &str, pattern: &str, by: &str| {
        let pattern = Regex::new(pattern).unwrap();
        pattern.replace_all(text, by).into_owned()
    };
    let text = mask(text, "ENV_SYNC_[0-9a-f]{32}", "ENV_SYNC_{gen}");
    let text = mask(&text, "generation=[0-9a-f]{32}", "generation={gen}");
    let text = mask(&text, r"/[^\s]*/tmux-\d+/", "{tmux}/");
    // Hosts with Ubuntu's `command_not_found_handle` leave out the shell's name.
    let text = mask(&text, r"-bash: (\S+: command not found)", "$1");
    // A shell that is slow to start draws one more, empty prompt first, both in
    // Python and here.
    let text = mask(
        &text,
        r"\[DCPTN:0:[^\]\\]+\] ?\\n(\[DCPTN:0:[^\]\\]+\] export )",
        "$1",
    );
    let text = mask(&text, r#""initial_markers": ?3"#, r#""initial_markers":2"#);
    mask(
        &text,
        r#""(started_at|completed_at)": ?[0-9.]+"#,
        r#""$1":0.0"#,
    )
}

pub(super) async fn replay(daemon: &Daemon, step: &Value) {
    if let Some(seconds) = step["sleep"].as_f64() {
        tokio::time::sleep(std::time::Duration::from_secs_f64(seconds)).await;
        return;
    }
    let mut request = Request::builder()
        .method(step["method"].as_str().unwrap())
        .uri(step["path"].as_str().unwrap());
    if let Some(auth) = step["auth"].as_str() {
        request = request.header("authorization", auth);
    }
    let body = match (step.get("body"), step["raw"].as_str()) {
        (Some(body), _) => filled(daemon, &body.to_string()),
        (None, raw) => raw.unwrap_or_default().to_owned(),
    };
    if let Some(kind) = step["ctype"].as_str() {
        request = request.header("content-type", kind);
    }
    let request = request.body(Body::from(body)).unwrap();
    if step["spawn"] == true {
        let router = router(daemon.app.clone());
        tokio::spawn(async move { router.oneshot(request).await });
        return;
    }
    let (status, kind, body) = daemon.send(request).await;
    assert_eq!(json!(status), step["status"], "{step} gave {body}");
    assert_eq!(json!(kind), step["type"], "{step}");
    let expected = masked(&filled(daemon, step["reply"].as_str().unwrap()));
    let body = masked(&body);
    if kind == "application/json" {
        let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        assert_eq!(parse(&body), parse(&expected), "{step}");
    } else {
        assert_eq!(body, expected, "{step}");
    }
}

/// The steps before the first tmux command, or those from it on.
fn recorded_steps(sessions: bool) -> Vec<Value> {
    let mut steps = fixture()["http"].as_array().unwrap().clone();
    let first = steps
        .iter()
        .position(|step| step["path"] == "/execute_tmux" && step["status"] == 200);
    let later = steps.split_off(first.unwrap());
    if sessions { later } else { steps }
}

#[tokio::test]
async fn replies_match_recorded_python_replies() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    prepare(&daemon);
    for step in recorded_steps(false) {
        replay(&daemon, &step).await;
    }
}

#[tokio::test]
async fn sessions_match_recorded_python_sessions() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    limited(async {
        for step in recorded_steps(true) {
            replay(&daemon, &step).await;
        }
    })
    .await;
}

fn unauthenticated(path: &str, auth: Option<&[u8]>, body: &str) -> Request<Body> {
    let mut request = Request::post(path).header("content-type", "application/json");
    if let Some(auth) = auth {
        request = request.header("authorization", auth);
    }
    request.body(Body::from(body.to_owned())).unwrap()
}

#[tokio::test]
async fn an_unauthenticated_request_is_refused_before_its_body_is_read() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let canary = daemon.workspace().join("canary");
    let command = json!({"command": format!("touch {}", canary.display())}).to_string();
    for auth in [
        None,
        Some(b"Bearer \xff\xfe".as_slice()),
        Some(b"Bearer other"),
    ] {
        for body in [command.as_str(), "{", ""] {
            let request = unauthenticated("/execute", auth, body);
            assert_eq!(daemon.send(request).await.0, 401);
        }
    }
    assert!(!canary.exists());
}

#[tokio::test]
async fn a_token_outside_ascii_locks_the_daemon() {
    let daemon = Daemon::new(Some("tökén"), Timing::default());
    let request = unauthenticated("/execute", Some("Bearer tökén".as_bytes()), "{}");
    assert_eq!(daemon.send(request).await.0, 401);
}

#[tokio::test]
async fn without_a_token_the_daemon_answers_anyone() {
    let daemon = Daemon::new(None, Timing::default());
    let request = unauthenticated("/execute", None, r#"{"command": "echo hi"}"#);
    assert_eq!(daemon.send(request).await.0, 200);
}

#[tokio::test]
async fn stdin_is_limited_after_decoding() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let count = |length: usize| json!({"command": "wc -c", "stdin_b64": STANDARD.encode("a".repeat(length))});
    let (status, reply) = daemon.post("/execute", &count(256 * 1024)).await;
    assert_eq!((status, &reply["output"]), (200, &json!("262144\n")));
    let (status, reply) = daemon.post("/execute", &count(256 * 1024 + 1)).await;
    assert_eq!(status, 413);
    assert_eq!(reply, json!({"detail": "stdin_b64 is too large"}));
}

#[tokio::test]
async fn a_timed_out_command_is_killed() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let pid = daemon.workspace().join("pid");
    let command = format!("echo $$ > {}; exec sleep 60", pid.display());
    let (_, reply) = daemon
        .post("/execute", &json!({"command": command, "timeout": 1}))
        .await;
    let expected = json!({
        "output": "Command timed out after 1s", "exit_code": 124, "truncated": false,
    });
    assert_eq!(reply, expected);
    assert!(!is_running(&read(&pid)));
}

#[tokio::test]
async fn a_disconnected_caller_does_not_cancel_its_command() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let done = daemon.workspace().join("done");
    let command = json!({"command": format!("sleep 0.5; echo yes > {}", done.display())});
    let request = daemon.post("/execute", &command);
    let wait = std::time::Duration::from_millis(200);
    assert!(tokio::time::timeout(wait, request).await.is_err());
    assert!(eventually(|| read(&done) == "yes\n").await);
}

/// Exchanges a directory and a link to the outside while files are transferred.
#[tokio::test(flavor = "multi_thread")]
async fn a_swapped_directory_never_leads_outside() {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use std::sync::atomic::{AtomicBool, Ordering};
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let (workspace, outside) = (daemon.workspace(), daemon.outside());
    let (spot, link) = (workspace.join("spot"), workspace.join("link"));
    std::fs::create_dir(&spot).unwrap();
    std::fs::write(spot.join("file"), "inside").unwrap();
    std::fs::write(outside.join("file"), "outside").unwrap();
    symlink(&outside, &link).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let path = spot.join("file");
    let swapper = std::thread::spawn({
        let stop = stop.clone();
        move || {
            while !stop.load(Ordering::Relaxed) {
                renameat_with(CWD, &spot, CWD, &link, RenameFlags::EXCHANGE).unwrap();
            }
        }
    });
    let path = path.to_str().unwrap();
    let mut transferred = 0;
    for _ in 0..5000 {
        if let Ok(content) = daemon.app.kernel.download(path, None) {
            assert_ne!(content, b"outside");
            transferred += 1;
        }
        transferred += usize::from(daemon.app.kernel.upload(path, b"inside").is_ok());
    }
    stop.store(true, Ordering::Relaxed);
    swapper.join().unwrap();
    assert_eq!(read(&outside.join("file")), "outside");
    assert!(transferred > 0);
}

#[tokio::test]
async fn an_uploaded_file_is_private() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let path = daemon.workspace().join("new");
    daemon
        .app
        .kernel
        .upload(path.to_str().unwrap(), b"x")
        .unwrap();
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
}

#[test]
fn a_sibling_with_the_same_prefix_is_outside() {
    assert!(within(b"/workspace", b"/workspace"));
    assert!(within(b"/workspace/a", b"/workspace"));
    assert!(!within(b"/workspace2/a", b"/workspace"));
    assert_eq!(realpath(b"/../a/./b/../c"), Some(b"/a/c".to_vec()));
    assert_eq!(realpath(b"/a\0"), None);
}

#[test]
fn a_session_name_cannot_carry_a_path_or_a_command() {
    let name = tmux_name("/workspace", "../$(id);x y", "/workspace");
    assert_eq!(name, "..-id-x-y");
}

/// Commands and tmux servers must not hold files of the daemon's own parent,
/// such as a lock.
#[tokio::test]
async fn children_get_no_other_open_files() {
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let (reader, writer) = std::io::pipe().unwrap();
    // Without the flag, as a file would be that the daemon was started with.
    rustix::io::fcntl_setfd(&writer, rustix::io::FdFlags::empty()).unwrap();
    let list = "for f in /proc/$$/fd/*; do [ -e \"$f\" ] && echo \"${f##*/}\"; done; true";
    let request = json!({"command": list});
    assert_eq!(daemon.output("/execute", &request).await, "0\n1\n2\n");
    if has_tmux() {
        let running = daemon
            .app
            .kernel
            .start_background(target("one"), "sleep 60");
        limited(async { running.await.unwrap() }).await;
        drop(writer);
        // The pipe ends only if the tmux server has no copy of its other end.
        let end = tokio::task::spawn_blocking(move || std::io::read_to_string(reader));
        limited(async { assert_eq!(end.await.unwrap().unwrap(), "") }).await;
    }
}

/// A failed test unwinds, so its servers and programs must end there.
#[tokio::test]
async fn a_failed_test_leaves_nothing_behind() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let pid = sessions::long_program(&daemon, "left").await;
    drop(daemon);
    assert!(eventually(|| !is_running(&pid)).await);
}
