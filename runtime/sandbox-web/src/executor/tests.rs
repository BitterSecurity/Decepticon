use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::session_pool::RequestSpec;

#[derive(Deserialize)]
struct Fixture {
    addresses: HashMap<String, Vec<String>>,
    timeout: (i32, String, String),
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    url: String,
    profile_id: String,
    stdout: String,
    stdout_hex: Option<String>,
    #[serde(default)]
    stderr: String,
    stderr_hex: Option<String>,
    #[serde(default)]
    code: i32,
    #[serde(default)]
    selectors: Vec<String>,
    scope: Option<Vec<String>>,
    #[serde(default)]
    missing: Vec<String>,
    #[serde(default)]
    no_templates: bool,
    #[serde(default)]
    public_web: bool,
    #[serde(default)]
    allow_private: bool,
    #[serde(default)]
    fail_open: bool,
    device_class: Option<String>,
    timeout: Option<u64>,
    profile_dir: Option<PathBuf>,
    force: Option<String>,
    headless: Option<String>,
    expected: Value,
}

/// Python reads these envelopes as raw HTML and never checks their final URL.
const STRICTER: [&str; 3] = ["status words", "status list", "nan in envelope"];

#[derive(Clone, Default)]
struct Dns(HashMap<String, Vec<String>>);

impl DnsResolver for Dns {
    fn resolve(&self, host: &str, _: u16) -> Result<Vec<String>, String> {
        self.0.get(host).cloned().ok_or_else(|| "unknown".into())
    }
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../../tests/fixtures/executor.json")).expect("fixture")
}

/// The tests need an engagement session; the public-web one refuses a browser.
fn engagement() -> bool {
    !public_web_session()
}

fn sandbox(missing: &[String], templates: bool) -> (tempfile::TempDir, BrowserHost) {
    let directory = tempfile::tempdir().expect("directory");
    let root = directory.path().canonicalize().expect("path");
    std::fs::create_dir(root.join("templates")).expect("templates");
    if templates {
        for name in ["real", "mobile"] {
            let path = root.join(format!("templates/playwright_{name}_chrome.js"));
            std::fs::write(path, "").expect("template");
        }
    }
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake_node.sh");
    for name in ["node", "npx"] {
        if !missing.iter().any(|gone| gone == name) {
            std::os::unix::fs::symlink(&fake, root.join(name)).expect("fake node");
        }
    }
    let host = BrowserHost {
        templates: root.join("templates"),
        search_path: root.clone().into_os_string(),
        temp_dir: root,
        headless: true,
    };
    (directory, host)
}

fn answer(host: &BrowserHost, stdout: &[u8], stderr: &[u8], code: i32) {
    std::fs::write(host.temp_dir.join("stdout"), stdout).expect("stdout");
    std::fs::write(host.temp_dir.join("stderr"), stderr).expect("stderr");
    std::fs::write(host.temp_dir.join("code"), code.to_string()).expect("code");
}

fn bytes(text: &str, hex: Option<&str>) -> Vec<u8> {
    let Some(hex) = hex else {
        return text.as_bytes().to_vec();
    };
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
        .collect()
}

fn policy(case: &Case, dns: Dns) -> SafetyPolicy<Dns> {
    if case.public_web {
        SafetyPolicy::public_web(dns)
    } else {
        SafetyPolicy::new(dns, case.allow_private, case.fail_open)
    }
}

