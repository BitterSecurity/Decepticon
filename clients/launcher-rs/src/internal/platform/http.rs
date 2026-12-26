//! Requests as Go's default HTTP client sends them, with its error messages.

mod body;
mod error;
mod proxy;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Method, Url};

use self::body::{Sink, is_gzip, read_body};
use self::error::{chain, transport_error};
use super::go::{Context, Error, errno_text, quote};
use super::gojson::{self, GoValue};
use super::gourl::GoUrl;

const USER_AGENT: &str = "Go-http-client/1.1";
const MAX_REDIRECTS: usize = 10;

/// Go's `http.Client` with its `Timeout`, which covers a whole request.
#[derive(Debug, Clone, Default)]
pub struct HttpClient {
    timeout: Option<Duration>,
    keep_redirects: bool,
}

#[derive(Debug, Clone)]
pub struct Request {
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// A server's answer. The body holds what arrived, also when reading it failed.
#[derive(Debug, Default)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    /// Why the body is incomplete.
    pub body_error: Option<Error>,
    headers: HeaderMap,
}

/// The outcome of [`HttpClient::download`].
#[derive(Debug)]
pub struct Download {
    pub status: u16,
    pub written: u64,
    /// Why the body is incomplete: reading or writing it failed.
    pub error: Option<Error>,
}

/// A request that got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The request could not be built.
    Request(Error),
    /// Go's `url.Error`, which names the method and the URL.
    Transport(Error),
}

