//! Requests as Go's default HTTP client sends them, with its error messages.

use std::error::Error as StdError;
use std::io::{self, Read as _};
use std::net::ToSocketAddrs as _;
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Method, NoProxy, Proxy, Url};

use super::goaddr::parse_addr;
use super::gourl::GoUrl;
use crate::internal::platform::go::{Context, Error, ErrorKind, errno_text, getenv, quote};

const USER_AGENT: &str = "Go-http-client/1.1";
const HEADER_TIMEOUT: &str =
    "context deadline exceeded (Client.Timeout exceeded while awaiting headers)";
const BODY_TIMEOUT: &str =
    "context deadline exceeded (Client.Timeout or context cancellation while reading body)";
/// What a gzip stream may need beyond its content.
const GZIP_OVERHEAD: usize = 64 * 1024;

/// Go's `http.Client` with its `Timeout`, which covers a whole request.
#[derive(Debug, Clone, Default)]
pub struct HttpClient {
    timeout: Option<Duration>,
}

pub(super) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// `{what} returned HTTP {status}` unless the status is 200.
    pub fn require_ok(&self, what: &str) -> Result<(), Error> {
        if self.status == 200 {
            return Ok(());
        }
        let status = self.status;
        Err(Error::new(format!("{what} returned HTTP {status}")))
    }
}

/// A failed request, apart from a URL that never became one.
pub(super) enum Failure {
    Url(Error),
    Transport(Error),
}

impl Failure {
    /// Prefixes only a transport failure, as the Go callers do.
    pub fn named(self, what: &str) -> Error {
        match self {
            Self::Url(error) => error,
            Self::Transport(error) => error.wrap(what),
        }
    }

    pub fn plain(self) -> Error {
        match self {
            Self::Url(error) | Self::Transport(error) => error,
        }
    }
}

impl HttpClient {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
        }
    }

    pub(super) fn get(&self, ctx: &Context, url: &str, limit: usize) -> Result<Response, Failure> {
        self.send(ctx, Method::GET, url, None, limit)
    }

    pub(super) fn post(
        &self,
        ctx: &Context,
        url: &str,
        json: Option<&str>,
        limit: usize,
    ) -> Result<Response, Failure> {
        self.send(ctx, Method::POST, url, json, limit)
    }

    /// Reads at most `limit` bytes of the body.
    fn send(
        &self,
        ctx: &Context,
        method: Method,
        url: &str,
        json: Option<&str>,
        limit: usize,
    ) -> Result<Response, Failure> {
        let parsed = GoUrl::parse(url).map_err(|cause| Failure::Url(Error::new(cause)))?;
        let verb = if method == Method::GET { "Get" } else { "Post" };
        let named = |shown: &str, error: &Error| {
            Failure::Transport(error.wrap(format!("{verb} {}", quote(shown))))
        };
        let url = checked_url(url, &parsed).map_err(|error| named(url, &error))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| named(url.as_str(), &Error::new(errno_text(&error))))?;
        let exchange = async {
            tokio::select! {
                biased;
                error = ctx.done() => Err(error),
                response = self.exchange(method, url.clone(), json, limit) => response,
            }
        };
        runtime
            .block_on(exchange)
            .map_err(|error| named(url.as_str(), &error))
    }

    async fn exchange(
        &self,
        method: Method,
        url: Url,
        json: Option<&str>,
        limit: usize,
    ) -> Result<Response, Error> {
        let empty_post = method == Method::POST && json.is_none();
        let mut request = client(&url, self.timeout)?
            .request(method, url.clone())
            .header(ACCEPT_ENCODING, "gzip");
        if let Some(json) = json {
            request = request
                .header(CONTENT_TYPE, "application/json")
                .body(json.to_owned());
        }
        if empty_post {
            request = request.header(CONTENT_LENGTH, "0");
        }
        let sent = request.send().await;
        let mut response = sent.map_err(|error| transport_error(&error, &url, HEADER_TIMEOUT))?;
        let coding = response.headers().get(CONTENT_ENCODING);
        let gzip = coding.is_some_and(|coding| coding.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while body.len() < limit + if gzip { GZIP_OVERHEAD } else { 0 } {
            let chunk = response.chunk().await;
            match chunk.map_err(|error| transport_error(&error, &url, BODY_TIMEOUT))? {
                Some(chunk) => body.extend_from_slice(&chunk),
                None => break,
            }
        }
        if gzip {
            body = gunzip(&body, limit)?;
        }
        body.truncate(limit);
        Ok(Response { status, body })
    }
}

