use std::time::Duration;

mod support;

use decepticon_sandbox_web::phase0::{HttpRequest, Phase0Client, YtDlpError, YtDlpRequest};
use decepticon_sandbox_web::pooled_phase0::PooledPhase0Client;
use decepticon_sandbox_web::safety::{
    DnsResolver, SafetyPolicy, kernel_enforced, public_web_session,
};
use decepticon_sandbox_web::session_pool::SessionPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const HEADERS: &[(&str, &str)] = &[
    (
        "Accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    ),
    ("Accept-Language", "en-US,en;q=0.9,ko;q=0.8"),
];

struct PublicDns;

impl DnsResolver for PublicDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        Ok(vec!["8.8.8.8".to_owned()])
    }
}

#[test]
fn public_dns_capability_tracks_the_adapters_policy() {
    let pool = SessionPool::new(true);
    let engagement = SafetyPolicy::new(PublicDns, true, false);
    let public = SafetyPolicy::public_web(PublicDns);
    assert!(!PooledPhase0Client::new(&pool, &engagement, None, 0).public_web_dns_guarded());
    assert!(PooledPhase0Client::new(&pool, &public, None, 0).public_web_dns_guarded());
}

fn request(url: &str) -> HttpRequest<'_> {
    HttpRequest {
        url,
        impersonate: "safari",
        timeout: Duration::from_secs(5),
        headers: HEADERS,
    }
}

async fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    loop {
        let mut part = [0; 2048];
        let count = stream.read(&mut part).await.expect("read HTTP request");
        assert!(count > 0, "connection closed before headers");
        bytes.extend_from_slice(&part[..count]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8(bytes).expect("request headers are UTF-8");
        }
    }
}

#[tokio::test]
async fn phase0_headers_and_response_reach_the_wire() {
    if support::run_engagement_case_in_child_if_public("phase0_headers_and_response_reach_the_wire")
    {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let seen = read_request(&mut stream).await;
        let body = "<rss>한글</rss>";
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        seen
    });

    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let url = format!("http://{address}/feed");
    let client = PooledPhase0Client::new(&pool, &policy, None, 2);
    let response = client.get(request(&url)).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.text, "<rss>한글</rss>");
    assert_eq!(pool.stats().sessions, 1);
    assert_eq!(pool.stats().requests, 1);

    let seen = server.await.unwrap();
    let lower = seen.to_ascii_lowercase();
    assert!(seen.starts_with("GET /feed HTTP/1.1"));
    assert!(lower.contains("accept-language: en-us,en;q=0.9,ko;q=0.8\r\n"));
    assert!(
        lower.contains(
            "accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n"
        )
    );
}

#[tokio::test]
async fn allowed_redirect_keeps_scope_and_phase0_headers() {
    if support::run_engagement_case_in_child_if_public(
        "allowed_redirect_keeps_scope_and_phase0_headers",
    ) {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut seen = Vec::new();
        for index in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            seen.push(read_request(&mut stream).await);
            let reply: &[u8] = if index == 0 {
                b"HTTP/1.1 302 Found\r\nLocation: /end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 201 Created\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone"
            };
            stream.write_all(reply).await.unwrap();
        }
        seen
    });

    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let base = format!("http://{address}");
    let url = format!("{base}/start");
    let scope = |candidate: &str| candidate.starts_with(&base);
    let client = PooledPhase0Client::new(&pool, &policy, Some(&scope), 2);
    let response = client.get(request(&url)).await.unwrap();
    assert_eq!(response.status, 201);
    assert_eq!(response.text, "done");
    assert_eq!(pool.stats().requests, 2);

    let seen = server.await.unwrap();
    assert!(seen[0].starts_with("GET /start HTTP/1.1"));
    assert!(seen[1].starts_with("GET /end HTTP/1.1"));
    assert!(
        seen[1]
            .to_ascii_lowercase()
            .contains("accept-language: en-us,en;q=0.9,ko;q=0.8")
    );
}

