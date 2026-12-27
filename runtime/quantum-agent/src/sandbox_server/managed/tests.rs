use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

use base64::{Engine, engine::general_purpose::STANDARD};
use tempfile::TempDir;

use super::super::reaper::Reaper;
use super::*;

const SCOPE_TEXT: &[u8] = br#"{"machine_enforcement":{"in_scope":["example.com"]}}"#;

struct Setup {
    /// Ends the started programs before `folder` goes.
    _reaper: Reaper,
    folder: TempDir,
    root: PathBuf,
    state: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let state = folder.path().join("state");
        Self {
            _reaper: Reaper::new(folder.path(), &[]),
            folder,
            root,
            state,
        }
    }

    fn start(&self, message: &Value) -> Outcome<Value> {
        bootstrap(message, &self.root, &self.state, &program())
    }

    fn scope(&self) -> PathBuf {
        self.root.join("plan/roe.json")
    }

    fn write_scope(&self, content: &[u8], mode: u32) {
        std::fs::create_dir_all(self.root.join("plan")).unwrap();
        std::fs::write(self.scope(), content).unwrap();
        std::fs::set_permissions(self.scope(), std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Processes that were started in this workspace and still run.
    fn started(&self) -> Vec<u32> {
        let processes = std::fs::read_dir("/proc").unwrap();
        processes
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .filter(|pid| process_identity(*pid).is_some())
            .filter(|pid| {
                std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|cwd| cwd == self.root)
            })
            .collect()
    }
}

impl Setup {
    /// The stand-in's own helpers may take a moment to end.
    fn expect_programs(&self, count: usize) {
        let settled = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            self.started().len() == count
        });
        assert!(settled, "{:?}", self.started());
    }
}

/// Stands in for the daemon: notes its environment and waits.
fn program() -> Launch {
    let script = "env | sort; readlink /proc/self/fd/0; ps -o sid= -p $$ | tr -d ' '; echo $$; exec sleep 60";
    Launch {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
    }
}

fn message(content: &[u8]) -> Value {
    let digest = format!("{:x}", Sha256::digest(content));
    json!({"roe_b64": STANDARD.encode(content), "roe_sha256": digest})
}

fn mode(path: &Path) -> u32 {
    path.symlink_metadata().unwrap().mode() & 0o7777
}

#[test]
fn a_new_daemon_gets_fixed_settings_and_is_then_reused() {
    let setup = Setup::new();
    let first = setup.start(&message(SCOPE_TEXT)).unwrap();
    assert_eq!(first["reused"], false);
    assert_eq!(std::fs::read(setup.scope()).unwrap(), SCOPE_TEXT);
    assert_eq!(mode(&setup.scope()), 0o400);
    assert_eq!(mode(&setup.state), 0o700);
    for name in ["daemon.pid", "daemon.log", "startup.lock"] {
        assert_eq!(mode(&setup.state.join(name)), 0o600, "{name}");
    }
    std::thread::sleep(Duration::from_millis(500));
    let log = std::fs::read_to_string(setup.state.join("daemon.log")).unwrap();
    for line in [
        "SANDBOX_ROOT_DIR=/workspace",
        "SANDBOX_DAEMON_HOST=127.0.0.1",
        "SANDBOX_DAEMON_PORT=9999",
        "DECEPTICON_MANAGED_SESSION=1",
        "HOME=/workspace",
        "SHELL=/bin/bash",
        "/dev/null",
    ] {
        assert!(log.lines().any(|shown| shown == line), "{line}: {log}");
    }
    // The daemon leads a session of its own.
    let pid = first["pid"].to_string();
    assert_eq!(log.lines().filter(|line| *line == pid).count(), 2, "{log}");
    let mut again = first.clone();
    again["reused"] = json!(true);
    assert_eq!(setup.start(&message(SCOPE_TEXT)).unwrap(), again);
    setup.expect_programs(1);
    let kept = std::fs::read_to_string(setup.state.join("daemon.log")).unwrap();
    assert_eq!(kept, log);
}

#[test]
fn concurrent_starts_share_one_daemon() {
    let setup = Setup::new();
    let replies: Vec<_> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| setup.start(&message(SCOPE_TEXT)).unwrap()))
            .collect();
        starts
            .into_iter()
            .map(|start| start.join().unwrap())
            .collect()
    });
    let new = replies.iter().filter(|reply| reply["reused"] == false);
    assert_eq!(new.count(), 1);
    assert!(
        replies
            .iter()
            .all(|reply| reply["pid"] == replies[0]["pid"])
    );
    setup.expect_programs(1);
}

#[test]
fn an_invalid_scope_starts_and_writes_nothing() {
    let setup = Setup::new();
    let valid = message(SCOPE_TEXT);
    let changed = |name: &str, value: Value| {
        let mut message = valid.clone();
        message[name] = value;
        message
    };
    let spaced = format!(" {}", valid["roe_b64"].as_str().unwrap());
    for message in [
        changed("roe_sha256", json!("0".repeat(64))),
        changed("root", json!("/another-workspace")),
        changed("roe_b64", json!(spaced)),
        changed("roe_b64", Value::Null),
        message(b"not-json"),
        message(b"[]"),
        json!({}),
        json!([]),
    ] {
        assert!(setup.start(&message).is_err(), "{message}");
    }
    assert!(!setup.root.join("plan").exists());
    assert!(!setup.state.exists());
    assert!(setup.started().is_empty());
}

