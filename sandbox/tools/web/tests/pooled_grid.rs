use std::time::Duration;

mod support;

use decepticon_sandbox_web::pooled_grid::{run_pooled_fetch_tiers, run_pooled_grid};
use decepticon_sandbox_web::safety::{DnsResolver, SafetyPolicy};
use decepticon_sandbox_web::scheduler::GridOptions;
use decepticon_sandbox_web::session_pool::SessionPool;
use decepticon_sandbox_web::waf_detector::ProfileCatalog;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PROFILES: &str = "unknown_challenge:\n  tls_impersonate_candidates: [[safari, chrome]]\n  referer_strategies: [self_root]\n  url_transform_order: [original]\n";

struct PublicDns;

impl DnsResolver for PublicDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        Ok(vec!["8.8.8.8".into()])
    }
}

async fn request_headers(stream: &mut tokio::net::TcpStream) -> String {
    let mut bytes = Vec::new();
    loop {
        let mut part = [0; 2048];
        let count = stream.read(&mut part).await.expect("read HTTP request");
        assert!(count > 0, "connection closed before headers");
        bytes.extend_from_slice(&part[..count]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8(bytes).expect("HTTP headers are UTF-8");
        }
    }
}

fn options(root_warmup: bool) -> GridOptions<'static> {
    GridOptions {
        timeout: Duration::from_secs(5),
        max_attempts: Some(1),
        root_warmup,
        jitter_min: Duration::ZERO,
        jitter_max: Duration::ZERO,
        ..GridOptions::default()
    }
}

#[tokio::test]
async fn warmup_and_probe_use_one_session_with_raw_size_and_cookie() {
    if support::run_engagement_case_in_child_if_public(
        "warmup_and_probe_use_one_session_with_raw_size_and_cookie",
    ) {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut seen = Vec::new();
        for index in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            seen.push(request_headers(&mut stream).await);
            let response: &[u8] = if index == 0 {
                b"HTTP/1.1 200 OK\r\nSet-Cookie: sensor=1; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}"
            };
            stream.write_all(response).await.unwrap();
        }
        seen
    });

    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let catalog = ProfileCatalog::from_yaml(PROFILES);
    let base = format!("http://{address}");
    let url = format!("{base}/deep");
    let scope = |candidate: &str| candidate.starts_with(&base);
    let outcome = run_pooled_grid(
        &pool,
        &policy,
        &catalog,
        &url,
        &options(true),
        Some(&scope),
        2,
    )
    .await
    .unwrap();
    let result = outcome.result();
    assert!(result.ok);
    assert_eq!(result.final_url, url);
    assert_eq!(result.trace[0].body_size, 11);
    assert_eq!(result.executed_attempts, 1);
    assert_eq!(pool.stats().requests, 2);
    assert_eq!(pool.stats().warmed, 1);

    let seen = server.await.unwrap();
    assert!(seen[0].starts_with("GET / HTTP/1.1"));
    assert!(seen[1].starts_with("GET /deep HTTP/1.1"));
    assert!(seen[1].to_ascii_lowercase().contains("cookie: sensor=1"));
    assert!(
        seen[1]
            .to_ascii_lowercase()
            .contains(&format!("referer: {base}/"))
    );
}

