use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_decepticon-sandbox-web"));
    command.env_remove("DECEPTICON_OPEN_WEB_SESSION");
    command.env_remove("DECEPTICON_MANAGED_SESSION");
    command.env_remove("DECEPTICON_WORKSPACE_PATH");
    command.env_remove("INSANE_LEARN");
    command.env_remove("INSANE_LEARNED_PATH");
    command.env("INSANE_ALLOW_PRIVATE", "1");
    command
}

#[test]
fn learned_route_is_saved_and_promoted_on_the_next_invocation() {
    let workspace = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://{address}/");
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        for _ in 0..2 {
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut request = [0; 8192];
                        let count = stream.read(&mut request).unwrap();
                        assert!(
                            String::from_utf8_lossy(&request[..count])
                                .starts_with("GET / HTTP/1.1")
                        );
                        let body = "{\"ok\":true}";
                        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                        break;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("local server did not receive fetch: {error}"),
                }
            }
        }
    });
    let workspace_path = workspace.path().to_str().unwrap();
    let args = [
        "fetch",
        url.as_str(),
        "--workspace",
        workspace_path,
        "--no-phase0",
        "--max-attempts",
        "1",
        "--timeout",
        "5",
    ];
    let first = binary().args(args).output().unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_body: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(first_body["trace"][0]["impersonate"], "safari");

    let learned_path = workspace.path().join(".scratch/web_learned.json");
    let mut learned: Value =
        serde_json::from_slice(&std::fs::read(&learned_path).unwrap()).unwrap();
    let key = format!("{address}::desktop");
    assert_eq!(learned[&key]["wins"], 1);
    assert_eq!(learned[&key]["route"]["impersonate"], "safari");
    learned[&key]["route"]["impersonate"] = Value::from("chrome");
    learned[&key]["route"]["referer"] = Value::from("none");
    std::fs::write(&learned_path, serde_json::to_vec(&learned).unwrap()).unwrap();

    let second = binary().args(args).output().unwrap();
    server.join().unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_body: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second_body["trace"][0]["impersonate"], "chrome");
    assert_eq!(second_body["trace"][0]["referer"], "none");
    let learned: Value = serde_json::from_slice(&std::fs::read(learned_path).unwrap()).unwrap();
    assert_eq!(learned[&key]["route"]["impersonate"], "chrome");
    assert_eq!(learned[&key]["route"]["referer"], "none");
}

#[test]
fn local_fetch_emits_json_and_success_exit() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request = [0; 8192];
                    let count = stream.read(&mut request).unwrap();
                    assert!(
                        String::from_utf8_lossy(&request[..count]).starts_with("GET / HTTP/1.1")
                    );
                    let body = "{\"ok\":true}";
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                    break;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("local server did not receive fetch: {error}"),
            }
        }
    });
    let output = binary()
        .env("HOME", home.path())
        .args([
            "fetch",
            &format!("http://{address}/"),
            "--no-phase0",
            "--max-attempts",
            "1",
            "--timeout",
            "5",
            "--json",
        ])
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["content"], "{\"ok\":true}");
    assert_eq!(body["content_truncated"], false);
    assert_eq!(body["executed_attempts"], 1);
    assert!(!home.path().join(".insane_search").exists());
}

#[test]
fn invalid_provider_returns_json_failure_before_network() {
    let output = binary()
        .args(["search", "test", "--provider", "google", "--timeout", "1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["count"], 0);
    assert_eq!(
        body["error"],
        "provider 'google' not in allowlist ['duckduckgo']"
    );
}

#[test]
fn managed_engagement_session_is_refused_before_network() {
    let output = binary()
        .env("DECEPTICON_MANAGED_SESSION", "1")
        .args(["fetch", "http://127.0.0.1:9/", "--timeout", "1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a public-web session"));
}

#[test]
fn managed_public_session_rejects_private_destination() {
    let output = binary()
        .env("DECEPTICON_MANAGED_SESSION", "1")
        .env("DECEPTICON_OPEN_WEB_SESSION", "1")
        .args([
            "fetch",
            "http://127.0.0.1:9/",
            "--no-phase0",
            "--max-attempts",
            "1",
            "--timeout",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["executed_attempts"], 1);
    assert!(
        body["trace"][0]["error"]
            .as_str()
            .unwrap()
            .contains("ssrf_blocked:")
    );
}

#[test]
fn common_options_follow_subcommand_and_device_is_checked() {
    let help = binary().args(["fetch", "--help"]).output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("--workspace"));
    assert!(text.contains("--selector"));

    let before = binary()
        .args(["--timeout", "2", "fetch", "https://example.com"])
        .output()
        .unwrap();
    assert_eq!(before.status.code(), Some(2));

    let invalid = binary()
        .args(["fetch", "https://example.com", "--device", "tablet"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid value 'tablet'"));

    let oversized = binary()
        .args(["search", "test", "--timeout", "301"])
        .output()
        .unwrap();
    assert_eq!(oversized.status.code(), Some(2));
}