#[tokio::test]
async fn refused_redirects_stop_before_a_second_request() {
    if support::run_engagement_case_in_child_if_public(
        "refused_redirects_stop_before_a_second_request",
    ) {
        return;
    }
    for (location, expected) in [
        ("http://outside.invalid/", "roe_redirect_blocked:"),
        ("file:///etc/passwd", "ssrf_redirect_blocked:"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let is_file = location.starts_with("file:");
        let location = location.to_owned();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let seen = read_request(&mut stream).await;
            let reply = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
            seen
        });

        let pool = SessionPool::new(true);
        let policy = SafetyPolicy::new(PublicDns, true, false);
        let base = format!("http://{address}");
        let url = format!("{base}/start");
        let scope = |candidate: &str| candidate.starts_with(&base);
        let check = (!is_file).then_some(&scope as &(dyn Fn(&str) -> bool + Sync));
        let client = PooledPhase0Client::new(&pool, &policy, check, 2);
        let error = client.get(request(&url)).await.unwrap_err();
        assert!(error.starts_with(expected), "{error}");
        assert_eq!(pool.stats().requests, 1);
        assert!(server.await.unwrap().starts_with("GET /start HTTP/1.1"));
    }
}

#[tokio::test]
async fn entry_scope_refusal_and_yt_dlp_have_no_network_side_effect() {
    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let deny = |_: &str| false;
    let client = PooledPhase0Client::new(&pool, &policy, Some(&deny), 2);
    let error = client
        .get(request("http://127.0.0.1:1/"))
        .await
        .unwrap_err();
    assert!(error.starts_with("roe_out_of_scope:"), "{error}");
    let error = client
        .yt_dlp(YtDlpRequest {
            url: "https://youtube.com/watch?v=test",
            timeout: Duration::from_secs(60),
        })
        .await
        .unwrap_err();
    let expected = if public_web_session() {
        "yt-dlp is unavailable in public web sessions"
    } else {
        "roe_out_of_scope:https://youtube.com/watch?v=test"
    };
    assert_eq!(error, YtDlpError::Exception(expected.to_owned()));
    assert_eq!(pool.stats().sessions, 0);
}

#[tokio::test]
async fn yt_dlp_requires_admitted_session_before_spawning() {
    if kernel_enforced() && !public_web_session() {
        return;
    }
    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let client = PooledPhase0Client::new(&pool, &policy, None, 2);

    let error = client
        .yt_dlp(YtDlpRequest {
            url: "https://youtube.com/watch?v=test",
            timeout: Duration::from_secs(60),
        })
        .await
        .unwrap_err();
    let expected = if public_web_session() {
        "yt-dlp is unavailable in public web sessions"
    } else {
        "yt-dlp requires an admitted OpenShell session"
    };
    assert_eq!(error, YtDlpError::Exception(expected.to_owned()));
    assert_eq!(pool.stats().sessions, 0);
}

#[tokio::test]
async fn yt_dlp_refuses_private_target_before_managed_session_check() {
    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let client = PooledPhase0Client::new(&pool, &policy, None, 2);

    let error = client
        .yt_dlp(YtDlpRequest {
            url: "http://127.0.0.1/private",
            timeout: Duration::from_secs(60),
        })
        .await
        .unwrap_err();
    let expected = if public_web_session() {
        "yt-dlp is unavailable in public web sessions"
    } else {
        "ssrf_blocked:ip_blocked:127.0.0.1"
    };
    assert_eq!(error, YtDlpError::Exception(expected.to_owned()));
    assert_eq!(pool.stats().sessions, 0);
}

#[tokio::test]
async fn explicit_public_policy_blocks_ytdlp_without_public_marker() {
    if support::run_engagement_case_in_child_if_public(
        "explicit_public_policy_blocks_ytdlp_without_public_marker",
    ) {
        return;
    }
    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::public_web(PublicDns);
    let client = PooledPhase0Client::new(&pool, &policy, None, 2);
    let error = client
        .yt_dlp(YtDlpRequest {
            url: "https://youtube.com/watch?v=abc",
            timeout: Duration::from_secs(60),
        })
        .await
        .unwrap_err();
    assert_eq!(
        error,
        YtDlpError::Exception("yt-dlp is unavailable in public web sessions".to_owned())
    );
    assert_eq!(pool.stats().sessions, 0);
}
