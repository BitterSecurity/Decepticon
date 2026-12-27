//! The agent's own client against this daemon and, for the recording, Python's.

use super::*;
use crate::sandbox::client::{SandboxDaemonClient, SessionRequest};

/// Sends the client's requests over loopback HTTP.
struct Loopback {
    address: String,
    http: reqwest::Client,
}

impl SessionRequest for Loopback {
    fn request<'a>(
        &'a self,
        path: &'a str,
        body: Value,
        _timeout: f64,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async move {
            let request = self.http.post(format!("{}{path}", self.address));
            let request = request.bearer_auth(TOKEN).json(&body);
            let response = request.send().await.map_err(|error| error.to_string())?;
            match response.status().as_u16() {
                200 => response.json().await.map_err(|error| error.to_string()),
                status => Err(format!("status {status}")),
            }
        })
    }
}

fn client(address: String) -> SandboxDaemonClient {
    SandboxDaemonClient::with_request_transport(Arc::new(Loopback {
        address,
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
    }))
}

/// Uses every operation of the client and notes what it returned.
async fn transcript(client: &SandboxDaemonClient, workspace: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let file = format!("{workspace}/notes/a.txt");
    seen.push(format!(
        "{:?}",
        client.execute("echo hi; exit 3", Some(5)).await
    ));
    let stdin = client.execute_with_stdin("tr a-z A-Z", None, b"shout");
    seen.push(format!("{:?}", stdin.await));
    seen.push(format!("{:?}", client.execute("sleep 9", Some(1)).await));
    let files = [
        (file.clone(), b"\x00\xffdata".to_vec()),
        ("/etc/x".into(), vec![]),
    ];
    seen.push(format!("{:?}", client.upload_files(&files).await));
    let paths = [file, workspace.to_owned(), format!("{workspace}/none")];
    seen.push(format!("{:?}", client.download_files(&paths).await));
    let one = client.execute_tmux_async("echo one; false", "c1", Some(20), false, None);
    seen.push(format!("{:?}", one.await));
    let begun = client.start_background("sleep 1; (exit 7)", "c2", None);
    seen.push(format!("{:?}", begun.await));
    let running = client.poll_completion("c2", None).await.unwrap().unwrap();
    seen.push(format!("{} {:?}", running.status, running.exit_code));
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    let done = client.poll_completion("c2", None).await.unwrap().unwrap();
    seen.push(format!(
        "{} {:?} {}",
        done.status, done.exit_code, done.workspace_path
    ));
    let screen = client.execute_tmux_async("", "c2", None, false, None);
    seen.push(format!("{:?}", screen.await));
    seen.push(format!("{:?}", client.session_log_path("c 2", None).await));
    seen.push(format!(
        "{:?}",
        client.read_session_log_diff("c9", None).await
    ));
    seen.push(format!(
        "{:?}",
        client.reset_session_log_offset("c2", None).await
    ));
    for session in ["c1", "c2"] {
        seen.push(format!("{:?}", client.kill_session(session, None).await));
    }
    seen.push(format!("{:?}", client.poll_completion("c2", None).await));
    seen
}

#[tokio::test]
async fn the_agents_client_gets_the_replies_that_python_gave() {
    if !has_tmux() {
        return;
    }
    let daemon = Daemon::new(Some(TOKEN), Timing::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server = router(daemon.app.clone());
    tokio::spawn(async move { axum::serve(listener, server).await });
    let workspace = daemon.workspace();
    limited(async {
        let client = client(address);
        let seen = transcript(&client, workspace.to_str().unwrap()).await;
        let fixture = fixture();
        let expected = fixture["client"].as_array().unwrap().iter();
        let expected = expected.map(|line| wire::filled(&daemon, line.as_str().unwrap()));
        assert_eq!(seen, expected.collect::<Vec<_>>());
    })
    .await;
}

/// Prints the transcript of the daemon at `SANDBOX_RECORD_URL`, for the fixture.
#[tokio::test]
#[ignore = "records a running Python daemon"]
async fn record_the_agents_client() {
    let Ok(address) = std::env::var("SANDBOX_RECORD_URL") else {
        return;
    };
    let workspace = std::env::var("SANDBOX_RECORD_WORKSPACE").unwrap();
    let seen = transcript(&client(address), &workspace).await;
    println!("TRANSCRIPT {}", json!(seen));
}
