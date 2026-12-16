use std::{
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const MAX_FRAME: usize = 8 * 1_048_576;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(home: &Path) -> Server {
    let child = Command::new(env!("CARGO_BIN_EXE_work_server"))
        .arg("--home")
        .arg(home)
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Server(child);
    assert_eq!(read_frame(&mut server.0), json!({"ready":true}));
    server
}

fn read_frame(child: &mut Child) -> Value {
    let stdout = child.stdout.as_mut().unwrap();
    let mut header = [0u8; 4];
    stdout.read_exact(&mut header).unwrap();
    let length = u32::from_be_bytes(header) as usize;
    assert!((1..=MAX_FRAME).contains(&length));
    let mut body = vec![0u8; length];
    stdout.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn write_frame(child: &mut Child, body: &[u8]) {
    let stdin = child.stdin.as_mut().unwrap();
    stdin.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
    stdin.write_all(body).unwrap();
    stdin.flush().unwrap();
}

fn request(child: &mut Child, request: Value) -> Value {
    write_frame(child, &serde_json::to_vec(&request).unwrap());
    read_frame(child)
}

fn exit_after_pipe_close(child: &mut Child, success: bool) {
    child.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.success(), success);
            return;
        }
        assert!(Instant::now() < deadline, "server did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn stdio_roundtrip_retry_conflict_recovery_and_lifetime() {
    let home = tempfile::tempdir().unwrap();
    let mut server = spawn(home.path());
    let first = json!({"op":"create", "request_id":"first", "first_message":"Assess example.com"});
    let created = request(&mut server.0, first.clone())["ok"].clone();
    assert_eq!(created["state"], "provisioning");
    assert_eq!(request(&mut server.0, first)["ok"], created);
    assert_eq!(
        request(
            &mut server.0,
            json!({"op":"create", "request_id":"first", "first_message":"other"})
        )["error"]["code"],
        "request_conflict"
    );
    let id = created["id"].as_str().unwrap();
    assert_eq!(
        request(&mut server.0, json!({"op":"list", "offset":0, "limit":10}))["ok"],
        json!([created])
    );
    assert_eq!(
        request(&mut server.0, json!({"op":"get", "id":id}))["ok"],
        created
    );
    assert_eq!(
        request(&mut server.0, json!({"op":"first_message", "id":id}))["ok"]["content"],
        "Assess example.com"
    );
    assert_eq!(
        request(&mut server.0, json!({"op":"list", "offset":0, "limit":0}))["error"]["code"],
        "invalid_page"
    );
    assert_eq!(
        request(&mut server.0, json!({"op":"provision", "id":id}))["ok"]["state"],
        "interviewing"
    );
    assert_eq!(
        request(&mut server.0, json!({"op":"roe_approval", "id":id}))["ok"]["approval"],
        Value::Null
    );
    assert_eq!(
        request(
            &mut server.0,
            json!({"op":"roe_approve", "id":id, "candidate_id":"missing", "displayed_sha":"missing"})
        )["error"]["code"],
        "needs_attention"
    );
    exit_after_pipe_close(&mut server.0, true);
    let mut restarted = spawn(home.path());
    assert_eq!(
        request(&mut restarted.0, json!({"op":"get", "id":id}))["ok"]["state"],
        "interviewing"
    );
    exit_after_pipe_close(&mut restarted.0, true);
}

#[test]
fn stdio_accepts_escaped_one_megabyte_and_fails_closed_on_bad_frames() {
    let home = tempfile::tempdir().unwrap();
    let mut server = spawn(home.path());
    let message = "\u{0001}".repeat(1_048_576);
    let created = request(
        &mut server.0,
        json!({"op":"create", "request_id":"large", "first_message":message}),
    );
    assert!(created.get("ok").is_some(), "{created}");
    let id = created["ok"]["id"].as_str().unwrap();
    assert_eq!(
        request(&mut server.0, json!({"op":"provision", "id":id}))["ok"]["state"],
        "interviewing"
    );
    let first_page = request(
        &mut server.0,
        json!({"op":"timeline", "id":id, "after_sequence":0, "limit":1}),
    )["ok"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(first_page.len(), 1);
    assert_eq!(
        first_page[0]["user_content"].as_str().unwrap().len(),
        1_048_576
    );
    let second = request(
        &mut server.0,
        json!({"op":"intake_send", "id":id, "request_id":"large-2", "text":"\u{0001}".repeat(1_048_576)}),
    );
    assert_eq!(second["ok"]["state"], "pending");
    let next_page = request(
        &mut server.0,
        json!({"op":"timeline", "id":id, "after_sequence":first_page[0]["sequence"], "limit":1}),
    )["ok"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(next_page.len(), 1);
    assert_eq!(
        next_page[0]["user_content"].as_str().unwrap().len(),
        1_048_576
    );
    assert_eq!(
        request(
            &mut server.0,
            json!({"op":"timeline", "id":id, "after_sequence":0, "limit":2})
        )["error"]["code"],
        "invalid_input"
    );
    exit_after_pipe_close(&mut server.0, true);

    let mut malformed = spawn(home.path());
    write_frame(&mut malformed.0, br#"{"op":"unknown"}"#);
    exit_after_pipe_close(&mut malformed.0, false);
    let mut oversized = spawn(home.path());
    oversized
        .0
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&((MAX_FRAME + 1) as u32).to_be_bytes())
        .unwrap();
    exit_after_pipe_close(&mut oversized.0, false);
    let mut truncated = spawn(home.path());
    truncated
        .0
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&100u32.to_be_bytes())
        .unwrap();
    exit_after_pipe_close(&mut truncated.0, false);
    let mut restart = spawn(home.path());
    assert_eq!(
        request(&mut restart.0, json!({"op":"list", "offset":0, "limit":10}))["ok"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    exit_after_pipe_close(&mut restart.0, true);
}
