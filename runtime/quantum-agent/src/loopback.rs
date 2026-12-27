//! A scripted HTTP server on loopback, for tests.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// One request that the server got.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
}

impl Seen {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        let found = headers.find(|(field, _)| field.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Default)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) reason: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    pub(crate) delay: Duration,
}

pub(crate) type Log = Arc<Mutex<Vec<Seen>>>;
type Answer = Arc<dyn Fn(&Seen) -> Option<Reply> + Send + Sync>;

async fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut data = Vec::new();
    loop {
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer).await.ok()?;
        data.extend_from_slice(&buffer[..count]);
        if let Some(seen) = parse(&String::from_utf8_lossy(&data)) {
            return Some(seen);
        }
        if count == 0 {
            return None;
        }
    }
}

/// The request in `text`, once all of it is there.
fn parse(text: &str) -> Option<Seen> {
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let headers = lines.filter_map(|line| line.split_once(": "));
    let seen = Seen {
        method: first.next()?.into(),
        path: first.next()?.into(),
        headers: headers
            .map(|(name, value)| (name.into(), value.into()))
            .collect(),
        body: body.into(),
    };
    let length = seen.header("content-length").unwrap_or("0");
    (body.len() >= length.parse().ok()?).then_some(seen)
}

async fn talk(mut stream: TcpStream, answer: Answer, log: Log) {
    let Some(seen) = read_request(&mut stream).await else {
        return;
    };
    log.lock().unwrap().push(seen.clone());
    let Some(reply) = answer(&seen) else {
        return;
    };
    tokio::time::sleep(reply.delay).await;
    let mut text = format!("HTTP/1.1 {} {}\r\n", reply.status, reply.reason);
    for (name, value) in &reply.headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    let length = reply.body.len();
    text.push_str(&format!(
        "Connection: close\r\nContent-Length: {length}\r\n\r\n"
    ));
    text.push_str(&reply.body);
    // A client that timed out is gone.
    drop(stream.write_all(text.as_bytes()).await);
}

/// Serves on a free port of `host`. No answer closes the connection.
pub(crate) async fn serve(
    host: &str,
    answer: impl Fn(&Seen) -> Option<Reply> + Send + Sync + 'static,
) -> (SocketAddr, Log) {
    let listener = TcpListener::bind((host, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (log, answer) = (Log::default(), Arc::new(answer) as Answer);
    let shared = log.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(talk(stream, answer.clone(), shared.clone()));
        }
    });
    (address, log)
}

/// An address of `host` where nothing listens.
pub(crate) async fn closed_address(host: &str) -> SocketAddr {
    let listener = TcpListener::bind((host, 0)).await.unwrap();
    listener.local_addr().unwrap()
}
