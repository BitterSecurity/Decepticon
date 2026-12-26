//! HTTP fetching inside an admitted OpenShell sandbox.

use std::future::Future;
use std::net::ToSocketAddrs;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http_body_util::BodyExt;
use serde::Deserialize;
use wreq::dns::{Addrs, Name, Resolve, Resolving};
use wreq::redirect::Policy as RedirectPolicy;
use wreq_util::{Emulation, Platform, Profile};

use crate::public_dns::{DohClient, select_public_system_address};
use crate::safety::{
    DnsResolver, SafetyPolicy, SystemResolver, allow_private_default, force_http_1_1, ip_blocked,
    is_redirect, kernel_enforced, location_of, public_web_session, resolve_redirect,
};

// Bound decoded HTTP entity bytes before UTF-8 conversion and downstream parsing.
// Eight MiB accommodates large HTML/API documents without unbounded buffering.
const RESPONSE_BODY_LIMIT: usize = 8 * 1024 * 1024;
const RESPONSE_BODY_TOO_LARGE: &str = "response_body_too_large";

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub raw_content: Vec<u8>,
    pub cookies: Vec<(String, String)>,
}

pub struct FetchOutcome {
    pub response: HttpResponse,
    pub final_url: String,
    pub requests_made: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FetchError {
    InvalidUrl(String),
    OutOfScope(String),
    OutOfScopeRedirect(String),
    SsrfBlocked(String),
    SsrfRedirectBlocked(String),
    InvalidRedirect(String),
    Network(String),
    TooManyRedirects,
}

pub(crate) fn error_text(error: FetchError) -> String {
    match error {
        FetchError::OutOfScope(url) => format!("roe_out_of_scope:{url}"),
        FetchError::OutOfScopeRedirect(url) => format!("roe_redirect_blocked:{url}"),
        FetchError::SsrfBlocked(reason) => format!("ssrf_blocked:{reason}"),
        FetchError::SsrfRedirectBlocked(reason) => format!("ssrf_redirect_blocked:{reason}"),
        FetchError::InvalidUrl(reason) => format!("invalid_url:{reason}"),
        FetchError::InvalidRedirect(reason) => format!("invalid_redirect:{reason}"),
        FetchError::Network(reason) => reason,
        FetchError::TooManyRedirects => "too_many_redirects".to_owned(),
    }
}

pub trait HttpGet {
    /// True only when DNS validation is tied to the address used for this connection.
    fn public_web_dns_guarded(&self) -> bool {
        false
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>>;
}

pub async fn fetch_following<G: HttpGet, R: DnsResolver>(
    getter: &G,
    policy: &SafetyPolicy<R>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
    url: &str,
    headers: &[(String, String)],
    timeout: Duration,
    max_redirects: usize,
) -> Result<FetchOutcome, FetchError> {
    if policy.is_public_web() {
        check_url(policy, None, url, false)?;
        if !getter.public_web_dns_guarded() {
            return Err(FetchError::SsrfBlocked(
                "public_web_transport_unvalidated".to_owned(),
            ));
        }
    }
    let mut current = canonical_url(url)?;
    check_url(policy, scope_check, &current, false)?;
    for request_index in 0..=max_redirects {
        let response = getter
            .get(&current, headers, timeout)
            .await
            .map_err(FetchError::Network)?;
        if is_redirect(response.status)
            && let Some(location) =
                location_of(&response.headers).filter(|location| !location.is_empty())
        {
            if policy.is_public_web() && location.starts_with("//") {
                let scheme = url::Url::parse(&current)
                    .map_err(|error| FetchError::InvalidUrl(error.to_string()))?;
                check_url(
                    policy,
                    None,
                    &format!("{}:{location}", scheme.scheme()),
                    true,
                )?;
            } else if policy.is_public_web() && url::Url::parse(location).is_ok() {
                check_url(policy, None, location, true)?;
            }
            let next = resolve_redirect(&current, location)
                .map_err(|error| FetchError::InvalidRedirect(error.to_string()))?;
            let next = canonical_url(&next)?;
            check_url(policy, scope_check, &next, true)?;
            current = next;
            continue;
        }
        return Ok(FetchOutcome {
            response,
            final_url: current,
            requests_made: request_index + 1,
        });
    }
    Err(FetchError::TooManyRedirects)
}

pub(crate) fn canonical_url(url: &str) -> Result<String, FetchError> {
    url::Url::parse(url)
        .map(|parsed| parsed.to_string())
        .map_err(|error| FetchError::InvalidUrl(error.to_string()))
}

pub(crate) fn check_url<R: DnsResolver>(
    policy: &SafetyPolicy<R>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
    url: &str,
    redirect: bool,
) -> Result<(), FetchError> {
    if scope_check.is_some_and(|check| !check(url)) {
        return Err(if redirect {
            FetchError::OutOfScopeRedirect(url.to_owned())
        } else {
            FetchError::OutOfScope(url.to_owned())
        });
    }
    let (allowed, reason) = policy.classify_url(url);
    if !allowed {
        return Err(if redirect {
            FetchError::SsrfRedirectBlocked(reason)
        } else {
            FetchError::SsrfBlocked(reason)
        });
    }
    Ok(())
}

pub struct WreqHttpGet {
    client: wreq::Client,
    jar: Arc<wreq::cookie::Jar>,
    requests_made: AtomicUsize,
    allow_private: bool,
    public_web: bool,
    response_body_limit: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BrowserCookie {
    pub name: String,
    pub value: String,
    pub domain: Option<String>,
    #[serde(default, rename = "hostOnly")]
    pub host_only: Option<bool>,
    pub path: Option<String>,
    #[serde(default)]
    pub secure: Option<bool>,
}

struct GuardedResolver {
    mode: ResolutionMode,
}

#[derive(Clone)]
enum ResolutionMode {
    PrivateAllowed,
    SystemChecked,
    PublicSystem,
    PublicDoh(DohClient),
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let mode = self.mode.clone();
        Box::pin(async move {
            let addresses = match mode {
                ResolutionMode::PublicDoh(client) => {
                    vec![client.resolve(&host).await.map_err(std::io::Error::other)?]
                }
                mode => {
                    let addresses = tokio::task::spawn_blocking(move || {
                        (host.as_str(), 0)
                            .to_socket_addrs()
                            .map(|addresses| addresses.collect::<Vec<_>>())
                    })
                    .await
                    .map_err(std::io::Error::other)??;
                    match mode {
                        ResolutionMode::PrivateAllowed => addresses,
                        ResolutionMode::SystemChecked => {
                            if addresses.iter().any(|address| ip_blocked(address.ip())) {
                                return Err(std::io::Error::other(
                                    "resolved address is private or reserved",
                                )
                                .into());
                            }
                            addresses
                        }
                        ResolutionMode::PublicSystem => vec![
                            select_public_system_address(addresses)
                                .map_err(std::io::Error::other)?,
                        ],
                        ResolutionMode::PublicDoh(_) => unreachable!(),
                    }
                }
            };
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

impl WreqHttpGet {
    pub fn new(impersonate: &str) -> Result<Self, String> {
        Self::with_private_addresses(impersonate, allow_private_default())
    }

    pub fn with_private_addresses(impersonate: &str, allow_private: bool) -> Result<Self, String> {
        let public_web = public_web_session();
        let allow_private = allow_private && !public_web;
        let mode = if public_web {
            if kernel_enforced() {
                ResolutionMode::PublicDoh(DohClient::new()?)
            } else {
                ResolutionMode::PublicSystem
            }
        } else if allow_private {
            ResolutionMode::PrivateAllowed
        } else {
            ResolutionMode::SystemChecked
        };
        let (profile, platform) = match impersonate {
            "safari" => (Profile::Safari26_4, Platform::MacOS),
            "safari_ios" => (Profile::SafariIos26_2, Platform::IOS),
            "chrome" => (Profile::Chrome149, Platform::Windows),
            "chrome_android" => (Profile::Chrome149, Platform::Android),
            "edge" => (Profile::Edge148, Platform::Windows),
            "firefox" => (Profile::Firefox151, Platform::Windows),
            _ => return Err(format!("unsupported browser profile: {impersonate}")),
        };
        let emulation = Emulation::builder()
            .profile(profile)
            .platform(platform)
            .build();
        let jar = Arc::new(wreq::cookie::Jar::default());
        let mut builder = wreq::Client::builder()
            .emulation(emulation)
            .cookie_provider(Arc::clone(&jar))
            .redirect(RedirectPolicy::none())
            .dns_resolver(GuardedResolver { mode });
        if !allow_private {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            jar,
            requests_made: AtomicUsize::new(0),
            allow_private,
            public_web,
            response_body_limit: RESPONSE_BODY_LIMIT,
        })
    }

    pub fn requests_made(&self) -> usize {
        self.requests_made.load(Ordering::Relaxed)
    }

    pub fn inject_cookies(&self, origin_url: &str, cookies: &[BrowserCookie]) -> usize {
        let Ok(origin) = url::Url::parse(origin_url) else {
            return 0;
        };
        let Some(host) = origin.host_str() else {
            return 0;
        };
        let mut added = 0;
        for source in cookies {
            if source.name.is_empty() {
                continue;
            }
            let host_prefix = source.name.starts_with("__Host-");
            let secure = source.secure.unwrap_or(false)
                || host_prefix
                || source.name.starts_with("__Secure-");
            if secure && origin.scheme() != "https" {
                continue;
            }
            let domain = source.domain.as_deref().filter(|value| !value.is_empty());
            if source.host_only.is_some()
                && (domain.is_none()
                    || source.secure.is_none()
                    || source
                        .path
                        .as_deref()
                        .is_none_or(|path| !path.starts_with('/')))
            {
                continue;
            }
            let host_only = source
                .host_only
                .unwrap_or_else(|| domain.is_none_or(|value| !value.starts_with('.')));
            if !host_only && domain.is_none() {
                continue;
            }
            if let Some(domain) = domain {
                if domain.starts_with("..") {
                    continue;
                }
                let domain = domain.trim_start_matches('.').to_ascii_lowercase();
                let host = host.to_ascii_lowercase();
                if domain.is_empty() || domain.ends_with('.') || host_prefix && !host_only {
                    continue;
                }
                if host_only && host != domain
                    || !host_only
                        && host != domain
                        && (!host.ends_with(&format!(".{domain}"))
                            || psl::domain_str(&domain).is_none())
                {
                    continue;
                }
            }
            if host_prefix
                && source
                    .path
                    .as_deref()
                    .is_some_and(|path| !path.is_empty() && path != "/")
            {
                continue;
            }
            let mut cookie = cookie::Cookie::new(source.name.clone(), source.value.clone());
            if let Some(domain) = domain.filter(|_| !host_only) {
                cookie.set_domain(domain.to_owned());
            }
            cookie.set_path(
                source
                    .path
                    .as_deref()
                    .filter(|path| !path.is_empty())
                    .unwrap_or("/")
                    .to_owned(),
            );
            cookie.set_secure(secure);
            self.jar.add(cookie, origin_url);
            added += 1;
        }
        added
    }
}

impl HttpGet for WreqHttpGet {
    fn public_web_dns_guarded(&self) -> bool {
        self.public_web
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            if public_web_session() && !self.public_web {
                return Err("public_web_transport_unvalidated".to_owned());
            }
            if self.public_web {
                let (allowed, reason) = SafetyPolicy::public_web(SystemResolver).classify_url(url);
                if !allowed {
                    return Err(reason);
                }
            }
            let parsed = url::Url::parse(url).map_err(|error| error.to_string())?;
            if !self.allow_private
                && match parsed.host() {
                    Some(url::Host::Ipv4(ip)) => ip_blocked(ip.into()),
                    Some(url::Host::Ipv6(ip)) => ip_blocked(ip.into()),
                    _ => false,
                }
            {
                return Err("literal address is private or reserved".into());
            }
            let mut request = self.client.get(url).timeout(timeout);
            if force_http_1_1(url) {
                request = request.version(wreq::Version::HTTP_11);
            }
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let mut response = request.send().await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                })
                .collect();
            let cookies = response
                .cookies()
                .map(|cookie| (cookie.name().to_owned(), cookie.value().to_owned()))
                .collect();
            let mut raw_content = Vec::new();
            // Response frames have already passed through wreq's content decoders.
            // Neither Content-Length nor the compressed wire size is a safe budget.
            while let Some(frame) = response.frame().await {
                let frame = frame.map_err(|error| error.to_string())?;
                let Ok(chunk) = frame.into_data() else {
                    continue;
                };
                if chunk.len() > self.response_body_limit - raw_content.len() {
                    // Do not drain an oversized (possibly unending) body for reuse.
                    response.forbid_recycle();
                    return Err(RESPONSE_BODY_TOO_LARGE.to_owned());
                }
                raw_content.extend_from_slice(&chunk);
            }
            let body = String::from_utf8_lossy(&raw_content).into_owned();
            self.requests_made.fetch_add(1, Ordering::Relaxed);
            Ok(HttpResponse {
                status,
                headers,
                body,
                raw_content,
                cookies,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BrowserCookie, FetchError, GuardedResolver, HttpGet, Name, RESPONSE_BODY_TOO_LARGE,
        ResolutionMode, Resolve, WreqHttpGet, error_text, fetch_following,
    };
    use crate::safety::{SafetyPolicy, SystemResolver, public_web_session};
    use std::process::Command;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn run_body_case_in_child_if_public(name: &str) -> bool {
        if !public_web_session() {
            return false;
        }
        let output = Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", &format!("transport::tests::{name}")])
            .env("DECEPTICON_OPEN_WEB_SESSION", "0")
            .output()
            .expect("run engagement transport case");
        assert!(
            output.status.success(),
            "{name}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    async fn body_server(
        response: Vec<u8>,
        wait_for_disconnect: bool,
    ) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind body fixture");
        let address = listener.local_addr().expect("body fixture address");
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept body fixture");
            let mut request = Vec::new();
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let mut buffer = [0; 1024];
                let read = stream
                    .read(&mut buffer)
                    .await
                    .expect("read fixture request");
                assert!(read > 0, "request closed before headers");
                request.extend_from_slice(&buffer[..read]);
            }
            stream
                .write_all(&response)
                .await
                .expect("write body fixture");
            if wait_for_disconnect {
                let mut buffer = [0; 1];
                match stream.read(&mut buffer).await {
                    Ok(0) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                        ) => {}
                    result => panic!("oversized response connection was reused: {result:?}"),
                }
            }
            String::from_utf8(request).expect("fixture request headers")
        });
        (format!("http://{address}/"), task)
    }

