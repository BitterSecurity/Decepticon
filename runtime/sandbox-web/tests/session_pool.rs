use std::time::Duration;

mod support;

use decepticon_sandbox_web::safety::{DnsResolver, SafetyPolicy};
use decepticon_sandbox_web::session_pool::{PoolStats, RequestSpec, SessionPool};
use decepticon_sandbox_web::transport::BrowserCookie;
use decepticon_sandbox_web::transport::FetchError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct PublicDns;

impl DnsResolver for PublicDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        Ok(vec!["8.8.8.8".into()])
    }
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> String {
    let mut request = Vec::new();
    loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.expect("read request");
        assert!(read > 0, "request closed before headers");
        request.extend_from_slice(&chunk[..read]);
        if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            return String::from_utf8(request).expect("HTTP request");
        }
    }
}

#[tokio::test]
async fn public_policy_rejects_cached_private_pool_before_dns() {
    if support::run_engagement_case_in_child_if_public(
        "public_policy_rejects_cached_private_pool_before_dns",
    ) {
        return;
    }
    let pool = SessionPool::new(true);
    let url = "http://internal.example.invalid/path";
    pool.inject_cookies(url, url, "safari", &[], None)
        .expect("cache engagement client");
    let policy = SafetyPolicy::public_web(PublicDns);
    let error = pool
        .request(
            &policy,
            None,
            RequestSpec {
                url,
                profile: "safari",
                referer: None,
                headers: &[],
                timeout: Duration::from_secs(1),
                max_redirects: 0,
            },
        )
        .await
        .err()
        .expect("public policy must reject cached private transport");
    assert_eq!(
        error,
        FetchError::SsrfBlocked("public_web_transport_unvalidated".into())
    );
    assert_eq!(pool.stats().requests, 0);
    assert!(
        !pool
            .warmup(&policy, None, url, "safari", Duration::from_secs(1), 0)
            .await
    );
    assert_eq!(pool.stats().warmed, 0);
}

#[tokio::test]
async fn public_pool_checks_raw_numeric_host_before_canonicalization() {
    let pool = SessionPool::new(false);
    let policy = SafetyPolicy::public_web(PublicDns);
    let url = "http://0x08080808/path";
    let error = pool
        .request(
            &policy,
            None,
            RequestSpec {
                url,
                profile: "safari",
                referer: None,
                headers: &[],
                timeout: Duration::from_secs(1),
                max_redirects: 0,
            },
        )
        .await
        .err()
        .expect("noncanonical address must fail");
    assert_eq!(
        error,
        FetchError::SsrfBlocked("noncanonical_ip:0x08080808".into())
    );
    assert_eq!(pool.stats().sessions, 0);
    assert!(
        !pool
            .warmup(&policy, None, url, "safari", Duration::from_secs(1), 0)
            .await
    );
    assert_eq!(pool.stats().sessions, 0);
}

#[tokio::test]
async fn warmup_and_browser_bridge_reuse_host_profile_session() {
    if support::run_engagement_case_in_child_if_public(
        "warmup_and_browser_bridge_reuse_host_profile_session",
    ) {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local HTTP server");
    let address = listener.local_addr().expect("server address");
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for index in 0..3 {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            requests.push(read_request(&mut stream).await);
            let response: &[u8] = if index == 0 {
                b"HTTP/1.1 200 OK\r\nSet-Cookie: sensor=1; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            };
            stream.write_all(response).await.expect("write response");
        }
        requests
    });

    let pool = SessionPool::new(true);
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let url = format!("http://{address}/products/item");
    let sibling = format!("http://{address}/account");
    let scope = |candidate: &str| candidate.starts_with(&format!("http://{address}/"));
    assert!(
        pool.warmup(
            &policy,
            Some(&scope),
            &url,
            "chrome",
            Duration::from_secs(5),
            3,
        )
        .await
    );
    assert!(
        !pool
            .warmup(
                &policy,
                Some(&scope),
                &url,
                "chrome",
                Duration::from_secs(5),
                3,
            )
            .await
    );
    let first = pool
        .request(
            &policy,
            Some(&scope),
            RequestSpec {
                url: &url,
                profile: "chrome",
                referer: Some("https://ref.example/"),
                headers: &[],
                timeout: Duration::from_secs(5),
                max_redirects: 3,
            },
        )
        .await
        .expect("deep request");
    assert_eq!(first.response.body, "ok");
    assert!(
        pool.inject_cookies(
            &url,
            &url,
            "chrome",
            &[BrowserCookie {
                name: "cleared".into(),
                value: "2".into(),
                domain: None,
                host_only: None,
                path: None,
                secure: Some(false),
            }],
            Some("browser-agent"),
        )
        .expect("inject browser cookie")
    );
    pool.request(
        &policy,
        Some(&scope),
        RequestSpec {
            url: &sibling,
            profile: "chrome",
            referer: None,
            headers: &[],
            timeout: Duration::from_secs(5),
            max_redirects: 3,
        },
    )
    .await
    .expect("request after browser bridge");
    let requests = server.await.expect("server task");
    assert!(requests[0].starts_with("GET / HTTP/1.1"));
    assert!(requests[1].starts_with("GET /products/item HTTP/1.1"));
    assert!(requests[2].starts_with("GET /account HTTP/1.1"));
    assert!(requests[1].contains("text/html,application/xhtml+xml"));
    assert!(requests[1].contains("ko-KR,ko;q=0.9"));
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("referer: https://ref.example/")
    );
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("cookie: sensor=1")
    );
    assert!(requests[2].to_ascii_lowercase().contains("sensor=1"));
    assert!(requests[2].to_ascii_lowercase().contains("cleared=2"));
    assert!(
        requests[2]
            .to_ascii_lowercase()
            .contains("user-agent: browser-agent")
    );
    assert_eq!(
        pool.stats(),
        PoolStats {
            sessions: 1,
            warmed: 1,
            requests: 3
        }
    );
    pool.reset();
    assert_eq!(
        pool.stats(),
        PoolStats {
            sessions: 0,
            warmed: 0,
            requests: 0
        }
    );
}

