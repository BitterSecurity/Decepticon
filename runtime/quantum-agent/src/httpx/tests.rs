//! Replays recorded loopback exchanges: the same raw responses go to the ported
//! tools, and the bytes they send and the text they return must match Python's.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::*;

pub(crate) struct Case {
    pub(crate) recorded: Value,
    pub(crate) port: u16,
    requests: mpsc::Receiver<String>,
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| u8::try_from(u32::from(ch)).unwrap())
        .collect()
}

fn is_complete(request: &[u8]) -> bool {
    let text: String = request.iter().map(|byte| char::from(*byte)).collect();
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let head = head.to_lowercase();
    if head.contains("\r\ntransfer-encoding:") {
        return body.ends_with("0\r\n\r\n");
    }
    let length = head
        .split("\r\ncontent-length: ")
        .nth(1)
        .and_then(|rest| rest.split("\r\n").next())
        .and_then(|digits| digits.parse::<usize>().ok());
    length.is_none_or(|length| body.len() >= length)
}

/// With `peek`, the request stays unread, so that closing resets the connection.
fn read_request(stream: &mut TcpStream, peek: bool) -> Vec<u8> {
    let mut request = Vec::new();
    let mut chunk = [0; 65536];
    stream
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    while !is_complete(&request) {
        if peek {
            let count = stream.peek(&mut chunk).unwrap();
            request = chunk[..count].to_vec();
            continue;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => request.extend(&chunk[..count]),
        }
    }
    request
}

fn serve(
    listener: &TcpListener,
    port: u16,
    responses: VecDeque<String>,
    sender: &mpsc::Sender<String>,
) {
    let mut responses = responses;
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let reset = responses
            .front()
            .is_some_and(|response| response == "RESET");
        let request = read_request(&mut stream, reset);
        let text: String = request.iter().map(|byte| char::from(*byte)).collect();
        if text == "STOP" {
            return;
        }
        sender
            .send(text.replace(&port.to_string(), "PORT"))
            .unwrap();
        let response = responses.pop_front().unwrap_or_default();
        if !reset {
            // The client may have given up already, as in the recording.
            drop(stream.write_all(&latin1(&response.replace("PORT", &port.to_string()))));
        }
    }
}

impl Case {
    fn start(recorded: Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let responses = recorded["responses"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|response| response.as_str().unwrap().to_owned())
            .collect();
        let (sender, requests) = mpsc::channel();
        std::thread::spawn(move || serve(&listener, port, responses, &sender));
        Self {
            recorded,
            port,
            requests,
        }
    }

    pub(crate) fn with_port(&self, text: &str) -> String {
        text.replace("PORT", &self.port.to_string())
    }

    pub(crate) fn env(&self) -> Vec<(String, String)> {
        let env = self.recorded["env"].as_object().into_iter().flatten();
        env.map(|(name, value)| (name.clone(), self.with_port(value.as_str().unwrap())))
            .collect()
    }

    pub(crate) fn steps(&self) -> Vec<(String, Map<String, Value>)> {
        let steps = self.recorded["steps"].as_array().unwrap();
        steps
            .iter()
            .map(|step| {
                let args = step["args"].as_object().unwrap().iter();
                let args = args.map(|(name, value)| match value {
                    Value::String(text) => (name.clone(), json!(self.with_port(text))),
                    other => (name.clone(), other.clone()),
                });
                (step["tool"].as_str().unwrap().into(), args.collect())
            })
            .collect()
    }

    fn mask(&self, text: &str) -> String {
        let text = text.replace(&self.port.to_string(), "PORT");
        // A resolver without a network says "try again" for an unknown name.
        let text = text.replace(
            "[Errno -3] Temporary failure in name resolution",
            "[Errno -2] Name or service not known",
        );
        let ids = Regex::new(r#"("(?:id|request_id)": ")[0-9a-f]{12}""#).unwrap();
        let text = ids.replace_all(&text, "${1}ID\"");
        let times = Regex::new(r#"("elapsed_ms": )[-0-9.e]+"#).unwrap();
        times.replace_all(&text, "${1} 0").into_owned()
    }

    pub(crate) fn reply(&self, result: Result<String, Fail>) -> Value {
        match result {
            Ok(text) => json!({"text": self.mask(&text)}),
            Err(Fail::Py(kind, message)) => json!({"raises": [kind, self.mask(&message)]}),
            Err(other) => panic!("{other:?}"),
        }
    }

    /// Compare with the recording; returns what differs.
    fn differences(&self, replies: &[Value]) -> Vec<String> {
        let mut stop = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stop.write_all(b"STOP").unwrap();
        drop(stop);
        let requests: Vec<Value> = self.requests.iter().map(Value::from).collect();
        [("requests", json!(requests)), ("replies", json!(replies))]
            .into_iter()
            .filter(|(key, actual)| self.recorded[*key] != *actual)
            .map(|(key, actual)| {
                format!(
                    "{} {key}:\n  rust   {actual}\n  python {}",
                    self.recorded["name"], self.recorded[key]
                )
            })
            .collect()
    }
}

/// Run `play` on every recorded case and fail with all differences at once.
pub(crate) async fn replay<F, Out>(fixture: &str, play: F)
where
    F: Fn(std::rc::Rc<Case>) -> Out,
    Out: Future<Output = Vec<Value>>,
{
    let recorded: Value = serde_json::from_str(fixture).unwrap();
    let cases = recorded["cases"].as_array().unwrap().clone();
    assert!(!cases.is_empty());
    let mut wrong = Vec::new();
    for recorded in cases {
        let case = std::rc::Rc::new(Case::start(recorded));
        let replies = play(case.clone()).await;
        wrong.extend(case.differences(&replies));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn options(timeout: Duration, flavor: Flavor) -> Options {
    Options {
        connect_timeout: timeout,
        timeout,
        verify: true,
        follow_redirects: false,
        flavor,
    }
}

async fn failure(options: Options, url: &str) -> String {
    let client = Client::with_env(options, Vec::new()).unwrap();
    let reply = client
        .request("GET", url, Ok(Vec::new()), Body::Raw(Vec::new()))
        .await;
    crate::python_object::error_line(&reply.err().unwrap())
}

#[tokio::test]
async fn a_silent_server_times_out_with_the_text_of_each_client() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let wait = Duration::from_millis(50);
    assert_eq!(
        failure(options(wait, Flavor::Async), &url).await,
        "ReadTimeout: "
    );
    assert_eq!(
        failure(options(wait, Flavor::Sync), &url).await,
        "ReadTimeout: timed out"
    );
}

#[tokio::test]
async fn text_follows_the_charset_of_the_response() {
    let text = |charset: &str, content: &[u8]| {
        Response {
            status: 200,
            reason: String::new(),
            headers: vec![("content-type".into(), format!("text/html; {charset}"))],
            content: content.into(),
        }
        .text()
    };
    assert_eq!(text("x=y", b"\xc3\xa9\xff"), "\u{e9}\u{fffd}");
    assert_eq!(text("charset=ISO-8859-1", b"\xe9\x80"), "\u{e9}\u{80}");
    assert_eq!(text("charset=\"ascii\"", b"a\xe9"), "a\u{fffd}");
    assert_eq!(text("charset=shift_jis", b"\x82\xa0"), "\u{3042}");
    assert_eq!(text("charset=nonsense", b"\xc3\xa9"), "\u{e9}");
}