fn gunzip(body: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut plain = Vec::new();
    flate2::read::MultiGzDecoder::new(body)
        .take(limit as u64)
        .read_to_end(&mut plain)
        .map_err(|error| Error::new(format!("gzip: {error}")))?;
    Ok(plain)
}

fn checked_url(url: &str, parsed: &GoUrl) -> Result<Url, Error> {
    if !matches!(parsed.scheme.as_str(), "http" | "https") {
        let scheme = quote(&parsed.scheme);
        return Err(Error::new(format!("unsupported protocol scheme {scheme}")));
    }
    if parsed.host.is_empty() {
        return Err(Error::new("http: no Host in request URL"));
    }
    Url::parse(url).map_err(|error| Error::new(error.to_string()))
}

fn client(url: &Url, timeout: Option<Duration>) -> Result<reqwest::Client, Error> {
    let build_error = |error: reqwest::Error| Error::new(error_chain(&error));
    let mut builder = reqwest::Client::builder().user_agent(USER_AGENT).no_proxy();
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(proxy) = proxy_for(url) {
        let proxy = Proxy::all(proxy).map_err(build_error)?;
        builder = builder.proxy(proxy.no_proxy(NoProxy::from_string(&no_proxy())));
    }
    builder.build().map_err(build_error)
}

fn first_env(names: [&str; 2]) -> String {
    let [upper, lower] = names.map(getenv);
    if upper.is_empty() { lower } else { upper }
}

fn no_proxy() -> String {
    first_env(["NO_PROXY", "no_proxy"])
}

/// `http.ProxyFromEnvironment`: never for this computer, and no plain-HTTP proxy
/// inside a CGI script, where a request header can set the variable.
fn proxy_for(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_matches(['[', ']']);
    let loopback = parse_addr(host).is_ok_and(|(ip, _)| ip.is_loopback());
    if host == "localhost" || loopback {
        return None;
    }
    let proxy = if url.scheme() == "https" {
        first_env(["HTTPS_PROXY", "https_proxy"])
    } else if getenv("REQUEST_METHOD").is_empty() {
        first_env(["HTTP_PROXY", "http_proxy"])
    } else {
        String::new()
    };
    (!proxy.is_empty()).then_some(proxy)
}

fn causes<'a>(error: &'a reqwest::Error) -> impl Iterator<Item = &'a (dyn StdError + 'static)> {
    std::iter::successors(error.source(), |&cause| cause.source())
}

fn error_chain(error: &reqwest::Error) -> String {
    causes(error)
        .last()
        .map_or_else(|| error.to_string(), ToString::to_string)
}

fn transport_error(error: &reqwest::Error, url: &Url, timed_out: &str) -> Error {
    if error.is_timeout() {
        return Error::with_kind(ErrorKind::DeadlineExceeded, timed_out);
    }
    let system = causes(error)
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .find(|cause| cause.raw_os_error().is_some());
    if !error.is_connect() {
        return Error::new(system.map_or_else(|| error_chain(error), errno_text));
    }
    let Some(system) = system else {
        return Error::new(error_chain(error));
    };
    let kind = match system.kind() {
        io::ErrorKind::TimedOut => ErrorKind::DeadlineExceeded,
        _ => ErrorKind::Other,
    };
    let cause = errno_text(system);
    let message = match first_address(url) {
        Some(address) => format!("dial tcp {address}: connect: {cause}"),
        None => format!("dial tcp: {cause}"),
    };
    Error::with_kind(kind, message)
}

fn first_address(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_matches(['[', ']']);
    let mut addresses = (host, url.port_or_known_default()?)
        .to_socket_addrs()
        .ok()?;
    addresses.next().map(|address| address.to_string())
}