#[tokio::test]
async fn blocked_warmup_marks_session_without_request() {
    let pool = SessionPool::new(false);
    let policy = SafetyPolicy::new(PublicDns, false, false);
    assert!(
        !pool
            .warmup(
                &policy,
                None,
                "http://127.0.0.1/deep",
                "safari",
                Duration::from_secs(1),
                3,
            )
            .await
    );
    assert_eq!(
        pool.stats(),
        PoolStats {
            sessions: 1,
            warmed: 1,
            requests: 0
        }
    );
}

#[test]
fn pool_keys_profiles_and_rejects_unrelated_cookie_domains() {
    let pool = SessionPool::new(true);
    let source = BrowserCookie {
        name: "session".into(),
        value: "secret".into(),
        domain: Some("other.example".into()),
        host_only: None,
        path: Some("/".into()),
        secure: Some(false),
    };
    assert!(
        !pool
            .inject_cookies(
                "https://example.com/",
                "https://example.com/",
                "chrome",
                &[source],
                None
            )
            .expect("profile")
    );
    assert!(
        !pool
            .inject_cookies(
                "https://example.com/",
                "https://example.com/",
                "safari",
                &[],
                None
            )
            .expect("profile")
    );
    assert_eq!(pool.stats().sessions, 2);
    let public_suffix = BrowserCookie {
        name: "scope".into(),
        value: "bad".into(),
        domain: Some(".com".into()),
        host_only: None,
        path: Some("/".into()),
        secure: Some(false),
    };
    assert!(
        !pool
            .inject_cookies(
                "https://example.com/",
                "https://example.com/",
                "chrome",
                &[public_suffix],
                None,
            )
            .expect("profile")
    );
}

#[test]
fn pool_keeps_a_redirected_host_only_cookie_in_the_original_session() {
    let pool = SessionPool::new(false);
    let source = BrowserCookie {
        name: "waf".into(),
        value: "ok".into(),
        domain: Some("www.example.com".into()),
        host_only: Some(true),
        path: Some("/".into()),
        secure: Some(true),
    };
    assert!(
        pool.inject_cookies(
            "https://example.com/start",
            "https://www.example.com/final",
            "chrome",
            &[source],
            None,
        )
        .expect("redirected browser cookie")
    );
    assert_eq!(pool.stats().sessions, 1);
}

#[tokio::test]
async fn blocked_request_does_not_create_a_session() {
    let pool = SessionPool::new(false);
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let error = pool
        .request(
            &policy,
            None,
            RequestSpec {
                url: "http://127.0.0.1/private",
                profile: "safari",
                referer: None,
                headers: &[],
                timeout: Duration::from_secs(1),
                max_redirects: 0,
            },
        )
        .await
        .err()
        .expect("private URL must fail");
    assert!(matches!(
        error,
        decepticon_sandbox_web::transport::FetchError::SsrfBlocked(_)
    ));
    assert_eq!(pool.stats().sessions, 0);
}
