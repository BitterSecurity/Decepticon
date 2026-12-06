use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

mod support;

use decepticon_sandbox_web::safety::{DnsResolver, SafetyPolicy, public_web_session};
use decepticon_sandbox_web::transport::{
    FetchError, HttpGet, HttpResponse, WreqHttpGet, fetch_following,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct PublicDns;

impl DnsResolver for PublicDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        Ok(vec!["8.8.8.8".into()])
    }
}

struct FakeGet {
    responses: Mutex<VecDeque<HttpResponse>>,
    seen: Mutex<Vec<String>>,
}

impl FakeGet {
    fn new(responses: Vec<HttpResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("seen lock").clone()
    }
}

impl HttpGet for FakeGet {
    fn public_web_dns_guarded(&self) -> bool {
        true
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
        _: &'a [(String, String)],
        _: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>> {
        self.seen.lock().expect("seen lock").push(url.into());
        let response = self.responses.lock().expect("response lock").pop_front();
        Box::pin(async move { response.ok_or_else(|| "no response queued".into()) })
    }
}

fn response(status: u16, location: Option<&str>) -> HttpResponse {
    HttpResponse {
        status,
        headers: location
            .map(|value| vec![("Location".into(), value.into())])
            .unwrap_or_default(),
        body: "body".into(),
        raw_content: b"body".to_vec(),
        cookies: Vec::new(),
    }
}

#[tokio::test]
async fn follows_allowed_redirects_and_reports_final_url() {
    let getter = FakeGet::new(vec![response(302, Some("/next")), response(200, None)]);
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let result = fetch_following(
        &getter,
        &policy,
        Some(&|url| url.starts_with("https://in.example/")),
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .expect("allowed redirect");
    assert_eq!(result.final_url, "https://in.example/next");
    assert_eq!(result.requests_made, 2);
    assert_eq!(result.response.status, 200);
    assert_eq!(
        getter.seen(),
        ["https://in.example/start", "https://in.example/next"]
    );
}

#[tokio::test]
async fn refuses_private_redirect_before_second_request() {
    let getter = FakeGet::new(vec![response(302, Some("http://127.0.0.1/private"))]);
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let error = fetch_following(
        &getter,
        &policy,
        None,
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .err()
    .expect("private redirect must fail");
    assert!(matches!(error, FetchError::SsrfRedirectBlocked(_)));
    assert_eq!(getter.seen(), ["https://in.example/start"]);
}

#[tokio::test]
async fn public_web_rejects_noncanonical_redirect_before_second_request() {
    let getter = FakeGet::new(vec![response(302, Some("HTTP://0x08080808/"))]);
    let policy = SafetyPolicy::public_web(PublicDns);
    let error = fetch_following(
        &getter,
        &policy,
        None,
        "https://public.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .err()
    .expect("noncanonical literal redirect must fail");
    assert_eq!(
        error,
        FetchError::SsrfRedirectBlocked("noncanonical_ip:0x08080808".into())
    );
    assert_eq!(getter.seen(), ["https://public.example/start"]);

    let getter = FakeGet::new(vec![]);
    let error = fetch_following(
        &getter,
        &policy,
        None,
        "http://0x08080808/",
        &[],
        Duration::from_secs(5),
        0,
    )
    .await
    .err()
    .expect("noncanonical initial URL must fail");
    assert_eq!(
        error,
        FetchError::SsrfBlocked("noncanonical_ip:0x08080808".into())
    );
    assert!(getter.seen().is_empty());
}

#[tokio::test]
async fn public_policy_rejects_direct_private_mode_client() {
    if support::run_engagement_case_in_child_if_public(
        "public_policy_rejects_direct_private_mode_client",
    ) {
        return;
    }
    let client = WreqHttpGet::with_private_addresses("safari", true).unwrap();
    let policy = SafetyPolicy::public_web(PublicDns);
    let error = fetch_following(
        &client,
        &policy,
        None,
        "http://internal.example.invalid/",
        &[],
        Duration::from_secs(1),
        0,
    )
    .await
    .err()
    .expect("unsafe public policy/client composition must fail");
    assert_eq!(
        error,
        FetchError::SsrfBlocked("public_web_transport_unvalidated".into())
    );
    assert_eq!(client.requests_made(), 0);
}

#[tokio::test]
async fn refuses_out_of_scope_redirect_before_second_request() {
    let getter = FakeGet::new(vec![response(302, Some("https://other.example/"))]);
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let error = fetch_following(
        &getter,
        &policy,
        Some(&|url| url.starts_with("https://in.example/")),
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .err()
    .expect("scope redirect must fail");
    assert_eq!(
        error,
        FetchError::OutOfScopeRedirect("https://other.example/".into())
    );
    assert_eq!(getter.seen(), ["https://in.example/start"]);
}

#[tokio::test]
async fn rejects_url_parser_disagreement_before_network_access() {
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let getter = FakeGet::new(vec![]);
    let error = fetch_following(
        &getter,
        &policy,
        None,
        "http://127.0.0.1\\@example.com/",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .err()
    .expect("actual private host must fail");
    assert!(matches!(error, FetchError::SsrfBlocked(_)));
    assert!(getter.seen().is_empty());

    let getter = FakeGet::new(vec![response(302, Some("http://127.0.0.1\\@example.com/"))]);
    let error = fetch_following(
        &getter,
        &policy,
        None,
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .err()
    .expect("actual private redirect host must fail");
    assert!(matches!(error, FetchError::SsrfRedirectBlocked(_)));
    assert_eq!(getter.seen(), ["https://in.example/start"]);
}

#[tokio::test]
async fn redirect_limit_and_missing_location_match_python_transport() {
    let policy = SafetyPolicy::new(PublicDns, false, false);
    let getter = FakeGet::new(vec![response(302, Some("/next"))]);
    let error = fetch_following(
        &getter,
        &policy,
        None,
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        0,
    )
    .await
    .err()
    .expect("limit must fail");
    assert_eq!(error, FetchError::TooManyRedirects);
    assert_eq!(getter.seen(), ["https://in.example/start"]);

    let getter = FakeGet::new(vec![response(302, None)]);
    let result = fetch_following(
        &getter,
        &policy,
        None,
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .expect("redirect without location is a response");
    assert_eq!(result.response.status, 302);
    assert_eq!(result.requests_made, 1);

    let getter = FakeGet::new(vec![response(302, Some(""))]);
    let result = fetch_following(
        &getter,
        &policy,
        None,
        "https://in.example/start",
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .expect("redirect with empty location is a response");
    assert_eq!(result.response.status, 302);
    assert_eq!(result.requests_made, 1);
}

#[test]
fn browser_profile_names_are_explicit() {
    assert!(WreqHttpGet::new("safari").is_ok());
    assert!(WreqHttpGet::new("unknown").is_err());
}

#[tokio::test]
async fn wreq_client_follows_checked_loopback_redirect_and_keeps_cookie() {
    if support::run_engagement_case_in_child_if_public(
        "wreq_client_follows_checked_loopback_redirect_and_keeps_cookie",
    ) {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback server");
    let address = listener.local_addr().expect("local address");
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for index in 0..2 {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut request = Vec::new();
            loop {
                let mut chunk = [0u8; 4096];
                let read = stream.read(&mut chunk).await.expect("read request");
                assert!(read > 0, "request closed before headers");
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    break;
                }
            }
            requests.push(String::from_utf8(request).expect("HTTP request"));
            let response: &[u8] = if index == 0 {
                b"HTTP/1.1 302 Found\r\nLocation: /next\r\nSet-Cookie: visit=1; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone"
            };
            stream.write_all(response).await.expect("write response");
        }
        requests
    });
    let client =
        WreqHttpGet::with_private_addresses("safari", true).expect("browser profile client");
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let base = format!("http://{address}");
    let start = format!("{base}/start");
    let result = fetch_following(
        &client,
        &policy,
        Some(&|url| url.starts_with(&format!("{base}/"))),
        &start,
        &[],
        Duration::from_secs(5),
        10,
    )
    .await
    .expect("loopback redirect");
    assert_eq!(result.final_url, format!("{base}/next"));
    assert_eq!(result.response.body, "done");
    let requests = server.await.expect("server task");
    assert!(requests[0].starts_with("GET /start HTTP/1.1"));
    assert!(requests[1].starts_with("GET /next HTTP/1.1"));
    assert!(requests[1].to_ascii_lowercase().contains("cookie: visit=1"));
}

#[tokio::test]
async fn unmanaged_wreq_resolver_rejects_private_address_at_connect_time() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind private address");
    let port = listener.local_addr().expect("local address").port();
    let client =
        WreqHttpGet::with_private_addresses("safari", false).expect("browser profile client");
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let error = fetch_following(
        &client,
        &policy,
        None,
        &format!("http://localhost:{port}/"),
        &[],
        Duration::from_secs(3),
        0,
    )
    .await
    .err()
    .expect("private address must fail");
    let FetchError::Network(_) = error else {
        panic!("expected DNS rejection, got {error:?}");
    };
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "unmanaged client connected to loopback"
    );
}

#[tokio::test]
async fn unmanaged_wreq_client_rejects_private_literal_without_dns() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind private address");
    let address = listener.local_addr().expect("local address");
    let client =
        WreqHttpGet::with_private_addresses("safari", false).expect("browser profile client");
    let error = client
        .get(&format!("http://{address}/"), &[], Duration::from_secs(3))
        .await
        .err()
        .expect("private literal must fail");
    let expected = if public_web_session() {
        "ip_blocked:127.0.0.1"
    } else {
        "literal address is private or reserved"
    };
    assert_eq!(error, expected);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}