    async fn finish_body_server(server: JoinHandle<String>) -> String {
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("body fixture must not wait for draining")
            .expect("body fixture task")
    }

    fn body_client(limit: usize) -> WreqHttpGet {
        let mut client =
            WreqHttpGet::with_private_addresses("safari", true).expect("body fixture client");
        // Per-client and private to this module: no environment races or public configuration.
        client.response_body_limit = limit;
        client
    }

    #[tokio::test]
    async fn response_body_budget_rejects_missing_and_lying_lengths_without_draining() {
        if run_body_case_in_child_if_public(
            "response_body_budget_rejects_missing_and_lying_lengths_without_draining",
        ) {
            return;
        }
        for length in ["", "Content-Length: 1000000\r\n"] {
            let response = format!(
                "HTTP/1.1 200 OK\r\n{length}Connection: close\r\n\r\n{}",
                "sensitive-body-".repeat(5)
            );
            let (url, server) = body_server(response.into_bytes(), true).await;
            let client = body_client(64);
            let error = tokio::time::timeout(
                Duration::from_secs(2),
                fetch_following(
                    &client,
                    &SafetyPolicy::new(SystemResolver, true, false),
                    None,
                    &url,
                    &[],
                    Duration::from_secs(5),
                    0,
                ),
            )
            .await
            .expect("overflow must fail without waiting for EOF")
            .err()
            .expect("oversized body must fail");
            assert_eq!(
                error,
                FetchError::Network(RESPONSE_BODY_TOO_LARGE.to_owned())
            );
            assert_eq!(error_text(error), "response_body_too_large");
            assert_eq!(client.requests_made(), 0);
            finish_body_server(server).await;
        }
    }

