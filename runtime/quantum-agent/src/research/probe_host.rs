//! What the host-side recon tools need from the machine they run on: HTTP,
//! DNS, TCP, environment and time. Tests replace it with recorded answers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Certificate, Client, Method, redirect};
use serde_json::{Map, Value, json};
use tokio::net::{TcpStream, lookup_host};
use tokio::process::Command;
use tokio::time::timeout;

use super::lookup::host_cve_service;
use super::python_url::redirect_error;
use crate::python_tool::{os_error, python_error, strip};
use crate::references::poc::lookup_poc;

const DIG_TIMEOUT: Duration = Duration::from_secs(10);
/// httpx's own limit for clients that follow redirects themselves.
const CLIENT_REDIRECTS: usize = 20;
/// GitHub answers 403 to a request without a user agent, which would read as a
/// dead token. This is what the Python tools send when they name none.
const DEFAULT_USER_AGENT: &str = "python-httpx/0.28.1";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    /// Lower-case names.
    pub headers: Vec<(&'static str, String)>,
    pub follow_redirects: bool,
    /// Limits for connecting and for each read.
    pub connect_timeout: f64,
    pub read_timeout: f64,
    /// The only trusted roots, when set; otherwise the system roots.
    pub trusted_roots: Option<Arc<Vec<u8>>>,
}

impl HttpRequest {
    pub(crate) fn new(method: &'static str, url: impl Into<String>, seconds: f64) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            follow_redirects: false,
            connect_timeout: seconds,
            read_timeout: seconds,
            trusted_roots: None,
        }
    }

    pub(crate) fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HttpResponse {
    pub status: u16,
    pub url: String,
    /// Lower-case names, repeated headers joined with `, ` as httpx does.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The body decoded with the declared charset, else as UTF-8.
    pub(crate) fn text(&self) -> String {
        let charset = self
            .header("content-type")
            .and_then(|kind| {
                kind.split(';').skip(1).find_map(|part| {
                    let (name, value) = part.split_once('=')?;
                    (name.trim().eq_ignore_ascii_case("charset"))
                        .then(|| value.trim().trim_matches('"').to_ascii_lowercase())
                })
            })
            .unwrap_or_default();
        match charset.as_str() {
            "iso-8859-1" | "iso8859-1" | "latin-1" | "latin1" => latin1(&self.body),
            "utf-16" | "utf-16le" => utf16(&self.body, u16::from_le_bytes),
            "utf-16be" => utf16(&self.body, u16::from_be_bytes),
            _ => String::from_utf8_lossy(&self.body).into_owned(),
        }
    }

    pub(crate) fn json(&self) -> Result<Value, serde_json::Error> {
        serde_json::from_slice(
            self.body
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.body),
        )
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let (bytes, unit) = match bytes {
        [0xff, 0xfe, rest @ ..] => (rest, u16::from_le_bytes as fn([u8; 2]) -> u16),
        [0xfe, 0xff, rest @ ..] => (rest, u16::from_be_bytes as fn([u8; 2]) -> u16),
        _ => (bytes, unit),
    };
    let units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| unit(*pair))
        .collect();
    String::from_utf16_lossy(&units)
}

/// An `httpx.HTTPError`, or its unrelated `InvalidURL`: class name and text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HttpError {
    pub kind: &'static str,
    pub message: String,
}

impl HttpError {
    pub(crate) fn shown(&self) -> String {
        format!("{}: {}", self.kind, self.message)
    }
}