#[test]
fn an_oversized_message_is_refused() {
    let error = start_managed(std::io::repeat(b' ')).unwrap_err();
    assert_eq!(error, "Scope startup message too large");
}

#[test]
fn links_in_the_workspace_and_state_are_not_followed() {
    let setup = Setup::new();
    let outside = setup.folder.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("roe.json"), "preserve").unwrap();
    symlink(&outside, setup.root.join("plan")).unwrap();
    assert!(setup.start(&message(SCOPE_TEXT)).is_err());
    assert_eq!(
        std::fs::read(outside.join("roe.json")).unwrap(),
        b"preserve"
    );
    for name in ["startup.lock", "daemon.log", "daemon.pid"] {
        let setup = Setup::new();
        std::fs::create_dir(&setup.state).unwrap();
        let target = setup.folder.path().join("unrelated");
        std::fs::write(&target, "preserve").unwrap();
        symlink(&target, setup.state.join(name)).unwrap();
        assert!(setup.start(&message(SCOPE_TEXT)).is_err(), "{name}");
        assert_eq!(std::fs::read(&target).unwrap(), b"preserve");
        assert!(setup.started().is_empty());
    }
    assert!(setup.started().is_empty());
}

#[test]
fn an_unprotected_scope_is_replaced_and_sealed() {
    for (content, mode_before) in [
        (br#"{"old":"context"}"#.as_slice(), 0o444),
        (SCOPE_TEXT, 0o644),
        (SCOPE_TEXT, 0o200),
    ] {
        let setup = Setup::new();
        setup.write_scope(content, mode_before);
        let before = setup.scope().metadata().unwrap().ino();
        restore_scope(&setup.root, SCOPE_TEXT).unwrap();
        assert_eq!(std::fs::read(setup.scope()).unwrap(), SCOPE_TEXT);
        assert_eq!(mode(&setup.scope()), 0o400);
        assert_ne!(setup.scope().metadata().unwrap().ino(), before);
        let left = std::fs::read_dir(setup.root.join("plan")).unwrap().count();
        assert_eq!(left, 1);
    }
}

#[test]
fn a_scope_that_root_published_is_kept_unless_it_has_another_name() {
    let setup = Setup::new();
    setup.write_scope(SCOPE_TEXT, 0o444);
    let before = setup.scope().metadata().unwrap();
    if before.uid() != 0 {
        eprintln!("skipped: only root can publish a scope");
        return;
    }
    restore_scope(&setup.root, SCOPE_TEXT).unwrap();
    let after = setup.scope().metadata().unwrap();
    assert_eq!(
        (after.ino(), after.ctime_nsec()),
        (before.ino(), before.ctime_nsec())
    );
    std::fs::hard_link(setup.scope(), setup.folder.path().join("other")).unwrap();
    restore_scope(&setup.root, SCOPE_TEXT).unwrap();
    assert_ne!(setup.scope().metadata().unwrap().ino(), before.ino());
}

#[test]
fn an_unrelated_process_is_not_adopted() {
    let own = std::process::id();
    let start = process_identity(own).unwrap();
    for recorded in [
        json!({"pid": own, "start": "old"}),
        json!({"pid": 1, "start": process_identity(1)}),
        json!({"pid": -1, "start": start}),
        json!({"pid": u32::MAX, "start": null}),
        json!({"pid": own.to_string(), "start": start}),
    ] {
        let setup = Setup::new();
        std::fs::create_dir(&setup.state).unwrap();
        std::fs::write(setup.state.join("daemon.pid"), recorded.to_string()).unwrap();
        let reply = setup.start(&message(SCOPE_TEXT)).unwrap();
        assert_eq!(reply["reused"], false, "{recorded}");
        assert_ne!(reply["pid"], own);
    }
}

#[test]
fn a_daemon_that_cannot_be_recorded_is_stopped() {
    let setup = Setup::new();
    // A file cannot replace a directory.
    std::fs::create_dir_all(setup.state.join("daemon.pid")).unwrap();
    let state = open(&setup.state, FOLDER, Mode::empty()).unwrap();
    assert!(start_daemon(&setup.root, state.as_fd(), &program()).is_err());
    setup.expect_programs(0);
}

#[test]
fn a_finished_process_has_no_identity() {
    let mut child = Command::new("true").spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(process_identity(child.id()), None);
    child.wait().unwrap();
    assert_eq!(process_identity(i32::MAX as u32), None);
}

#[test]
fn a_managed_daemon_listens_on_loopback_only() {
    let config = managed_config().unwrap();
    assert_eq!((config.host.as_str(), config.port), ("127.0.0.1", 9999));
    assert_eq!(config.workspace, "/workspace");
    assert!(config.managed);
}