    #[tokio::test]
    async fn response_body_budget_rejects_unfinished_chunked_body() {
        if run_body_case_in_child_if_public("response_body_budget_rejects_unfinished_chunked_body")
        {
            return;
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\n{}\r\n20\r\n{}\r\n1\r\nx\r\n",
            "a".repeat(32),
            "b".repeat(32)
        );
        let (url, server) = body_server(response.into_bytes(), true).await;
        let client = body_client(64);
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            client.get(&url, &[], Duration::from_secs(5)),
        )
        .await
        .expect("overflow must not wait for the final chunk")
        .err()
        .expect("65 decoded bytes exceed the 64-byte budget");
        assert_eq!(error, RESPONSE_BODY_TOO_LARGE);
        finish_body_server(server).await;
    }

    #[tokio::test]
    async fn response_body_budget_preserves_multibyte_boundaries_and_empty_body() {
        if run_body_case_in_child_if_public(
            "response_body_budget_preserves_multibyte_boundaries_and_empty_body",
        ) {
            return;
        }
        // Split both UTF-8 code points between HTTP chunks.
        let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n\xc3\r\n3\r\n\xa9\xf0\x9f\r\n2\r\n\x92\xa1\r\n0\r\n\r\n";
        for limit in [6, 5] {
            let (url, server) = body_server(response.to_vec(), false).await;
            let client = body_client(limit);
            let result = client.get(&url, &[], Duration::from_secs(2)).await;
            if limit == 6 {
                let response = result.expect("exact byte boundary must succeed");
                assert_eq!(response.body, "é💡");
                assert_eq!(response.raw_content, "é💡".as_bytes());
                assert_eq!(client.requests_made(), 1);
            } else {
                assert_eq!(
                    result.err().expect("budget counts bytes, not characters"),
                    RESPONSE_BODY_TOO_LARGE
                );
            }
            finish_body_server(server).await;
        }
        let (url, server) = body_server(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec(), false).await;
        let response = body_client(0)
            .get(&url, &[], Duration::from_secs(2))
            .await
            .expect("empty response fits a zero-byte budget");
        assert!(response.raw_content.is_empty());
        assert!(response.body.is_empty());
        finish_body_server(server).await;
    }