/// Runs a case and returns the result in the shape of the Python record.
async fn replay(case: &Case, dns: Dns) -> Value {
    let (_directory, mut host) = sandbox(&case.missing, !case.no_templates);
    let stderr = bytes(&case.stderr, case.stderr_hex.as_deref());
    answer(
        &host,
        &bytes(&case.stdout, case.stdout_hex.as_deref()),
        &stderr,
        case.code,
    );
    host.headless = !case.headless.as_deref().is_some_and(node::headful);
    let policy = policy(case, dns);
    let pool = SessionPool::new(case.allow_private);
    let in_scope = |url: &str| {
        let scope = case.scope.as_deref().unwrap_or_default();
        scope.iter().any(|part| url.contains(part))
    };
    let selectors: Vec<&str> = case.selectors.iter().map(String::as_str).collect();
    let outcome = run_playwright_fallback(
        &BrowserContext {
            host: &host,
            policy: &policy,
            catalog: &ProfileCatalog::bundled(),
            scope_check: case.scope.as_ref().map(|_| &in_scope as _),
            pool: Some(&pool),
        },
        &BrowserRequest {
            url: &case.url,
            profile_id: &case.profile_id,
            success_selectors: &selectors,
            device_class: match case.device_class.as_deref() {
                Some("mobile") => DeviceClass::Mobile,
                Some("desktop") => DeviceClass::Desktop,
                _ => DeviceClass::Auto,
            },
            timeout: case.timeout.unwrap_or(90),
            profile_dir: case.profile_dir.clone(),
            force_executor: case.force.as_deref(),
        },
    )
    .await;
    record(&host, outcome, pool.stats().sessions)
}

fn record(host: &BrowserHost, outcome: Result<(Attempt, String), String>, bridged: usize) -> Value {
    let mut result = match outcome {
        Err(raised) => json!({"raised": raised}),
        Ok((attempt, html)) => {
            let mut attempt = attempt.to_dict();
            attempt.as_object_mut().expect("map").remove("elapsed_s");
            json!({"attempt": attempt, "html": html})
        }
    };
    if let Ok(input) = std::fs::read_to_string(host.temp_dir.join("input")) {
        result["input"] = serde_json::from_str(&input).expect("input");
        let argument = std::fs::read_to_string(host.temp_dir.join("argument")).expect("argument");
        result["argument"] = json!(argument);
        let directory = std::fs::read_to_string(host.temp_dir.join("directory")).expect("pwd");
        assert_eq!(Path::new(directory.trim()), host.templates);
    }
    if bridged > 0 {
        result["bridged"] = json!(true);
    }
    let text = result.to_string();
    serde_json::from_str(&text.replace(&*host.temp_dir.to_string_lossy(), "<tmp>")).expect("json")
}

#[tokio::test]
async fn cases_match_recorded_python_results() {
    if !engagement() {
        return;
    }
    let fixture = fixture();
    let mut stricter = 0;
    for case in &fixture.cases {
        let mut expected = case.expected.clone();
        if let Some(bridged) = expected.get_mut("bridged") {
            *bridged = json!(true);
        }
        let actual = replay(case, Dns(fixture.addresses.clone())).await;
        if STRICTER.contains(&case.name.as_str()) {
            stricter += 1;
            assert_ne!(actual, expected, "{}", case.name);
            assert_eq!(expected["attempt"]["url"], case.url, "{}", case.name);
            assert_ne!(actual["attempt"]["url"], case.url, "{}", case.name);
        } else {
            assert_eq!(actual, expected, "{}", case.name);
        }
    }
    assert_eq!(stricter, STRICTER.len());
}