pub(crate) trait ProbeHost: Send + Sync {
    fn env(&self, name: &str) -> Option<String>;
    fn now(&self) -> DateTime<Utc>;
    fn http(&self, request: HttpRequest) -> Fut<'_, Result<HttpResponse, HttpError>>;
    /// Output of `dig +short CNAME`, or `None` when dig is absent or too slow.
    fn dig_cname<'a>(&'a self, name: &'a str) -> Fut<'a, Option<String>>;
    /// Python `socket.getfqdn(name)`.
    fn full_name<'a>(&'a self, name: &'a str) -> Fut<'a, String>;
    /// Whether the name has any address.
    fn resolves<'a>(&'a self, name: &'a str) -> Fut<'a, bool>;
    /// Whether an IPv4 TCP connection opens within `seconds`.
    fn connects<'a>(&'a self, name: &'a str, port: u16, seconds: f64) -> Fut<'a, bool>;
    /// Looks a CVE up in the public feeds. Its record goes to the shared cache.
    fn fetch_cve<'a>(&'a self, cve_id: &'a str) -> Fut<'a, Result<(), String>>;
    /// Known exploit URLs for a CVE from the local reference caches.
    fn exploit_urls(&self, cve_id: &str) -> Vec<String>;
}

/// Sends a request with the redirect errors that httpx adds.
pub(crate) async fn send(
    host: &dyn ProbeHost,
    request: HttpRequest,
) -> Result<HttpResponse, HttpError> {
    let response = host.http(request).await?;
    let is_redirect = matches!(response.status, 301 | 302 | 303 | 307 | 308);
    let location = response.header("location").filter(|_| is_redirect);
    match location.and_then(redirect_error) {
        Some((kind, message)) => Err(HttpError { kind, message }),
        None => Ok(response),
    }
}

/// One tool call: the machine and the workspace bound to the run.
pub(crate) struct ProbeCall {
    pub host: Arc<dyn ProbeHost>,
    pub workspace: Option<PathBuf>,
}

/// The bodies of a module's tools: tool name, call, model arguments.
pub(crate) type ProbeBody =
    for<'a> fn(&'a str, &'a ProbeCall, &'a Map<String, Value>) -> Fut<'a, Result<String, Fail>>;

/// Builds a tool with string parameters, given as `(name, default)`.
pub(crate) fn probe_tool(
    name: &'static str,
    description: &str,
    parameters: &[(&str, Option<&str>)],
    body: ProbeBody,
) -> ToolRef {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (parameter, default) in parameters {
        let mut property = json!({"type": "string"});
        match default {
            Some(default) => property["default"] = json!(default),
            None => required.push(*parameter),
        }
        properties.insert((*parameter).into(), property);
    }
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    let host: Arc<dyn ProbeHost> = Arc::new(LocalHost::default());
    tool_fn(name, description, schema, move |args, runtime| {
        let host = Arc::clone(&host);
        async move {
            let workspace = runtime
                .state
                .get("workspace_path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);
            let call = ProbeCall { host, workspace };
            body(name, &call, &args).await.map(Value::String)
        }
    })
    .into_ref()
}

/// The trusted roots for probes of a target. `DECEPTICON_PROBE_VERIFY_TLS` may
/// name a PEM bundle, but it cannot turn certificate checks off.
pub(crate) fn probe_roots(host: &dyn ProbeHost) -> Result<Option<Arc<Vec<u8>>>, Fail> {
    let setting = host
        .env("DECEPTICON_PROBE_VERIFY_TLS")
        .unwrap_or_else(|| "true".into());
    let setting = strip(&setting);
    match setting.to_lowercase().as_str() {
        "" | "0" | "false" | "no" => Err(python_error(
            "ValueError",
            "TLS verification cannot be disabled; set DECEPTICON_PROBE_VERIFY_TLS to a PEM CA bundle path",
        )),
        "1" | "true" | "yes" => Ok(None),
        _ => read_bundle(Path::new(setting)).map(|bundle| Some(Arc::new(bundle))),
    }
}

fn read_bundle(path: &Path) -> Result<Vec<u8>, Fail> {
    let bundle = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            python_error("FileNotFoundError", "[Errno 2] No such file or directory")
        }
        _ => os_error(error),
    })?;
    match Certificate::from_pem_bundle(&bundle) {
        Ok(certificates) if !certificates.is_empty() => Ok(bundle),
        _ => Err(python_error(
            "SSLError",
            "[X509: NO_CERTIFICATE_OR_CRL_FOUND] no certificate or crl found",
        )),
    }
}