    #[tokio::test]
    async fn response_body_budget_preserves_lossy_text_headers_cookies_and_user_agent() {
        if run_body_case_in_child_if_public(
            "response_body_budget_preserves_lossy_text_headers_cookies_and_user_agent",
        ) {
            return;
        }
        let (url, server) = body_server(
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nX-Fixture: present\r\nSet-Cookie: fixture=kept; Path=/\r\nConnection: close\r\n\r\na\xffz".to_vec(),
            false,
        )
        .await;
        let client = body_client(3);
        let response = client
            .get(
                &url,
                &[("User-Agent".into(), "fixture-agent".into())],
                Duration::from_secs(2),
            )
            .await
            .expect("lossy conversion retains existing representation");
        assert_eq!(response.status, 200);
        assert_eq!(response.raw_content, b"a\xffz");
        assert_eq!(response.body, "a\u{fffd}z");
        assert!(
            response
                .headers
                .iter()
                .any(|(name, value)| name == "x-fixture" && value == "present")
        );
        assert_eq!(response.cookies, [("fixture".into(), "kept".into())]);
        assert_eq!(client.jar.matches(&url).count(), 1);
        let request = finish_body_server(server).await;
        assert!(
            request
                .to_ascii_lowercase()
                .contains("user-agent: fixture-agent\r\n")
        );
    }

