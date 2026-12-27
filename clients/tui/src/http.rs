//! The subset of Node's `fetch` the client uses, on top of reqwest.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Method, Url};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::js;
use crate::signal::AbortSignal;

/// undici's connect timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// undici's headers and body idle timeout.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// The fetch standard's redirect limit.
const MAX_REDIRECTS: usize = 20;

/// `RequestInit.redirect`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Redirect {
    #[default]
    Follow,
    /// Hand the 3xx response to the caller.
    Manual,
    /// Reject on any redirect.
    Error,
}

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub redirect: Redirect,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self {
            method: Method::POST,
            url: url.into(),
            ..Self::default()
        }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn json(self, value: &Value) -> Self {
        let mut request = self.header("content-type", "application/json");
        request.body = Some(js::stringify(value).into_bytes());
        request
    }

    pub fn redirect(mut self, redirect: Redirect) -> Self {
        self.redirect = redirect;
        self
    }
}

pub struct Response {
    inner: reqwest::Response,
    signal: AbortSignal,
}

impl Response {
    pub fn status(&self) -> u16 {
        self.inner.status().as_u16()
    }

    pub fn ok(&self) -> bool {
        self.inner.status().is_success()
    }

    pub fn status_text(&self) -> String {
        self.inner
            .status()
            .canonical_reason()
            .unwrap_or_default()
            .into()
    }

    pub fn header(&self, name: &str) -> Option<String> {
        let value = self.inner.headers().get(name)?;
        Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
    }

    /// The next body chunk; aborts and broken connections reject like undici.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let signal = self.signal.clone();
        let next = async {
            self.inner
                .chunk()
                .await
                .map_err(|_| Error::type_error("terminated"))
        };
        Ok(signal.race(next).await?.map(|bytes| bytes.to_vec()))
    }

    pub async fn text(mut self) -> Result<String> {
        let mut body = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            body.extend_from_slice(&chunk);
        }
        Ok(decode(&body))
    }

    pub async fn json(self) -> Result<Value> {
        js::parse(&self.text().await?).map_err(Error::syntax)
    }
}

/// `new TextDecoder().decode(bytes)`: lossy, without a leading byte order mark.
pub fn decode(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

/// Shared connection pools: one per redirect policy.
#[derive(Clone)]
pub struct Http {
    follow: reqwest::Client,
    stop: reqwest::Client,
}

impl Http {
    pub fn new() -> Result<Self> {
        Ok(Self {
            follow: client(Policy::limited(MAX_REDIRECTS))?,
            stop: client(Policy::none())?,
        })
    }

    pub async fn fetch(&self, request: Request, signal: &AbortSignal) -> Result<Response> {
        let url = Url::parse(&request.url)
            .map_err(|_| Error::type_error(format!("Failed to parse URL from {}", request.url)))?;
        let client = if request.redirect == Redirect::Follow {
            &self.follow
        } else {
            &self.stop
        };
        let mut builder = client
            .request(request.method, url)
            .headers(headers(&request.headers)?);
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let send = async {
            builder
                .send()
                .await
                .map_err(|_| Error::type_error("fetch failed"))
        };
        let inner = signal.race(send).await?;
        if request.redirect == Redirect::Error && is_redirect(inner.status().as_u16()) {
            return Err(Error::type_error("fetch failed"));
        }
        Ok(Response {
            inner,
            signal: signal.clone(),
        })
    }
}

/// Statuses the fetch standard follows.
fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn client(policy: Policy) -> Result<reqwest::Client> {
    let defaults = headers(&[
        ("accept".into(), "*/*".into()),
        ("accept-language".into(), "*".into()),
        ("sec-fetch-mode".into(), "cors".into()),
        ("user-agent".into(), "node".into()),
    ])?;
    reqwest::Client::builder()
        .default_headers(defaults)
        // Node's fetch ignores HTTP_PROXY and HTTPS_PROXY.
        .no_proxy()
        .redirect(policy)
        .referer(false)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(IDLE_TIMEOUT)
        .build()
        .map_err(|error| Error::new(format!("Could not initialize the HTTP client: {error}")))
}

fn headers(pairs: &[(String, String)]) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let key = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| Error::type_error(format!("Invalid header name: {name}")))?;
        // Never echo the value: it can be a credential.
        let value = HeaderValue::from_bytes(value.as_bytes())
            .map_err(|_| Error::type_error(format!("Invalid value for header {name}")))?;
        map.insert(key, value);
    }
    Ok(map)
}