impl Failure {
    /// Prefixes only a transport failure, as Go callers that wrap `client.Do`.
    pub fn named(self, what: &str) -> Error {
        match self {
            Self::Request(error) => error,
            Self::Transport(error) => error.wrap(what),
        }
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Request(error) | Failure::Transport(error) => error,
        }
    }
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::GET, url.into(), Vec::new())
    }

    pub fn post(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self::new(Method::POST, url.into(), body.into())
    }

    fn new(method: Method, url: String, body: Vec<u8>) -> Self {
        Self {
            method,
            url,
            headers: Vec::new(),
            body,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Go's own headers unless the caller chose others.
    fn header_map(&self) -> Result<HeaderMap, Error> {
        let mut map = HeaderMap::new();
        map.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        if self.method == Method::POST && self.body.is_empty() {
            map.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
        }
        for (name, value) in &self.headers {
            let key = HeaderName::try_from(name).map_err(|_| {
                let name = quote(name);
                Error::new(format!("net/http: invalid header field name {name}"))
            })?;
            let value = HeaderValue::from_str(value).map_err(|_| {
                let name = quote(name);
                Error::new(format!("net/http: invalid header field value for {name}"))
            })?;
            map.insert(key, value);
        }
        Ok(map)
    }

    fn failure(&self, url: &str, error: &Error) -> Failure {
        let verb = if self.method == Method::GET {
            "Get"
        } else {
            "Post"
        };
        Failure::Transport(error.wrap(format!("{verb} {}", quote(url))))
    }
}

impl Response {
    /// The body as text, however much of it arrived.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The value of a header, or an empty text.
    pub fn header(&self, name: &str) -> String {
        let value = self.headers.get(name).map(HeaderValue::as_bytes);
        String::from_utf8_lossy(value.unwrap_or_default()).into_owned()
    }

    /// The body, unless reading it failed: `io.ReadAll(resp.Body)`.
    pub fn read_all(&self) -> Result<&[u8], Error> {
        match &self.body_error {
            Some(error) => Err(error.clone()),
            None => Ok(&self.body),
        }
    }

    /// `json.NewDecoder(resp.Body).Decode`: a failed read only matters when the
    /// first value has not arrived.
    pub fn decode<T: GoValue>(&self) -> Result<T, Error> {
        gojson::decode_first(&self.body).map_err(|error| self.body_error.clone().unwrap_or(error))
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

impl HttpClient {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            keep_redirects: false,
        }
    }

    /// Returns a redirect as the answer (`http.ErrUseLastResponse`).
    pub fn without_redirects(mut self) -> Self {
        self.keep_redirects = true;
        self
    }

    /// Reads at most `limit` bytes of the body.
    pub fn send(
        &self,
        ctx: &Context,
        request: &Request,
        limit: usize,
    ) -> Result<Response, Failure> {
        self.run(ctx, request, async |mut answer| {
            let headers = answer.headers().clone();
            let mut sink = Sink::memory(limit, is_gzip(request, &headers));
            let error = read_body(ctx, &mut answer, &mut sink).await;
            Response {
                status: answer.status().as_u16(),
                body: sink.into_bytes(),
                body_error: error,
                headers,
            }
        })
    }

    /// Writes the body to `out` as it arrives, if the status is 200.
    pub fn download(
        &self,
        ctx: &Context,
        request: &Request,
        out: &mut dyn Write,
    ) -> Result<Download, Failure> {
        self.run(ctx, request, async |mut answer| {
            let status = answer.status().as_u16();
            let mut sink = Sink::writer(out, is_gzip(request, answer.headers()));
            let error = match status {
                200 => read_body(ctx, &mut answer, &mut sink).await,
                _ => None,
            };
            Download {
                status,
                written: sink.written(),
                error,
            }
        })
    }

    fn run<T>(
        &self,
        ctx: &Context,
        request: &Request,
        read: impl AsyncFnOnce(reqwest::Response) -> T,
    ) -> Result<T, Failure> {
        let parsed =
            GoUrl::parse(&request.url).map_err(|cause| Failure::Request(Error::new(cause)))?;
        let refused = Refused::default();
        let prepare = || {
            let headers = request.header_map()?;
            let url = checked_url(&request.url, &parsed)?;
            let client = self.client(&url, &refused)?;
            let sent = client.request(request.method.clone(), url).headers(headers);
            if request.body.is_empty() {
                return Ok(sent);
            }
            Ok(sent.body(request.body.clone()))
        };
        let sent = prepare().map_err(|error| request.failure(&request.url, &error))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| Failure::Request(Error::new(errno_text(&error))))?;
        runtime.block_on(async {
            let answer = tokio::select! {
                biased;
                error = ctx.done() => Err(request.failure(&request.url, &error)),
                answer = sent.send() => answer.map_err(|error| {
                    let url = refused.0.get().or(error.url()).map_or(&*request.url, Url::as_str);
                    request.failure(url, &transport_error(&error, false))
                }),
            };
            Ok(read(answer?).await)
        })
    }

    fn client(&self, url: &Url, refused: &Refused) -> Result<reqwest::Client, Error> {
        let mut builder =
            reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .redirect(if self.keep_redirects {
                    Policy::none()
                } else {
                    refused.policy()
                });
        if let Some(timeout) = self.timeout {
            builder = builder.timeout(timeout);
        }
        proxy::configure(builder, url)
            .and_then(reqwest::ClientBuilder::build)
            .map_err(|error| Error::new(chain(&error)))
    }
}

/// The redirect target that was refused: the error only tells where it came from.
#[derive(Clone, Default)]
struct Refused(Arc<OnceLock<Url>>);

impl Refused {
    /// Follows as many redirects as Go does, and only to web addresses.
    fn policy(&self) -> Policy {
        let refused = self.clone();
        Policy::custom(move |attempt| {
            let scheme = attempt.url().scheme();
            let problem = if attempt.previous().len() >= MAX_REDIRECTS {
                format!("stopped after {MAX_REDIRECTS} redirects")
            } else if matches!(scheme, "http" | "https") {
                return attempt.follow();
            } else {
                format!("unsupported protocol scheme {}", quote(scheme))
            };
            // Each client sends one request, so this is the first refusal.
            refused.0.get_or_init(|| attempt.url().clone());
            attempt.error(problem)
        })
    }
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