#[tokio::test]
async fn a_private_final_url_is_refused_despite_an_unreadable_status() {
    if !engagement() {
        return;
    }
    let mut fixture = fixture();
    let case = fixture
        .cases
        .iter_mut()
        .find(|case| case.name == "nan in envelope")
        .expect("case");
    for status in ["NaN", "\"many\"", "[1]", "{}", "-0.0"] {
        case.stdout =
            format!(r#"{{"html": "x", "finalUrl": "http://10.1.1.1/", "status": {status}}}"#);
        let result = replay(case, Dns::default()).await;
        assert_eq!(
            result["attempt"]["error"], "ssrf_blocked:ip_blocked:10.1.1.1",
            "{status}"
        );
        assert_eq!(result["html"], "", "{status}");
    }
}

#[tokio::test]
async fn a_slow_page_is_stopped() {
    let (code, stdout, stderr) = fixture().timeout;
    let (_directory, host) = sandbox(&[], true);
    answer(&host, b"late", b"", 0);
    std::fs::write(host.temp_dir.join("sleep"), "").expect("sleep");
    let node = host.node().expect("node");
    let started = Instant::now();
    let run = host
        .run(&node, "playwright_real_chrome.js", &json!({}), 1)
        .await;
    assert_eq!((run.code, run.stdout, run.stderr), (code, stdout, stderr));
    assert!(started.elapsed().as_secs() < 4);
}

#[tokio::test]
async fn a_node_that_reads_nothing_and_a_large_page_do_not_block() {
    let (_directory, host) = sandbox(&[], true);
    let input = json!({"url": "x".repeat(1 << 20)});
    let run = host
        .run(
            Path::new("/bin/echo"),
            "playwright_real_chrome.js",
            &input,
            10,
        )
        .await;
    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    answer(&host, "é".repeat(1 << 20).as_bytes(), b"", 0);
    let node = host.node().expect("node");
    let run = host
        .run(&node, "playwright_mobile_chrome.js", &input, 10)
        .await;
    assert_eq!((run.code, run.stdout.chars().count()), (0, 1 << 20));
}

async fn serve_one(listener: TcpListener) -> String {
    let (mut stream, _) = listener.accept().await.expect("connection");
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.expect("request");
        assert!(read > 0, "connection closed early");
        request.extend_from_slice(&chunk[..read]);
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .await
        .expect("response");
    String::from_utf8(request).expect("request text")
}

/// The point of the bridge: the next plain HTTP request to the host carries
/// the cookies and the user agent of the browser.
#[tokio::test]
async fn browser_cookies_reach_the_next_http_request() {
    if !engagement() || !pool_enabled() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let url = format!("http://{}/page", listener.local_addr().expect("address"));
    let (_directory, host) = sandbox(&[], true);
    let cookie = |name: &str, domain: &str, host_only: Value| {
        json!({"name": name, "value": "1", "domain": domain, "path": "/",
               "secure": false, "hostOnly": host_only})
    };
    let page = json!({
        "html": "x".repeat(4000), "finalUrl": url, "status": 200, "userAgent": "Browser/1",
        "cookies": [cookie("mine", "127.0.0.1", json!(true)),
                    cookie("foreign", "127.0.0.2", json!(true)),
                    cookie("unclear", "127.0.0.1", Value::Null),
                    {"name": 5, "value": "1"}, "text"],
    });
    answer(&host, page.to_string().as_bytes(), b"", 0);
    let policy = SafetyPolicy::new(Dns::default(), true, false);
    let pool = SessionPool::new(true);
    let (attempt, _) = run_playwright_fallback(
        &BrowserContext {
            host: &host,
            policy: &policy,
            catalog: &ProfileCatalog::bundled(),
            scope_check: None,
            pool: Some(&pool),
        },
        &BrowserRequest {
            url: &url,
            profile_id: "unknown_challenge",
            success_selectors: &[],
            device_class: DeviceClass::Auto,
            timeout: 20,
            profile_dir: None,
            force_executor: None,
        },
    )
    .await
    .expect("attempt");
    assert_eq!(attempt.verdict, "weak_ok");
    let spec = RequestSpec {
        url: &url,
        profile: "chrome",
        referer: None,
        headers: &[],
        timeout: std::time::Duration::from_secs(10),
        max_redirects: 0,
    };
    let (request, response) = tokio::join!(serve_one(listener), pool.request(&policy, None, spec));
    response.expect("response");
    let lines: Vec<String> = request.lines().map(str::to_lowercase).collect();
    assert!(lines.contains(&"cookie: mine=1".to_owned()), "{request}");
    assert!(
        lines.contains(&"user-agent: browser/1".to_owned()),
        "{request}"
    );
}