type ClientKey = (bool, u64, u64, Option<Arc<Vec<u8>>>);

/// The machine this process runs on.
#[derive(Default)]
pub(crate) struct LocalHost {
    clients: Mutex<HashMap<ClientKey, Client>>,
}

impl LocalHost {
    fn client(&self, request: &HttpRequest) -> Result<Client, reqwest::Error> {
        let key = (
            request.follow_redirects,
            request.connect_timeout.to_bits(),
            request.read_timeout.to_bits(),
            request.trusted_roots.clone(),
        );
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let policy = if request.follow_redirects {
            redirect::Policy::limited(CLIENT_REDIRECTS)
        } else {
            redirect::Policy::none()
        };
        let mut builder = Client::builder()
            .redirect(policy)
            .referer(false)
            .user_agent(DEFAULT_USER_AGENT)
            .connect_timeout(Duration::from_secs_f64(request.connect_timeout))
            .read_timeout(Duration::from_secs_f64(request.read_timeout))
            .pool_max_idle_per_host(0);
        if let Some(roots) = &request.trusted_roots {
            builder = builder.tls_certs_only(Certificate::from_pem_bundle(roots)?);
        }
        let client = builder.build()?;
        clients.insert(key, client.clone());
        Ok(client)
    }

    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        check_scheme(&request.url)?;
        let Ok(url) = reqwest::Url::parse(&request.url) else {
            return Err(connect_error("[Errno -2] Name or service not known"));
        };
        let mut headers = HeaderMap::new();
        for (name, value) in &request.headers {
            headers.insert(HeaderName::from_static(name), header_value(value)?);
        }
        // Bodies are not decompressed here, so none may arrive compressed.
        headers.insert("accept-encoding", HeaderValue::from_static("identity"));
        let method = if request.method == "POST" {
            Method::POST
        } else {
            Method::GET
        };
        let client = self.client(&request).map_err(|error| http_error(&error))?;
        let response = client
            .request(method, url)
            .headers(headers)
            .send()
            .await
            .map_err(|error| http_error(&error))?;
        let status = response.status().as_u16();
        let headers = header_pairs(response.headers());
        let body = response.bytes().await.map_err(|error| http_error(&error))?;
        Ok(HttpResponse {
            status,
            url: request.url,
            headers,
            body: body.to_vec(),
        })
    }
}

/// httpx sends no header value that ends in a space, so neither does this.
fn header_value(text: &str) -> Result<HeaderValue, HttpError> {
    HeaderValue::from_str(text)
        .ok()
        .filter(|_| text.trim_matches([' ', '\t']) == text)
        .ok_or_else(|| HttpError {
            kind: "LocalProtocolError",
            message: "Illegal header value".into(),
        })
}

fn check_scheme(url: &str) -> Result<(), HttpError> {
    let message = match url.split_once(':') {
        Some(("http" | "https", _)) => return Ok(()),
        Some((scheme, _)) => {
            format!("Request URL has an unsupported protocol '{scheme}://'.")
        }
        None => "Request URL is missing an 'http://' or 'https://' protocol.".into(),
    };
    Err(HttpError {
        kind: "UnsupportedProtocol",
        message,
    })
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    let all_utf8 = headers
        .values()
        .all(|value| std::str::from_utf8(value.as_bytes()).is_ok());
    let decode = |value: &HeaderValue| {
        if all_utf8 {
            String::from_utf8_lossy(value.as_bytes()).into_owned()
        } else {
            latin1(value.as_bytes())
        }
    };
    headers
        .keys()
        .map(|name| {
            let values: Vec<_> = headers.get_all(name).iter().map(decode).collect();
            (name.as_str().to_owned(), values.join(", "))
        })
        .collect()
}

fn connect_error(message: impl Into<String>) -> HttpError {
    HttpError {
        kind: "ConnectError",
        message: message.into(),
    }
}

