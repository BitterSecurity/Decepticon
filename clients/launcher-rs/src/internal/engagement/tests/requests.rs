use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::auth::with_api_token;
use super::super::discovery::{DiscoveryConfig, fetch_ct_subdomains, fetch_passive_dns};
use super::super::transcript::latest_run_engagement_name;
use super::super::{
    cancel_run, default_logs_client, find_active_run, find_busy_thread, resolve_thread_id,
};
use super::{golden, strings};
use crate::internal::platform::go::{Context, ErrorKind};
use crate::internal::platform::http::{HttpClient, Request as ClientRequest};
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{Reply, Request, refusing, reply, serve};

const THREAD: &str = "01a16679-e6af-4d09-a238-57ae6af4e79c";

fn shown(request: &Request) -> String {
    let mut text = request.line.trim_end_matches(" HTTP/1.1").to_owned();
    for name in [
        "user-agent",
        "content-type",
        "content-length",
        "accept-encoding",
    ] {
        if let Some((_, value)) = request.headers.iter().find(|(found, _)| found == name) {
            text.push_str(&format!("\n{name}: {value}"));
        }
    }
    format!("{text}\n\n{}", request.body)
}

#[test]
fn requests_match_go() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let base = serve(move |request| {
        log.lock().unwrap().push(shown(request));
        reply(500, "")
    });
    let (ctx, client) = (Context::background(), HttpClient::default());
    let config = DiscoveryConfig {
        ct_base_url: format!("{base}/"),
        dns_base_url: format!("{base}/hostsearch/"),
        client: client.clone(),
    };
    let api = format!("{base}/api/");
    find_active_run(&ctx, &client, &format!("{base}//"), THREAD).unwrap_err();
    cancel_run(&ctx, &client, &base, THREAD, "run 1").unwrap_err();
    find_busy_thread(&ctx, &client, &format!("{base}/")).unwrap_err();
    resolve_thread_id(&ctx, &client, &api, "acme").unwrap_err();
    resolve_thread_id(&ctx, &client, &base, &format!(" {THREAD} ")).unwrap_err();
    latest_run_engagement_name(&ctx, &client, &base, THREAD).unwrap_err();
    fetch_ct_subdomains(&ctx, &config, "a-b.example.com").unwrap_err();
    fetch_passive_dns(&ctx, &config, "x_y.example.com").unwrap_err();
    let expected = strings(&golden("requests.json")["requests"]);
    assert_eq!(*seen.lock().unwrap(), expected);
}

#[test]
fn a_later_command_finds_the_token_in_the_settings() {
    const TOKEN: &str = "DECEPTICON_QUANTUM_API_TOKEN";
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".env"), format!("{TOKEN}=saved\n")).unwrap();
    env.set("DECEPTICON_HOME", home.path()).unset(TOKEN);
    let run = r#"[{"run_id":"run-1","status":"running","assistant_id":"decepticon"}]"#;
    let base = serve(move |request| {
        let sent = request
            .headers
            .iter()
            .any(|(name, value)| name == "x-api-key" && value == "saved");
        match (sent, request.line.starts_with("GET ")) {
            (true, true) => reply(200, run),
            (true, false) => reply(204, ""),
            _ => reply(401, ""),
        }
    });
    let (ctx, client) = (Context::background(), default_logs_client());
    let found = find_active_run(&ctx, &client, &base, THREAD).unwrap();
    assert_eq!(found.unwrap().run_id, "run-1");
    cancel_run(&ctx, &client, &base, THREAD, "run-1").unwrap();
    // As in Compose, an empty variable wins over the file.
    env.set(TOKEN, "");
    find_active_run(&ctx, &client, &base, THREAD).unwrap_err();
}

#[test]
fn only_this_machine_gets_the_token() {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_QUANTUM_API_TOKEN", "secret");
    for (url, sent) in [
        ("http://127.0.0.1:2024/threads", true),
        ("http://[::1]:2024/threads", true),
        ("http://LOCALHOST:2024/threads", true),
        ("https://remote.example/threads", false),
        ("http://localhost.example/threads", false),
        ("ftp://localhost/threads", false),
        ("no url", false),
    ] {
        let request = with_api_token(ClientRequest::get(url));
        let plain = ClientRequest::get(url);
        assert_eq!(
            format!("{request:?}") != format!("{plain:?}"),
            sent,
            "{url}"
        );
    }
}

