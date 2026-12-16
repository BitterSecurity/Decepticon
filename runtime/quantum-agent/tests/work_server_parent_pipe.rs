use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const SECRET: [u8; 32] = [0x37; 32];
const FRAME: &[u8; 8] = b"DCPTW1!\n";

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(home: &Path) -> Server {
    Server(
        Command::new(env!("CARGO_BIN_EXE_work_server"))
            .arg("--home")
            .arg(home)
            .args(["--port", "0", "--watch-parent-stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start work server"),
    )
}

fn frame(server: &mut Server, marker: &[u8]) {
    server.0.stdin.as_mut().unwrap().write_all(&SECRET).unwrap();
    server.0.stdin.as_mut().unwrap().write_all(marker).unwrap();
}

fn port(server: &mut Server) -> u16 {
    let stdout = server.0.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = send.send(result);
    });
    let line = match receive.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) => line,
        other => panic!("work server did not announce a port: {other:?}"),
    };
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    let port = value["port"].as_u64().unwrap();
    u16::try_from(port).unwrap()
}

fn exit(server: &mut Server) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "work server did not exit after pipe closure"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn parent_pipe_close_releases_server_lease_for_restart() {
    let home = tempfile::tempdir().unwrap();
    let mut first = spawn(home.path());
    frame(&mut first, FRAME);
    assert_ne!(port(&mut first), 0);
    assert!(first.0.try_wait().unwrap().is_none());
    drop(first.0.stdin.take());
    assert!(exit(&mut first).success());

    let mut restarted = spawn(home.path());
    frame(&mut restarted, FRAME);
    assert_ne!(port(&mut restarted), 0);
    drop(restarted.0.stdin.take());
    assert!(exit(&mut restarted).success());
}

#[test]
fn incomplete_or_wrong_parent_frame_fails_before_store_open() {
    for marker in [&FRAME[..4], b"BADFRAME".as_slice()] {
        let home = tempfile::tempdir().unwrap();
        let mut server = spawn(home.path());
        frame(&mut server, marker);
        drop(server.0.stdin.take());
        assert!(!exit(&mut server).success());
        let mut stdout = String::new();
        server
            .0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        assert!(stdout.is_empty(), "invalid frame announced a port");
        assert!(
            !home.path().join("state").exists(),
            "invalid frame opened the work store"
        );
    }
}

#[test]
#[ignore = "launched by forced_pipe_owner_exit_releases_server_lease"]
fn hold_parent_pipe_until_killed() {
    if std::env::var_os("DECEPTICON_TEST_PIPE_HOLDER").is_none() {
        return;
    }
    println!("PIPE_HOLDER_READY");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
fn forced_pipe_owner_exit_releases_server_lease() {
    let home = tempfile::tempdir().unwrap();
    let mut first = spawn(home.path());
    frame(&mut first, FRAME);
    let parent_pipe = first.0.stdin.take().unwrap();
    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "hold_parent_pipe_until_killed",
            "--ignored",
            "--nocapture",
        ])
        .env("DECEPTICON_TEST_PIPE_HOLDER", "1")
        .stdin(Stdio::from(parent_pipe))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = holder.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let ready = BufReader::new(stdout)
            .lines()
            .take(10)
            .any(|line| line.is_ok_and(|value| value.contains("PIPE_HOLDER_READY")));
        let _ = send.send(ready);
    });
    let ready = receive
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or(false);
    if !ready {
        let _ = holder.kill();
        let _ = holder.wait();
        panic!("pipe holder did not start");
    }
    assert_ne!(port(&mut first), 0);
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(exit(&mut first).success());

    let mut restarted = spawn(home.path());
    frame(&mut restarted, FRAME);
    assert_ne!(port(&mut restarted), 0);
    drop(restarted.0.stdin.take());
    assert!(exit(&mut restarted).success());
}
