//! The parts of Python's `httpx` client that the ported tools depend on: how it
//! spells a URL, which headers go on the wire and in what order, redirects,
//! cookies, environment proxies, and the text of its errors.
//!
//! General HTTP crates normalise a request first (`%2e%2e`, backslashes, header
//! case), which changes what a traversal or smuggling probe sends.

mod cookies;
mod inflate;
mod proxy;
mod transport;
mod url;
mod wire;

use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use quantum_agent_harness::prelude::Fail;

use self::url::Url;
use crate::python_object::{Py, encode_ascii, type_error};
use crate::python_tool::python_error;
use cookies::Jar;
use proxy::Proxies;

pub(crate) type Header = (Vec<u8>, Vec<u8>);

const MAX_REDIRECTS: usize = 20;

/// httpx words some connection errors differently in its two clients.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Async,
    Sync,
}

#[derive(Clone, Copy)]
pub(crate) struct Options {
    /// The limit for a connection and for a TLS handshake.
    pub(crate) connect_timeout: Duration,
    pub(crate) timeout: Duration,
    pub(crate) verify: bool,
    pub(crate) follow_redirects: bool,
    pub(crate) flavor: Flavor,
}

pub(crate) struct Client {
    options: Options,
    proxies: Proxies,
    cookies: Mutex<Jar>,
}

pub(crate) enum Body {
    Raw(Vec<u8>),
    /// JSON text, sent with its content type.
    Json(String),
}

#[derive(Clone)]
struct Request {
    method: String,
    url: Url,
    headers: Vec<Header>,
    body: Vec<u8>,
}

pub(crate) struct Response {
    pub(crate) status: u16,
    /// The reason phrase that the server sent.
    pub(crate) reason: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) content: Vec<u8>,
}

fn find<'a>(headers: &'a [Header], name: &str) -> Option<&'a [u8]> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name.as_bytes()))
        .map(|(_, value)| value.as_slice())
}

fn remove(headers: &mut Vec<Header>, name: &str) {
    headers.retain(|(key, _)| !key.eq_ignore_ascii_case(name.as_bytes()));
}

/// `headers[name] = value`: the first header of that name keeps its place.
fn set(headers: &mut Vec<Header>, name: &str, value: Vec<u8>) {
    let place = headers
        .iter()
        .position(|(key, _)| key.eq_ignore_ascii_case(name.as_bytes()));
    let header = (name.as_bytes().to_vec(), value);
    match place {
        Some(place) => {
            remove(headers, name);
            headers.insert(place, header);
        }
        None => headers.push(header),
    }
}

/// This process's environment. Bytes that are not UTF-8 become U+FFFD.
pub(crate) fn environment() -> Vec<(String, String)> {
    let text = |value: std::ffi::OsString| value.to_string_lossy().into_owned();
    std::env::vars_os()
        .map(|(name, value)| (text(name), text(value)))
        .collect()
}

/// Python `str(error)` for an error of the operating system or the resolver.
#[cfg(unix)]
pub(crate) fn os_error_text(error: &std::io::Error) -> String {
    if error.raw_os_error().is_some() {
        return wire::errno_text(error);
    }
    crate::python_object::error_text(&transport::resolver_error(error))
}

/// `httpx.Headers(headers)` for JSON input: an object, or a list of pairs.
pub(crate) fn header_list(headers: &Py) -> Result<Vec<Header>, Fail> {
    let pairs = match headers {
        Py::None => Vec::new(),
        Py::Dict(map) => map
            .iter()
            .map(|(name, value)| (Py::from(name.as_str()), value.clone()))
            .collect(),
        other => other
            .items()?
            .iter()
            .map(header_pair)
            .collect::<Result<_, _>>()?,
    };
    pairs
        .iter()
        .map(|(name, value)| {
            Ok((
                encode_ascii(name.str_method("encode")?)?,
                header_value(value)?,
            ))
        })
        .collect()
}

fn header_pair(pair: &Py) -> Result<(Py, Py), Fail> {
    match pair.items()?.as_slice() {
        [name, value] => Ok((name.clone(), value.clone())),
        other => Err(python_error(
            "ValueError",
            format!("cannot unpack {} values as a header", other.len()),
        )),
    }
}

fn header_value(value: &Py) -> Result<Vec<u8>, Fail> {
    match value {
        Py::Str(text) => encode_ascii(text),
        other => Err(type_error(&format!(
            "Header value must be str or bytes, not <class '{}'>",
            other.type_name()
        ))),
    }
}