#[tokio::test]
async fn refused_redirects_never_reach_second_hop_or_browser() {
    if support::run_engagement_case_in_child_if_public(
        "refused_redirects_never_reach_second_hop_or_browser",
    ) {
        return;
    }
    for (location, expected_error) in [
        ("http://outside.invalid/", "roe_redirect_blocked:"),
        ("file:///etc/passwd", "ssrf_redirect_blocked:"),
    ] {
        let check_scope = !location.starts_with("file:");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let location = location.to_owned();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = request_headers(&mut stream).await;
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            request
        });
        let pool = SessionPool::new(true);
        let policy = SafetyPolicy::new(PublicDns, true, false);
        let catalog = ProfileCatalog::from_yaml(PROFILES);
        let base = format!("http://{address}");
        let url = format!("{base}/deep");
        let scope = |candidate: &str| candidate.starts_with(&base);
        let outcome = run_pooled_grid(
            &pool,
            &policy,
            &catalog,
            &url,
            &options(false),
            if check_scope { Some(&scope) } else { None },
            2,
        )
        .await
        .unwrap();
        assert!(!outcome.browser_allowed);
        let result = outcome.result();
        assert!(!result.needs_agent_browser);
        assert!(result.untried_routes.is_empty());
        assert_eq!(outcome.progress.executed_attempts, 1);
        assert!(
            outcome.progress.trace[0]
                .error
                .as_deref()
                .unwrap()
                .starts_with(expected_error)
        );
        assert_eq!(pool.stats().requests, 1);
        assert!(server.await.unwrap().starts_with("GET /deep HTTP/1.1"));
    }
}

#[tokio::test]
async fn response_bytes_and_set_cookie_feed_validation_and_detection() {
    if support::run_engagement_case_in_child_if_public(
        "response_bytes_and_set_cookie_feed_validation_and_detection",
    ) {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = request_headers(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 500 Error\r\nSet-Cookie: waf_token=x; Path=/\r\nContent-Length: 1\r\nConnection: close\r\n\r\n\xff")
            .await
            .unwrap();
        request
    });
    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let catalog = ProfileCatalog::from_yaml(
        "cookie_waf:\n  detectors:\n    cookie: [waf_token]\n  tls_impersonate_candidates: [[safari, chrome]]\n  referer_strategies: [self_root]\n  url_transform_order: [original]\nunknown_challenge:\n  tls_impersonate_candidates: [[safari, chrome]]\n  referer_strategies: [self_root]\n  url_transform_order: [original]\n",
    );
    let url = format!("http://{address}/deep");
    let outcome = run_pooled_grid(&pool, &policy, &catalog, &url, &options(false), None, 2)
        .await
        .unwrap();
    assert_eq!(outcome.progress.trace[0].body_size, 1);
    assert_eq!(outcome.progress.profile_used.as_deref(), Some("cookie_waf"));
    assert_eq!(outcome.progress.stop_reason, "budget");
    assert!(server.await.unwrap().starts_with("GET /deep HTTP/1.1"));
}

#[tokio::test]
async fn pooled_fetch_tiers_routes_unknown_host_to_real_grid() {
    if support::run_engagement_case_in_child_if_public(
        "pooled_fetch_tiers_routes_unknown_host_to_real_grid",
    ) {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let seen = request_headers(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
            )
            .await
            .unwrap();
        seen
    });

    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let catalog = ProfileCatalog::from_yaml(PROFILES);
    let url = format!("http://{address}/deep");
    let outcome = run_pooled_fetch_tiers(&pool, &policy, &catalog, &url, &options(false), None, 2)
        .await
        .unwrap();
    let result = outcome.result();
    assert!(result.ok);
    assert_eq!(result.final_url, url);
    assert_eq!(result.executed_attempts, 1);
    assert_eq!(result.trace[0].phase, "probe");
    assert_eq!(pool.stats().requests, 1);
    assert!(server.await.unwrap().starts_with("GET /deep HTTP/1.1"));
}

#[tokio::test]
async fn pooled_fetch_tiers_refuses_entry_scope_before_a_session_exists() {
    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let catalog = ProfileCatalog::from_yaml(PROFILES);
    let deny = |_: &str| false;
    let outcome = run_pooled_fetch_tiers(
        &pool,
        &policy,
        &catalog,
        "https://reddit.com/r/rust",
        &options(false),
        Some(&deny),
        2,
    )
    .await
    .unwrap();
    let result = outcome.result();
    assert!(!result.ok);
    assert_eq!(result.stop_reason, "roe_refused");
    assert!(!result.needs_agent_browser);
    assert!(!outcome.browser_allowed());
    assert_eq!(pool.stats().sessions, 0);
}