#[test]
fn a_redirect_does_not_get_the_token() {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_QUANTUM_API_TOKEN", "secret");
    let seen = Arc::new(Mutex::new(0));
    let count = Arc::clone(&seen);
    let elsewhere = serve(move |_| {
        *count.lock().unwrap() += 1;
        reply(200, "[]")
    });
    let base = serve(move |_| Reply {
        headers: format!("Location: {elsewhere}\r\n"),
        ..reply(302, "")
    });
    let (ctx, client) = (Context::background(), default_logs_client());
    find_active_run(&ctx, &client, &base, THREAD).unwrap_err();
    assert_eq!(*seen.lock().unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn failed_requests_read_as_in_go() {
    let expected = &golden("requests.json")["errors"];
    let (ctx, client) = (Context::background(), HttpClient::default());
    let closed = refusing();
    let address = closed.local_addr().unwrap().to_string();
    let base = format!("http://{address}");
    let search = |base: &str| find_busy_thread(&ctx, &client, base).map(drop);
    for (name, found) in [
        (
            "run",
            find_active_run(&ctx, &client, &base, THREAD).map(drop),
        ),
        ("cancel", cancel_run(&ctx, &client, &base, THREAD, "r")),
        (
            "state",
            crate::internal::engagement::fetch_thread_state(&ctx, &client, &base, THREAD).map(drop),
        ),
        ("search", search(&base)),
        (
            "empty",
            resolve_thread_id(&ctx, &client, &base, " ").map(drop),
        ),
        ("bad_url", search("http://a b")),
        ("scheme", search("ftp://x")),
        ("no_host", search("http://")),
    ] {
        let error = found.unwrap_err().to_string().replace(&address, "ADDR");
        assert_eq!(error, expected[name], "{name}");
    }
}

#[test]
fn a_silent_server_ends_with_the_deadline_that_came_first() {
    let expected = &golden("requests.json")["errors"];
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap().to_string();
    let base = format!("http://{address}");
    let (ctx, short) = (Context::background(), Duration::from_millis(50));
    let (cancelled, flag) = ctx.with_cancel();
    flag.cancel();
    for (name, ctx, client, kind) in [
        (
            "client_timeout",
            ctx.clone(),
            HttpClient::new(short),
            ErrorKind::DeadlineExceeded,
        ),
        (
            "context_timeout",
            ctx.with_timeout(short),
            HttpClient::default(),
            ErrorKind::DeadlineExceeded,
        ),
        (
            "cancelled",
            cancelled,
            HttpClient::default(),
            ErrorKind::Canceled,
        ),
    ] {
        let error = find_busy_thread(&ctx, &client, &base).unwrap_err();
        let text = error.to_string().replace(&address, "SLOW");
        assert_eq!(text, expected[name], "{name}");
        assert_eq!(error.kind(), kind, "{name}");
    }
}

#[test]
fn a_compressed_reply_is_unpacked() {
    use std::io::Write as _;
    let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    packer.write_all(br#"[{"thread_id":"packed"}]"#).unwrap();
    let body = packer.finish().unwrap();
    let base = serve(move |_| Reply {
        status: 200,
        headers: "Content-Encoding: gzip\r\n".to_owned(),
        body: body.clone(),
    });
    let found = find_busy_thread(&Context::background(), &HttpClient::default(), &base);
    assert_eq!(found.as_deref(), Ok("packed"));
}

#[test]
fn a_proxy_is_used_except_for_this_computer_and_listed_hosts() {
    let proxy = serve(|request| {
        let through = request.line.starts_with("POST http://");
        assert!(through, "{}", request.line);
        reply(200, r#"[{"thread_id":"proxied"}]"#)
    });
    let direct = serve(|_| reply(200, r#"[{"thread_id":"direct"}]"#));
    let mut env = TestEnv::lock();
    for name in [
        "NO_PROXY",
        "no_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "REQUEST_METHOD",
    ] {
        env.unset(name);
    }
    env.set("HTTP_PROXY", &proxy);
    let (ctx, client) = (
        Context::background(),
        HttpClient::new(Duration::from_secs(5)),
    );
    let find = |base: &str| find_busy_thread(&ctx, &client, base);
    assert_eq!(find("http://graph.invalid").as_deref(), Ok("proxied"));
    assert_eq!(find(&direct).as_deref(), Ok("direct"));
    env.set("NO_PROXY", "graph.invalid");
    assert!(find("http://graph.invalid").is_err());
    env.unset("NO_PROXY").set("REQUEST_METHOD", "GET");
    assert!(find("http://graph.invalid").is_err());
}