impl Client {
    /// `httpx.AsyncClient(...)`, which reads its proxies from the environment `env`.
    pub(crate) fn with_env(options: Options, env: Vec<(String, String)>) -> Result<Self, Fail> {
        Ok(Self {
            options,
            proxies: Proxies::from_env(env)?,
            cookies: Mutex::default(),
        })
    }

    /// A header error counts only once the URL is known to be good.
    pub(crate) async fn request(
        &self,
        method: &str,
        url: &str,
        headers: Result<Vec<Header>, Fail>,
        body: Body,
    ) -> Result<Response, Fail> {
        let url = Url::parse(url)?;
        let request = self.build(method, url, headers?, body)?;
        self.send(request).await
    }

    fn jar(&self) -> std::sync::MutexGuard<'_, Jar> {
        self.cookies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn build(
        &self,
        method: &str,
        url: Url,
        extra: Vec<Header>,
        body: Body,
    ) -> Result<Request, Fail> {
        let mut headers: Vec<Header> = [
            ("Accept", "*/*"),
            ("Accept-Encoding", "gzip, deflate"),
            ("Connection", "keep-alive"),
            ("User-Agent", "python-httpx/0.28.1"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into();
        for (name, _) in &extra {
            headers.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        }
        headers.extend(extra);
        self.add_cookies(&url, &mut headers)?;
        let (body, content_type) = match body {
            Body::Raw(body) => (body, None),
            Body::Json(text) => (text.into_bytes(), Some("application/json")),
        };
        if !body.is_empty() && find(&headers, "content-length").is_none() {
            headers.push(("Content-Length".into(), body.len().to_string().into()));
        }
        if let Some(content_type) = content_type
            && find(&headers, "content-type").is_none()
        {
            headers.push(("Content-Type".into(), content_type.into()));
        }
        prepend_automatic_headers(method, &url, &mut headers);
        add_credentials(&url, &mut headers);
        if !method.is_ascii() {
            return Err(type_error(
                "method strings may not include unicode characters.",
            ));
        }
        Ok(Request {
            method: method.into(),
            url,
            headers,
            body,
        })
    }

    fn add_cookies(&self, url: &Url, headers: &mut Vec<Header>) -> Result<(), Fail> {
        let cookie = self.jar().header(url);
        if let Some(cookie) = cookie
            && find(headers, "cookie").is_none()
        {
            headers.push(("Cookie".into(), encode_ascii(&cookie)?));
        }
        Ok(())
    }

    async fn send(&self, mut request: Request) -> Result<Response, Fail> {
        for _ in 0..=MAX_REDIRECTS {
            let mut exchange = transport::open(&self.options, &self.proxies, &request).await?;
            let headers = decode_headers(&exchange.head.headers);
            self.jar().extract(&request.url, &headers);
            let status = exchange.head.status;
            let next = match redirect_location(status, &headers) {
                Some(location) if self.options.follow_redirects => {
                    Some(self.redirect(&request, status, &location)?)
                }
                _ => None,
            };
            let content = inflate::decode(&headers, exchange.read_body().await?)?;
            match next {
                Some(next) => request = next,
                None => {
                    return Ok(Response {
                        status,
                        reason: String::from_utf8_lossy(&exchange.head.reason).into(),
                        headers,
                        content,
                    });
                }
            }
        }
        Err(python_error(
            "TooManyRedirects",
            "Exceeded maximum allowed redirects.",
        ))
    }

    fn redirect(&self, request: &Request, status: u16, location: &str) -> Result<Request, Fail> {
        let method = redirect_method(&request.method, status);
        let url = redirect_url(&request.url, location)?;
        let mut headers = request.headers.clone();
        if url.origin() != request.url.origin() {
            if !is_https_upgrade(&request.url, &url) {
                remove(&mut headers, "authorization");
            }
            set(&mut headers, "Host", url.netloc().into());
        }
        let mut body = request.body.clone();
        if method != request.method && method == "GET" {
            remove(&mut headers, "content-length");
            remove(&mut headers, "transfer-encoding");
            body.clear();
        }
        remove(&mut headers, "cookie");
        self.add_cookies(&url, &mut headers)?;
        Ok(Request {
            method,
            url,
            headers,
            body,
        })
    }
}

fn add_credentials(url: &Url, headers: &mut Vec<Header>) {
    if let Some((user, password)) = url.credentials() {
        let token = base64::engine::general_purpose::STANDARD
            .encode(format!("{user}:{password}").as_bytes());
        set(headers, "Authorization", format!("Basic {token}").into());
    }
}

fn prepend_automatic_headers(method: &str, url: &Url, headers: &mut Vec<Header>) {
    let framed = ["content-length", "transfer-encoding"]
        .iter()
        .any(|name| find(headers, name).is_some());
    if !framed && matches!(method, "POST" | "PUT" | "PATCH") {
        headers.insert(0, ("Content-Length".into(), "0".into()));
    }
    if find(headers, "host").is_none() {
        headers.insert(0, ("Host".into(), url.netloc().into()));
    }
}

/// Header names in lower case; values in the first of ASCII, UTF-8 and Latin-1
/// that fits all of them.
fn decode_headers(headers: &[Header]) -> Vec<(String, String)> {
    let utf8 = headers.iter().all(|(name, value)| {
        std::str::from_utf8(name).is_ok() && std::str::from_utf8(value).is_ok()
    });
    let text = |bytes: &[u8]| {
        if utf8 {
            String::from_utf8_lossy(bytes).into_owned()
        } else {
            bytes.iter().map(|byte| char::from(*byte)).collect()
        }
    };
    headers
        .iter()
        .map(|(name, value)| (text(&name.to_ascii_lowercase()), text(value)))
        .collect()
}

fn joined(headers: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

fn redirect_location(status: u16, headers: &[(String, String)]) -> Option<String> {
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        joined(headers, "location")
    } else {
        None
    }
}

fn redirect_method(method: &str, status: u16) -> String {
    let to_get = match status {
        302 | 303 => method != "HEAD",
        301 => method == "POST",
        _ => false,
    };
    if to_get { "GET" } else { method }.into()
}

fn redirect_url(from: &Url, location: &str) -> Result<Url, Fail> {
    let mut url = Url::parse(location).map_err(|error| {
        python_error(
            "RemoteProtocolError",
            format!(
                "Invalid URL in location header: {}.",
                crate::python_object::error_text(&error)
            ),
        )
    })?;
    if !url.scheme.is_empty() && url.host.is_empty() {
        url = url.with_host(&from.host)?;
    }
    if url.is_relative() {
        url = from.join(&url)?;
    }
    if url.fragment.as_deref().unwrap_or_default().is_empty() && from.fragment.is_some() {
        url.fragment.clone_from(&from.fragment);
    }
    Ok(url)
}

fn is_https_upgrade(from: &Url, to: &Url) -> bool {
    from.host == to.host
        && (from.scheme.as_str(), from.port_or_default()) == ("http", Some(80))
        && (to.scheme.as_str(), to.port_or_default()) == ("https", Some(443))
}

impl Response {
    /// `dict(response.headers)`: repeated headers become one, joined by ", ".
    pub(crate) fn header_dict(&self) -> Py {
        Py::Dict(
            self.headers
                .iter()
                .map(|(name, _)| {
                    let value = joined(&self.headers, name).unwrap_or_default();
                    (name.clone(), Py::Str(value))
                })
                .collect(),
        )
    }

    /// `response.text`: the charset of the content type, or UTF-8.
    pub(crate) fn text(&self) -> String {
        let content_type = joined(&self.headers, "content-type").unwrap_or_default();
        let charset = content_type.split(';').skip(1).find_map(|parameter| {
            let (name, value) = parameter.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches('"').to_ascii_lowercase())
        });
        decode_text(&self.content, charset.as_deref().unwrap_or("utf-8"))
    }
}

fn decode_text(content: &[u8], charset: &str) -> String {
    match charset {
        "latin-1" | "latin1" | "iso-8859-1" | "iso8859-1" | "l1" => {
            content.iter().map(|byte| char::from(*byte)).collect()
        }
        "ascii" | "us-ascii" => content
            .iter()
            .map(|byte| {
                if byte.is_ascii() {
                    char::from(*byte)
                } else {
                    '\u{fffd}'
                }
            })
            .collect(),
        _ => encoding_rs::Encoding::for_label(charset.as_bytes())
            .unwrap_or(encoding_rs::UTF_8)
            .decode_without_bom_handling(content)
            .0
            .into_owned(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