/// The httpx error class and text for a failed request. Certificate and protocol
/// failures keep the Rust client's text.
fn http_error(error: &reqwest::Error) -> HttpError {
    let mut root: &dyn std::error::Error = error;
    while let Some(source) = root.source() {
        root = source;
    }
    let root = root.to_string();
    let named = |kind, message: &str| HttpError {
        kind,
        message: message.into(),
    };
    if error.is_timeout() {
        let kind = if error.is_connect() {
            "ConnectTimeout"
        } else {
            "ReadTimeout"
        };
        named(kind, "")
    } else if error.is_redirect() {
        named("TooManyRedirects", "Exceeded maximum allowed redirects.")
    } else if error.is_dns() {
        connect_error("[Errno -2] Name or service not known")
    } else if error.is_connect() && root.contains("os error") {
        connect_error("All connection attempts failed")
    } else if error.is_connect() {
        connect_error(root)
    } else if root.contains("closed before message completed") {
        named(
            "RemoteProtocolError",
            "Server disconnected without sending a response.",
        )
    } else if root.contains("os error") {
        named("ReadError", "")
    } else {
        named("RemoteProtocolError", &root)
    }
}

impl ProbeHost for LocalHost {
    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn http(&self, request: HttpRequest) -> Fut<'_, Result<HttpResponse, HttpError>> {
        Box::pin(self.send(request))
    }

    fn dig_cname<'a>(&'a self, name: &'a str) -> Fut<'a, Option<String>> {
        Box::pin(run_text("dig", vec!["+short", "CNAME", name]))
    }

    fn full_name<'a>(&'a self, name: &'a str) -> Fut<'a, String> {
        Box::pin(async move {
            let name = strip(name);
            let Some(address) = first_address(name).await else {
                return name.into();
            };
            // `getent` asks the same resolver call as Python's `gethostbyaddr`.
            match run_text("getent", vec!["hosts", &address]).await {
                Some(output) => canonical_name(&output).unwrap_or_else(|| name.into()),
                None => name.into(),
            }
        })
    }

    fn resolves<'a>(&'a self, name: &'a str) -> Fut<'a, bool> {
        Box::pin(async move { first_address(name).await.is_some() })
    }

    fn connects<'a>(&'a self, name: &'a str, port: u16, seconds: f64) -> Fut<'a, bool> {
        Box::pin(async move {
            let connect = async {
                let mut addresses = lookup_host((name, port)).await.ok()?;
                let address = addresses.find(std::net::SocketAddr::is_ipv4)?;
                TcpStream::connect(address).await.ok()
            };
            matches!(
                timeout(Duration::from_secs_f64(seconds), connect).await,
                Ok(Some(_))
            )
        })
    }

    fn fetch_cve<'a>(&'a self, cve_id: &'a str) -> Fut<'a, Result<(), String>> {
        Box::pin(async move { host_cve_service().lookup(cve_id).await.map(|_| ()) })
    }

    fn exploit_urls(&self, cve_id: &str) -> Vec<String> {
        lookup_poc(cve_id, None)
    }
}

async fn first_address(name: &str) -> Option<String> {
    let mut addresses = lookup_host((name, 0)).await.ok()?;
    addresses.next().map(|address| address.ip().to_string())
}

/// The first name with a dot in a `getent hosts` line, else its host name.
fn canonical_name(line: &str) -> Option<String> {
    let names: Vec<_> = line.lines().next()?.split_whitespace().skip(1).collect();
    names
        .iter()
        .find(|name| name.contains('.'))
        .or(names.first())
        .map(|name| (*name).to_owned())
}

