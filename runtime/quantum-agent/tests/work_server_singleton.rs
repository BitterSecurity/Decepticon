use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use decepticon_quantum_runtime::work_store::WorkStore;

const SECRET: [u8; 32] = [0x57; 32];

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(home: &Path) -> Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_work_server"))
        .arg("--home")
        .arg(home)
        .args(["--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn work server");
    child
        .stdin
        .take()
        .expect("bootstrap stdin")
        .write_all(&SECRET)
        .expect("bootstrap secret");
    child
}

fn read_port(child: &mut Child) -> u16 {
    let stdout = child.stdout.take().expect("server stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
    });
    let line = match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) => line,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("server did not announce a port: {other:?}");
        }
    };
    assert!(line.len() <= 32);
    let port = serde_json::from_str::<serde_json::Value>(&line).expect("JSON startup line")["port"]
        .as_u64()
        .expect("port number");
    u16::try_from(port).expect("u16 port")
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("child status") {
            return status;
        }
        assert!(Instant::now() < deadline, "duplicate server stayed alive");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn one_server_per_home_restarts_after_exit_and_leaves_other_home_free() {
    let home = tempfile::tempdir().unwrap();
    let other_home = tempfile::tempdir().unwrap();
    let mut first = Server(spawn(home.path()));
    assert_ne!(read_port(&mut first.0), 0);

    let mut duplicate = spawn(home.path());
    assert!(!wait_exit(&mut duplicate).success());
    let mut duplicate_output = String::new();
    duplicate
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut duplicate_output)
        .unwrap();
    assert!(duplicate_output.is_empty(), "duplicate announced a port");
    let mut duplicate_error = String::new();
    duplicate
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut duplicate_error)
        .unwrap();
    assert!(
        duplicate_error.contains("ServerAlreadyRunning"),
        "duplicate failed for a different reason: {duplicate_error}"
    );
    assert!(first.0.try_wait().unwrap().is_none());
    assert!(
        WorkStore::open(home.path())
            .await
            .unwrap()
            .list()
            .await
            .unwrap()
            .is_empty()
    );

    let mut independent = Server(spawn(other_home.path()));
    assert_ne!(read_port(&mut independent.0), 0);
    drop(independent);
    drop(first);

    let mut restarted = Server(spawn(home.path()));
    assert_ne!(read_port(&mut restarted.0), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_lease_path_is_rejected_before_port_announcement() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    WorkStore::open(home.path()).await.unwrap();
    let target = home.path().join("sentinel");
    std::fs::write(&target, b"unchanged").unwrap();
    symlink(
        &target,
        home.path()
            .join("state")
            .join("engagements")
            .join(".work-server.lock"),
    )
    .unwrap();
    let mut server = spawn(home.path());
    assert!(!wait_exit(&mut server).success());
    let mut output = String::new();
    server
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(output.is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), b"unchanged");
}
