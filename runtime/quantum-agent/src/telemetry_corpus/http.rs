//! JSON requests the way Python's `urllib.request.urlopen` makes them.

use std::collections::HashMap;
use std::error::Error;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, LOCATION};
use reqwest::{Client, Method, Response, Url};

use crate::python_object::Py;
use crate::python_object::codec::one_line;
use crate::python_tool::python_error;
use crate::python_value::python_repr_str;

const MAX_REDIRECTS: usize = 10;
/// Visits of one URL in one chain of redirects.
const MAX_REPEATS: usize = 4;

pub(super) struct Http {
    client: Client,
    authorization: HeaderValue,
}

impl Http {
    /// `timeout` limits every wait for the server, not the whole request.
    pub(super) fn new(api_key: &str, timeout: Duration) -> Result<Self, Fail> {
        let client = Client::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| url_error(&error))?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| python_error("ValueError", "Invalid header value"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            client,
            authorization,
        })
    }

    /// Sends one request and gives the body of a 2xx answer. Redirects are
    /// followed where `urllib` follows them. The API key stays with the first
    /// server; Python would send it on.
    pub(super) async fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<&Py>,
    ) -> Result<Vec<u8>, Fail> {
        let mut method = method;
        let mut body = body.map(|body| one_line(body, true));
        let first = parse_url(url)?;
        let mut url = first.clone();
        let mut content_type = Some("application/json");
        let mut visited: HashMap<Url, usize> = HashMap::new();
        loop {
            let mut request = self.client.request(method.clone(), url.clone());
            if url.origin() == first.origin() {
                request = request.header(AUTHORIZATION, self.authorization.clone());
            }
            if let Some(body) = &body {
                request = request.body(body.clone());
            }
            if let Some(content_type) = content_type.take() {
                request = request.header(CONTENT_TYPE, content_type);
            }
            let response = request.send().await.map_err(|error| url_error(&error))?;
            if response.status().is_success() {
                let content = response.bytes().await.map_err(|error| url_error(&error))?;
                return Ok(content.to_vec());
            }
            url = redirect(&method, &response)?;
            let visits = visited.get(&url).copied().unwrap_or_default();
            if visits >= MAX_REPEATS || visited.len() >= MAX_REDIRECTS {
                return Err(endless(&response));
            }
            visited.insert(url.clone(), visits + 1);
            method = Method::GET;
            body = None;
        }
    }
}

fn parse_url(url: &str) -> Result<Url, Fail> {
    match Url::parse(url) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(url),
        Ok(url) => Err(python_error(
            "URLError",
            format!("<urlopen error unknown url type: {}>", url.scheme()),
        )),
        Err(url::ParseError::RelativeUrlWithoutBase) => Err(python_error(
            "ValueError",
            format!("unknown url type: {}", python_repr_str(url)),
        )),
        Err(error) => Err(python_error("ValueError", error.to_string())),
    }
}

/// Where `urllib` goes next, or the status as an error where it goes nowhere.
fn redirect(method: &Method, response: &Response) -> Result<Url, Fail> {
    let follows = match response.status().as_u16() {
        301..=303 => matches!(*method, Method::GET | Method::POST),
        307 | 308 => *method == Method::GET,
        _ => false,
    };
    let location = response.headers().get(LOCATION).filter(|_| follows);
    let target = location.and_then(|location| {
        let location = String::from_utf8_lossy(location.as_bytes());
        response.url().join(&location).ok()
    });
    let refusal = match target {
        Some(url) if matches!(url.scheme(), "http" | "https") => return Ok(url),
        Some(url) => format!(" - Redirection to url '{url}' is not allowed"),
        None => String::new(),
    };
    Err(http_error(response, &refusal))
}

fn reason(response: &Response) -> &'static str {
    response.status().canonical_reason().unwrap_or_default()
}

fn http_error(response: &Response, more: &str) -> Fail {
    let (status, reason) = (response.status().as_u16(), reason(response));
    python_error("HTTPError", format!("HTTP Error {status}: {reason}{more}"))
}

fn endless(response: &Response) -> Fail {
    let (status, reason) = (response.status().as_u16(), reason(response));
    python_error(
        "HTTPError",
        format!(
            "HTTP Error {status}: The HTTP server returned a redirect error that would lead to \
             an infinite loop.\nThe last 30x error message was:\n{reason}"
        ),
    )
}

fn url_error(error: &reqwest::Error) -> Fail {
    if error.is_timeout() && !error.is_connect() {
        return python_error("TimeoutError", "timed out");
    }
    let mut cause: &dyn Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    let text = cause.to_string();
    let system = cause
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error);
    let reason = match system {
        Some(code) => {
            let message = text.split(" (os error").next().unwrap_or(&text);
            format!("[Errno {code}] {message}")
        }
        None if error.is_timeout() => "timed out".to_owned(),
        None => text,
    };
    python_error("URLError", format!("<urlopen error {reason}>"))
}
