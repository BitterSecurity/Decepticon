use std::{
    fs,
    net::TcpListener,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
fn plugin_bundle_refuses_startup_without_admitted_openshell() {
    let temp = tempfile::tempdir().expect("temporary model config");
    let key_file = temp.path().join("model-key");
    let stderr_file = temp.path().join("server-stderr");
    fs::write(&key_file, "test-only-key\n").expect("model key");

    let listener = TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
    let port = listener.local_addr().expect("listener address").port();
    drop(listener);

    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command.args(["--host", "127.0.0.1", "--port", &port.to_string()]);
    for (name, _) in std::env::vars_os() {
        let Some(name_text) = name.to_str() else {
            continue;
        };
        if name_text.starts_with("DECEPTICON_")
            || name_text.starts_with("QUANTUM_AGENT_")
            || matches!(name_text, "DATABASE_URI" | "POSTGRES_URI" | "PORT")
        {
            command.env_remove(name);
        }
    }
    let stderr = fs::File::create(&stderr_file).expect("stderr capture");
    let mut child = command
        .env("DECEPTICON_QUANTUM_MODEL_BASE_URL", "http://127.0.0.1:1/v1")
        .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", &key_file)
        .env("DECEPTICON_QUANTUM_PLANNING_ROOT", temp.path())
        .env("DECEPTICON_FORCED_MODEL", "test-only-model")
        .env("DECEPTICON_PLUGINS", "plugins")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("start server");

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("server status") {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().expect("stop unexpectedly running server");
            let _ = child.wait();
            panic!("plugin bundle started without admitted OpenShell");
        }
        thread::sleep(Duration::from_millis(50));
    };

    assert!(!status.success());
    let diagnostic = fs::read_to_string(stderr_file).expect("server stderr");
    assert!(
        diagnostic.contains("plugins bundle requires an admitted OpenShell workspace"),
        "{diagnostic}"
    );
}
