//! Limits and cleanup of tmux sessions.

use std::process::Command;

use super::super::process::close_other_files;
use super::*;

/// The values that the `tuned` recording was made with.
const QUICK: Timing = Timing {
    poll: 0.1,
    stall: 1.0,
    hung: 3.0,
    auto_background: 1.5,
    size_limit: 2000,
};

fn tmux(name: &str, args: &[&str]) -> bool {
    let mut command = Command::new("tmux");
    close_other_files(&mut command);
    let output = command.args(["-L", name]).args(args).output();
    output.unwrap().status.success()
}

#[tokio::test]
async fn limits_match_recorded_python_replies() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), QUICK);
    let fixture = fixture();
    limited(async {
        for step in fixture["tuned"].as_array().unwrap() {
            wire::replay(&daemon, step).await;
        }
    })
    .await;
}

/// Starts a long program in `session` and returns its PID.
pub(super) async fn long_program(daemon: &Daemon, session: &str) -> String {
    let file = daemon.workspace().join(format!("{session}.pid"));
    let command = format!("sh -c 'echo $$ > {}; exec sleep 300'", file.display());
    daemon
        .app
        .kernel
        .start_background(target(session), &command)
        .await
        .unwrap();
    assert!(eventually(|| read(&file).ends_with('\n')).await);
    let pid = read(&file);
    assert!(is_running(&pid));
    pid
}

#[tokio::test]
async fn killing_a_session_ends_its_programs_and_its_job() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let pid = long_program(&daemon, "one").await;
    let kernel = &daemon.app.kernel;
    assert!(kernel.has_running_job(target("one")));
    kernel.kill_session(target("one")).await.unwrap();
    assert!(!kernel.has_running_job(target("one")));
    assert!(eventually(|| !is_running(&pid)).await);
}

#[tokio::test]
async fn shutdown_ends_every_server_and_program() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let pids = [
        long_program(&daemon, "one").await,
        long_program(&daemon, "two").await,
    ];
    assert_eq!(daemon.app.kernel.kill_all_sessions().await, 2);
    assert!(eventually(|| pids.iter().all(|pid| !is_running(pid))).await);
    let (root, workspace) = (daemon.root(), daemon.workspace());
    let name = tmux_name(root.to_str().unwrap(), "one", workspace.to_str().unwrap());
    assert!(!tmux(&name, &["has-session"]));
}

#[tokio::test]
async fn only_own_orphans_are_reaped() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    long_program(&daemon, "live").await;
    let (root, workspace) = (daemon.root(), daemon.workspace());
    let live = tmux_name(root.to_str().unwrap(), "live", workspace.to_str().unwrap());
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let (orphan, foreign) = (format!("dcptn_{unique}"), format!("other_{unique}"));
    let _reaper = Reaper::new(&daemon.root(), &[orphan.clone(), foreign.clone()]);
    let sockets = daemon.folder.path().join("sockets");
    std::fs::create_dir(&sockets).unwrap();
    for name in [&orphan, &foreign, &live] {
        std::fs::write(sockets.join(name), "").unwrap();
    }
    for name in [&orphan, &foreign] {
        assert!(tmux(name, &["new-session", "-d", "sleep 300"]));
    }
    let kernel = &daemon.app.kernel;
    assert_eq!(kernel.reap_orphans(&sockets).await, 1);
    assert!(!tmux(&orphan, &["has-session"]));
    assert!(tmux(&foreign, &["has-session"]));
    assert!(tmux(&live, &["has-session"]));
    assert_eq!(kernel.reap_orphans(&sockets.join("none")).await, 0);
}

/// A program's own text cannot pass for the shell's record of its end.
#[tokio::test]
async fn printed_completion_text_is_not_a_completion() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), QUICK);
    let command = "echo '[DCPTN:0:/x]'; sleep 60";
    let request = json!({"command": command, "timeout": 1});
    let output = daemon.output("/execute_tmux", &request).await;
    assert!(output.starts_with("[TIMEOUT] Command exceeded 1s limit."));
}
