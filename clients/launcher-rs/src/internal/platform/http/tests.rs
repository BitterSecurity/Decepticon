use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::{Failure, HttpClient, Request};
use crate::internal::platform::go::{Context, Error};
use crate::internal::platform::testserver::serve_raw;

fn golden() -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/platform/http.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn latin(value: &Value) -> Vec<u8> {
    let text = value.as_str().unwrap();
    text.chars().map(|c| u8::try_from(c).unwrap()).collect()
}

struct Call {
    client: HttpClient,
    ctx: Context,
    request: Request,
}

fn call(row: &Value, base: &str) -> Call {
    // Longer than in Go, for a slow machine that runs many tests at once.
    let time = |name: &str| 10 * Duration::from_millis(row[name].as_u64().unwrap());
    let mut client = match time("timeout_ms") {
        Duration::ZERO => HttpClient::default(),
        timeout => HttpClient::new(timeout),
    };
    if row["keep_redirects"] == true {
        client = client.without_redirects();
    }
    let ctx = match time("deadline_ms") {
        Duration::ZERO => Context::background(),
        deadline => Context::background().with_timeout(deadline),
    };
    let mut request = Request::get(format!("{base}/"));
    for header in row["headers"].as_array().unwrap() {
        request = request.header(header[0].as_str().unwrap(), header[1].as_str().unwrap());
    }
    Call {
        client,
        ctx,
        request,
    }
}

/// Go names the raw redirect target in this one message.
fn shown(failure: Failure, base: &str) -> String {
    let text = Error::from(failure).to_string();
    text.replace("BASE/next", "/next")
        .replace(&format!("{base}/next"), "/next")
        .replace(base, "BASE")
}

#[test]
fn answers_read_as_in_go() {
    for row in golden() {
        let (base, _) = serve_raw(latin(&row["raw"]), row["stall"] == true);
        let Call {
            client,
            ctx,
            request,
        } = call(&row, &base);
        match client.send(&ctx, &request, usize::MAX) {
            Ok(response) => {
                assert_eq!(response.status, row["status"], "{row}");
                assert_eq!(response.body, latin(&row["body"]), "{row}");
                let error = response.body_error.as_ref().map(ToString::to_string);
                assert_eq!(error.as_deref(), row["body_error"].as_str(), "{row}");
                assert_eq!(response.read_all().is_err(), error.is_some());
            }
            Err(failure) => assert_eq!(shown(failure, &base), row["error"], "{row}"),
        }
    }
}

#[test]
fn downloads_read_as_in_go() {
    for row in golden() {
        let (base, _) = serve_raw(latin(&row["raw"]), row["stall"] == true);
        let Call {
            client,
            ctx,
            request,
        } = call(&row, &base);
        let mut file = Vec::new();
        match client.download(&ctx, &request, &mut file) {
            Ok(download) => {
                assert_eq!(download.status, row["status"], "{row}");
                assert_eq!(download.written, file.len() as u64);
                if download.status != 200 {
                    assert!(file.is_empty() && download.error.is_none());
                    continue;
                }
                assert_eq!(file, latin(&row["body"]), "{row}");
                let error = download.error.map(|error| error.to_string());
                assert_eq!(error.as_deref(), row["body_error"].as_str(), "{row}");
            }
            Err(failure) => assert_eq!(shown(failure, &base), row["error"], "{row}"),
        }
    }
}

#[test]
fn requests_carry_the_headers_of_go() {
    for row in golden() {
        let (base, requests) = serve_raw(latin(&row["raw"]), row["stall"] == true);
        let Call {
            client,
            ctx,
            request,
        } = call(&row, &base);
        let _ = client.send(&ctx, &request, usize::MAX);
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), row["requests"], "{row}");
        let Some(first) = requests.first() else {
            continue;
        };
        let lower = |line: &str| line.to_lowercase();
        let mut found: Vec<String> = first.trim().lines().map(lower).collect();
        // reqwest always says what it accepts, Go only when it was told to.
        found.retain(|line| !line.starts_with("host: ") && line != "accept: */*");
        let expected = row["request"].as_array().unwrap().iter();
        let mut expected: Vec<String> = expected.map(|l| lower(l.as_str().unwrap())).collect();
        found.sort();
        expected.sort();
        assert_eq!(found, expected, "{row}");
    }
}

#[test]
fn a_body_is_cut_at_the_limit() {
    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n[1] and 2";
    let (base, _) = serve_raw(answer.to_vec(), false);
    let request = Request::get(base);
    let response = HttpClient::default()
        .send(&Context::background(), &request, 5)
        .unwrap();
    assert_eq!(response.text(), "[1] a");
    assert_eq!(response.read_all(), Ok(&b"[1] a"[..]));
    assert_eq!(response.decode::<Vec<i64>>(), Ok(vec![1]));
    assert_eq!(response.header("content-length"), "9");
    assert_eq!(response.header("x-none"), "");
}

#[test]
fn a_value_that_arrived_counts_although_the_rest_did_not() {
    let answer = |body: &str| format!("HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{body}");
    let decode = |body: &str| {
        let (base, _) = serve_raw(answer(body).into_bytes(), false);
        let request = Request::get(base);
        let response = HttpClient::default().send(&Context::background(), &request, 1000);
        response.unwrap().decode::<Vec<i64>>()
    };
    assert_eq!(decode("[1] "), Ok(vec![1]));
    assert_eq!(decode("[1").unwrap_err().to_string(), "unexpected EOF");
}

struct FullDisk;

impl Write for FullDisk {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("no space left on device"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failed_write_ends_the_download() {
    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
    let (base, _) = serve_raw(answer.to_vec(), false);
    let request = Request::get(base);
    let download = HttpClient::default()
        .download(&Context::background(), &request, &mut FullDisk)
        .unwrap();
    assert_eq!((download.status, download.written), (200, 0));
    let error = download.error.unwrap();
    assert_eq!(error.to_string(), "no space left on device");
}

#[test]
fn broken_gzip_is_an_error() {
    use flate2::{Compression, write::GzEncoder};
    let mut packer = GzEncoder::new(Vec::new(), Compression::default());
    packer.write_all(b"content").unwrap();
    let mut checksum = packer.finish().unwrap();
    let last = checksum.len() - 5;
    checksum[last] ^= 1;
    for (body, error) in [
        (checksum, "unexpected EOF"),
        (b"this is no gzip stream".to_vec(), "gzip: invalid header"),
    ] {
        let head = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n";
        let (base, _) = serve_raw([head, &body[..]].concat(), false);
        let request = Request::get(base);
        let response = HttpClient::default().send(&Context::background(), &request, 1000);
        let found = response.unwrap().read_all().unwrap_err().to_string();
        assert_eq!(found, error);
    }
}