/// Standard output of a program, or `None` when it is absent or too slow.
async fn run_text(program: &str, args: Vec<&str>) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(DIG_TIMEOUT, output).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;

    /// Serves one canned answer per path on the loopback and reports requests.
    async fn server(
        answer: fn(&str) -> &'static [u8],
    ) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                let path = request.split(' ').nth(1).unwrap().to_owned();
                sender.send(request).unwrap();
                stream.write_all(answer(&path)).await.unwrap();
                if path == "/slow" {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        });
        (base, requests)
    }

    fn answer(path: &str) -> &'static [u8] {
        match path {
            "/redirect" => {
                b"HTTP/1.1 302 Found\r\nLocation: /page\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            "/page" => {
                b"HTTP/1.1 200 OK\r\nX-A: 1\r\nX-A: \xe9\r\nContent-Type: text/plain; charset=latin-1\r\nContent-Length: 2\r\nConnection: close\r\n\r\nh\xe9"
            }
            "/slow" => b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n",
            _ => b"",
        }
    }

    #[tokio::test]
    async fn requests_carry_the_headers_and_answers_are_decoded() {
        let (base, mut requests) = server(answer).await;
        let request = HttpRequest::new("POST", format!("{base}/page"), 2.0)
            .header("authorization", "Bearer synthetic");
        let response = LocalHost::default().http(request).await.unwrap();
        assert_eq!((response.status, &*response.text()), (200, "hé"));
        assert_eq!(response.header("x-a"), Some("1, é"));
        let sent = requests.recv().await.unwrap().to_lowercase();
        assert!(sent.starts_with("post /page http/1.1\r\n"), "{sent}");
        for header in [
            "authorization: bearer synthetic",
            "user-agent: python-httpx/0.28.1",
            "accept: */*",
            "accept-encoding: identity",
        ] {
            assert!(sent.contains(&format!("\r\n{header}\r\n")), "{sent}");
        }
    }

    #[tokio::test]
    async fn redirects_are_followed_only_on_request() {
        let (base, _requests) = server(answer).await;
        let host = LocalHost::default();
        let mut request = HttpRequest::new("GET", format!("{base}/redirect"), 2.0);
        assert_eq!(host.http(request.clone()).await.unwrap().status, 302);
        request.follow_redirects = true;
        assert_eq!(host.http(request).await.unwrap().status, 200);
    }

    #[tokio::test]
    async fn failures_have_the_names_httpx_gives_them() {
        let (base, _requests) = server(answer).await;
        let host = LocalHost::default();
        let failure = async |url: String, header: &str| {
            let request = HttpRequest::new("GET", url, 0.5).header("x-test", header);
            host.http(request).await.unwrap_err().shown()
        };
        assert_eq!(
            failure(format!("{base}/none"), "").await,
            "RemoteProtocolError: Server disconnected without sending a response."
        );
        assert_eq!(
            failure("http://127.0.0.1:1/".into(), "").await,
            "ConnectError: All connection attempts failed"
        );
        assert_eq!(
            failure("ftp://127.0.0.1/".into(), "").await,
            "UnsupportedProtocol: Request URL has an unsupported protocol 'ftp://'."
        );
        for value in ["é", "ends with a space ", "a\nb"] {
            let shown = failure(base.clone(), value).await;
            assert!(shown.starts_with("LocalProtocolError"), "{value}: {shown}");
        }
        assert_eq!(failure(format!("{base}/slow"), "").await, "ReadTimeout: ");
    }

    #[tokio::test]
    async fn local_names_and_ports_are_probed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = LocalHost::default();
        assert!(host.connects("127.0.0.1", port, 1.0).await);
        assert!(!host.connects("127.0.0.1", 1, 1.0).await);
        assert!(host.resolves("localhost").await);
        assert!(!host.resolves("no address").await);
        assert_eq!(host.full_name("no address").await, "no address");
        assert_eq!(run_text("no-such-program", vec![]).await, None);
    }

    #[test]
    fn full_names_come_from_the_first_dotted_alias() {
        let name = |line| canonical_name(line).unwrap();
        assert_eq!(name("192.0.2.1 host host.a.test\n"), "host.a.test");
        assert_eq!(name("192.0.2.1 host alias\n"), "host");
        assert_eq!(canonical_name(""), None);
    }
}