    #[tokio::test]
    async fn response_body_budget_counts_decompressed_gzip_deflate_and_brotli_bytes() {
        if run_body_case_in_child_if_public(
            "response_body_budget_counts_decompressed_gzip_deflate_and_brotli_bytes",
        ) {
            return;
        }
        // Frozen encodings of 512 ASCII 'a' bytes; each wire body is below 64 bytes.
        let encodings: &[(&str, &[u8])] = &[
            (
                "gzip",
                &[
                    31, 139, 8, 0, 0, 0, 0, 0, 0, 10, 75, 28, 5, 35, 26, 0, 0, 81, 112, 81, 249, 0,
                    2, 0, 0,
                ],
            ),
            (
                "deflate",
                &[120, 156, 75, 28, 5, 35, 26, 0, 0, 110, 94, 194, 1],
            ),
            ("br", &[27, 255, 1, 0, 36, 194, 130, 177, 64, 114, 1]),
        ];
        for &(encoding, encoded) in encodings {
            for limit in [64, 512] {
                let mut response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Encoding: {encoding}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    encoded.len()
                )
                .into_bytes();
                response.extend_from_slice(encoded);
                let (url, server) = body_server(response, false).await;
                let client = body_client(limit);
                let result = client.get(&url, &[], Duration::from_secs(2)).await;
                if limit == 512 {
                    let response = result.expect("decoded body fits exactly");
                    assert_eq!(response.raw_content, vec![b'a'; 512], "{encoding}");
                    assert_eq!(response.body, "a".repeat(512), "{encoding}");
                } else {
                    assert_eq!(
                        result.err().expect("compressed expansion must fail"),
                        RESPONSE_BODY_TOO_LARGE,
                        "{encoding}"
                    );
                    assert_eq!(client.requests_made(), 0);
                }
                finish_body_server(server).await;
            }
        }
    }

    #[tokio::test]
    async fn response_body_budget_preserves_body_read_timeout() {
        if run_body_case_in_child_if_public("response_body_budget_preserves_body_read_timeout") {
            return;
        }
        let (url, server) = body_server(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx".to_vec(),
            true,
        )
        .await;
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            body_client(64).get(&url, &[], Duration::from_millis(100)),
        )
        .await
        .expect("request timeout must still cover body streaming");
        let error = result.err().expect("unfinished body must time out");
        assert_ne!(error, RESPONSE_BODY_TOO_LARGE);
        finish_body_server(server).await;
    }

    #[test]
    fn public_marker_rejects_a_client_cached_in_private_mode() {
        if std::env::var("DECEPTICON_STALE_CLIENT_PROBE").as_deref() == Ok("1") {
            let client = WreqHttpGet::with_private_addresses("safari", true).unwrap();
            // This isolated child runs one test and creates no runtime threads before the switch.
            unsafe { std::env::set_var("DECEPTICON_OPEN_WEB_SESSION", "1") };
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let error = runtime
                .block_on(client.get("http://127.0.0.1/", &[], Duration::from_secs(1)))
                .err()
                .expect("stale client must fail");
            assert_eq!(error, "public_web_transport_unvalidated");
            assert_eq!(client.requests_made(), 0);
            return;
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "transport::tests::public_marker_rejects_a_client_cached_in_private_mode",
            ])
            .env("DECEPTICON_STALE_CLIENT_PROBE", "1")
            .env("DECEPTICON_OPEN_WEB_SESSION", "0")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn unmanaged_resolver_rejects_loopback_dns_answer() {
        let error = GuardedResolver {
            mode: ResolutionMode::SystemChecked,
        }
        .resolve(Name::from("localhost"))
        .await
        .err()
        .expect("loopback DNS answer must be rejected");
        assert_eq!(error.to_string(), "resolved address is private or reserved");
    }

    #[test]
    fn browser_cookie_prefixes_keep_secure_host_scope() {
        let client = WreqHttpGet::new("chrome").expect("browser profile");
        let cookies: Vec<BrowserCookie> = serde_json::from_value(serde_json::json!([
            {"name": "__Host-clearance", "value": "host", "domain": "example.com"},
            {"name": "__Secure-token", "value": "secure", "domain": ".example.com"}
        ]))
        .expect("browser cookies without path or secure fields");
        assert_eq!(
            client.inject_cookies("https://example.com/products/item", &cookies),
            2
        );
        let stored: Vec<_> = client.jar.get_all().collect();
        let host = stored
            .iter()
            .find(|cookie| cookie.name() == "__Host-clearance")
            .expect("host cookie");
        assert!(host.secure());
        assert_eq!(host.path(), Some("/"));
        assert_eq!(host.domain(), None);
        let secure = stored
            .iter()
            .find(|cookie| cookie.name() == "__Secure-token")
            .expect("secure cookie");
        assert!(secure.secure());
        assert_eq!(secure.path(), Some("/"));

        let http_client = WreqHttpGet::new("chrome").expect("browser profile");
        assert_eq!(
            http_client.inject_cookies("http://example.com/", &cookies),
            0
        );
        assert_eq!(http_client.jar.get_all().count(), 0);

        let subdomain_client = WreqHttpGet::new("chrome").expect("browser profile");
        assert_eq!(
            subdomain_client.inject_cookies("https://sub.example.com/", &cookies[..1]),
            0
        );
    }

    #[test]
    fn browser_cookie_scope_path_and_secure_survive_injection() {
        let client = WreqHttpGet::new("chrome").expect("browser profile");
        let cookies: Vec<BrowserCookie> = serde_json::from_value(serde_json::json!([
            {"name": "host", "value": "one", "domain": "shop.example.com",
             "hostOnly": true, "path": "/account", "secure": true},
            {"name": "shared", "value": "two", "domain": ".example.com",
             "hostOnly": false, "path": "/cart", "secure": false},
            {"name": "foreign", "value": "bad", "domain": "other.example.com",
             "hostOnly": true, "path": "/", "secure": false},
            {"name": "__Host-invalid", "value": "bad", "domain": ".example.com",
             "hostOnly": false, "path": "/", "secure": true},
            {"name": "partial-path", "value": "bad", "domain": "shop.example.com",
             "hostOnly": true, "secure": true},
            {"name": "partial-secure", "value": "bad", "domain": "shop.example.com",
             "hostOnly": true, "path": "/"},
            {"name": "malformed-domain", "value": "bad", "domain": "..shop.example.com",
             "hostOnly": true, "path": "/", "secure": false}
        ]))
        .expect("browser cookies");
        assert_eq!(
            client.inject_cookies("https://shop.example.com/", &cookies),
            2
        );
        let stored: Vec<_> = client.jar.get_all().collect();
        let host = stored
            .iter()
            .find(|cookie| cookie.name() == "host")
            .unwrap();
        assert_eq!(host.domain(), None);
        assert_eq!(host.path(), Some("/account"));
        assert!(host.secure());
        let shared = stored
            .iter()
            .find(|cookie| cookie.name() == "shared")
            .unwrap();
        assert_eq!(shared.domain(), Some("example.com"));
        assert_eq!(shared.path(), Some("/cart"));
        assert!(!shared.secure());
        assert_eq!(
            client
                .jar
                .matches("https://shop.example.com/account")
                .count(),
            1
        );
        assert_eq!(
            client
                .jar
                .matches("http://shop.example.com/account")
                .count(),
            0
        );
        assert_eq!(
            client
                .jar
                .matches("https://sub.shop.example.com/account")
                .count(),
            0
        );
        assert_eq!(
            client.jar.matches("https://sub.example.com/cart").count(),
            1
        );
        assert_eq!(
            client
                .jar
                .matches("https://sub.example.com/account")
                .count(),
            0
        );
    }

    #[test]
    fn browser_cookie_rejects_public_suffix_domain() {
        let client = WreqHttpGet::new("chrome").expect("browser profile");
        let cookies: Vec<BrowserCookie> = serde_json::from_value(serde_json::json!([
            {"name": "public-suffix", "value": "bad", "domain": ".co.uk",
             "hostOnly": false, "path": "/", "secure": false}
        ]))
        .expect("browser cookies");
        assert_eq!(client.inject_cookies("https://shop.co.uk/", &cookies), 0);
        assert_eq!(client.jar.get_all().count(), 0);
    }
}
