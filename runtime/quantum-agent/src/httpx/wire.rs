//! HTTP/1.1 framing with the checks, leniency and messages of Python's `h11`.

use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{Flavor, Header};
use crate::python_object::bytes_repr;
use crate::python_tool::python_error;

const MAX_INCOMPLETE: usize = 100 * 1024;

pub(super) trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

pub(super) struct Wire {
    stream: Box<dyn Stream>,
    buffer: Vec<u8>,
    timeout: Duration,
    flavor: Flavor,
}

pub(super) struct Head {
    pub(super) status: u16,
    pub(super) reason: Vec<u8>,
    pub(super) headers: Vec<Header>,
}

/// How the end of a message body is found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    Length(u128),
    Chunked,
    UntilClose,
    Upgraded,
}

/// A response whose head has been read.
pub(super) struct Exchange {
    pub(super) head: Head,
    framing: Framing,
    wire: Wire,
}

fn remote(message: impl Into<String>) -> Fail {
    python_error("RemoteProtocolError", message)
}

fn local(message: impl Into<String>) -> Fail {
    python_error("LocalProtocolError", message)
}

fn is_token(text: &[u8]) -> bool {
    !text.is_empty()
        && text
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-!#$%&'*+.^_`|~".contains(byte))
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// Visible bytes, with blanks only between them.
fn is_field_value(value: &[u8]) -> bool {
    let has_blank_end =
        value.first().copied().is_some_and(is_blank) || value.last().copied().is_some_and(is_blank);
    !has_blank_end && !value.iter().any(|byte| matches!(byte, 0 | 0x0a..=0x0d))
}

fn trim_blanks(mut value: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = value
        && is_blank(*first)
    {
        value = rest;
    }
    while let [rest @ .., last] = value
        && is_blank(*last)
    {
        value = rest;
    }
    value
}

fn content_length(value: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut lengths: Vec<&[u8]> = value
        .split(|byte| *byte == b',')
        .map(<[u8]>::trim_ascii)
        .collect();
    lengths.dedup();
    let &[length] = lengths.as_slice() else {
        return Err("conflicting Content-Length headers");
    };
    if length.is_empty() || length.len() > 20 || !length.iter().all(u8::is_ascii_digit) {
        return Err("bad Content-Length");
    }
    Ok(length.into())
}

/// h11's `normalize_and_validate` for the two framing headers.
fn normalize(headers: Vec<Header>) -> Result<Vec<Header>, &'static str> {
    let mut length: Option<Vec<u8>> = None;
    let mut encoded = false;
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let value = if name.eq_ignore_ascii_case(b"content-length") {
            let value = content_length(&value)?;
            match &length {
                Some(seen) if *seen == value => continue,
                Some(_) => return Err("conflicting Content-Length headers"),
                None => length = Some(value.clone()),
            }
            value
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if encoded {
                return Err("multiple Transfer-Encoding headers");
            }
            encoded = true;
            if !value.eq_ignore_ascii_case(b"chunked") {
                return Err("Only Transfer-Encoding: chunked is supported");
            }
            b"chunked".to_vec()
        } else {
            value
        };
        out.push((name, value));
    }
    Ok(out)
}

fn framing(headers: &[Header]) -> Option<Framing> {
    if super::find(headers, "transfer-encoding").is_some() {
        return Some(Framing::Chunked);
    }
    let length = super::find(headers, "content-length")?;
    std::str::from_utf8(length)
        .ok()?
        .parse()
        .ok()
        .map(Framing::Length)
}

/// The request line and headers, `Host` first.
fn encode_head(
    method: &str,
    target: &str,
    headers: Vec<Header>,
) -> Result<(Vec<u8>, Vec<Header>), Fail> {
    for (name, value) in &headers {
        if !is_token(name) {
            return Err(local(format!("Illegal header name {}", bytes_repr(name))));
        }
        if !is_field_value(value) {
            return Err(local(format!("Illegal header value {}", bytes_repr(value))));
        }
    }
    let headers = normalize(headers).map_err(local)?;
    let is_host = |header: &&Header| header.0.eq_ignore_ascii_case(b"host");
    match headers.iter().filter(is_host).count() {
        0 => return Err(local("Missing mandatory Host: header")),
        1 => {}
        _ => return Err(local("Found multiple Host: headers")),
    }
    if !is_token(method.as_bytes()) {
        return Err(local("Illegal method characters"));
    }
    if target.is_empty() || !target.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(local("Illegal target characters"));
    }
    let mut out = format!("{method} {target} HTTP/1.1\r\n").into_bytes();
    let rest = headers.iter().filter(|header| !is_host(header));
    for (name, value) in headers.iter().filter(is_host).chain(rest) {
        out.extend([name, b": ".as_slice(), value, b"\r\n"].concat());
    }
    out.extend(b"\r\n");
    Ok((out, headers))
}

/// Unfold continuation lines and split each header at its colon.
fn decode_header_lines(lines: &[Vec<u8>]) -> Result<Vec<Header>, Fail> {
    let mut unfolded: Vec<Vec<u8>> = Vec::new();
    for line in lines {
        if !line.first().copied().is_some_and(is_blank) {
            unfolded.push(line.clone());
            continue;
        }
        let last = unfolded
            .last_mut()
            .ok_or_else(|| remote("continuation line at start of headers"))?;
        let text = line.iter().position(|byte| !is_blank(*byte));
        last.push(b' ');
        last.extend(&line[text.unwrap_or(line.len())..]);
    }
    unfolded.iter().map(|line| header_field(line)).collect()
}

fn header_field(line: &[u8]) -> Result<Header, Fail> {
    let colon = line.iter().position(|byte| *byte == b':');
    let (name, value) = line.split_at(colon.unwrap_or(line.len()));
    let value = trim_blanks(value.get(1..).unwrap_or_default());
    if colon.is_none() || !is_token(name) || !is_field_value(value) {
        let line = bytes_repr(line);
        return Err(remote(format!("illegal header line: bytearray({line})")));
    }
    Ok((name.into(), value.into()))
}

fn status_line(line: &[u8]) -> Option<(u16, Vec<u8>)> {
    let rest = line.strip_prefix(b"HTTP/")?;
    let (version, rest) = rest.split_at_checked(3)?;
    let (gap, rest) = rest.split_at_checked(1)?;
    let (status, reason) = rest.split_at_checked(3)?;
    let is_version =
        version[0].is_ascii_digit() && version[1] == b'.' && version[2].is_ascii_digit();
    let reason = match reason {
        [] => reason,
        [b' ', text @ ..] if !text.iter().any(|byte| matches!(byte, 0 | 0x0a..=0x0d)) => text,
        _ => return None,
    };
    if !is_version || gap != b" " || !status.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let status = std::str::from_utf8(status).ok()?.parse().ok()?;
    Some((status, reason.into()))
}

/// Python `str(error)` for an `OSError`.
pub(super) fn errno_text(error: &std::io::Error) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(number) => {
            let reason = text.split(" (os error").next().unwrap_or(&text);
            format!("[Errno {number}] {reason}")
        }
        None => text,
    }
}

fn read_error(error: &std::io::Error, flavor: Flavor) -> Fail {
    let text = match flavor {
        Flavor::Async => String::new(),
        Flavor::Sync => errno_text(error),
    };
    python_error("ReadError", text)
}

/// The text httpx gives a timeout.
pub(super) fn timeout_text(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::Async => "",
        Flavor::Sync => "timed out",
    }
}

impl Wire {
    pub(super) fn new(stream: Box<dyn Stream>, timeout: Duration, flavor: Flavor) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
            timeout,
            flavor,
        }
    }

    pub(super) fn into_stream(self) -> Box<dyn Stream> {
        self.stream
    }

    /// Send one request and read the head of its response.
    pub(super) async fn exchange(
        mut self,
        method: &str,
        target: &str,
        headers: Vec<Header>,
        body: &[u8],
    ) -> Result<Exchange, Fail> {
        let (head, headers) = encode_head(method, target, headers)?;
        let alive = self.write(&head).await?;
        let declared = framing(&headers).unwrap_or(Framing::Length(0));
        self.write_body(declared, body, alive).await?;
        let upgrade = super::find(&headers, "upgrade").is_some();
        let head = self.read_head(upgrade).await?;
        let empty = matches!(head.status, 204 | 304)
            || method == "HEAD"
            || (method == "CONNECT" && (200..300).contains(&head.status));
        let framing = if head.status == 101 {
            Framing::Upgraded
        } else if empty {
            Framing::Length(0)
        } else {
            framing(&head.headers).unwrap_or(Framing::UntilClose)
        };
        Ok(Exchange {
            head,
            framing,
            wire: self,
        })
    }

    /// False when the peer has closed: like httpx, go on and read what it said.
    async fn write(&mut self, data: &[u8]) -> Result<bool, Fail> {
        let send = async {
            self.stream.write_all(data).await?;
            self.stream.flush().await
        };
        match tokio::time::timeout(self.timeout, send).await {
            Ok(sent) => Ok(sent.is_ok()),
            Err(_) => Err(python_error("WriteTimeout", timeout_text(self.flavor))),
        }
    }

    async fn write_body(
        &mut self,
        declared: Framing,
        body: &[u8],
        alive: bool,
    ) -> Result<(), Fail> {
        if !alive {
            return Ok(());
        }
        let length = body.len() as u128;
        match declared {
            Framing::Length(declared) if length > declared => {
                Err(local("Too much data for declared Content-Length"))
            }
            Framing::Length(declared) => {
                let alive = self.write(body).await?;
                if alive && length < declared {
                    return Err(local("Too little data for declared Content-Length"));
                }
                Ok(())
            }
            _ => {
                let mut chunks = Vec::new();
                if !body.is_empty() {
                    chunks = format!("{:x}\r\n", body.len()).into_bytes();
                    chunks.extend(body);
                    chunks.extend(b"\r\n");
                }
                chunks.extend(b"0\r\n\r\n");
                self.write(&chunks).await.map(drop)
            }
        }
    }

    /// Append what the peer sends next; false at the end of the stream.
    async fn fill(&mut self) -> Result<bool, Fail> {
        let read = self.stream.read_buf(&mut self.buffer);
        match tokio::time::timeout(self.timeout, read).await {
            Err(_) => Err(python_error("ReadTimeout", timeout_text(self.flavor))),
            Ok(Ok(count)) => Ok(count > 0),
            // A TLS peer that skips close_notify: OpenSSL reports a plain end here.
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
            Ok(Err(error)) => Err(read_error(&error, self.flavor)),
        }
    }

    fn check_size(&self) -> Result<(), Fail> {
        if self.buffer.len() > MAX_INCOMPLETE {
            Err(remote("Receive buffer too long"))
        } else {
            Ok(())
        }
    }

    /// The lines up to the first blank line, or `None` if it has not arrived.
    fn take_lines(&mut self) -> Option<Vec<Vec<u8>>> {
        for blank in [b"\n".as_slice(), b"\r\n"] {
            if self.buffer.starts_with(blank) {
                self.buffer.drain(..blank.len());
                return Some(Vec::new());
            }
        }
        let end = (0..self.buffer.len()).find_map(|at| {
            let rest = &self.buffer[at..];
            let blank = [b"\n\n".as_slice(), b"\n\r\n"];
            blank
                .iter()
                .find(|blank| rest.starts_with(blank))
                .map(|blank| at + blank.len())
        })?;
        let block: Vec<u8> = self.buffer.drain(..end).collect();
        let mut lines: Vec<Vec<u8>> = block
            .split(|byte| *byte == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line).to_vec())
            .collect();
        lines.truncate(lines.len().saturating_sub(2));
        Some(lines)
    }

    async fn read_head(&mut self, upgrade: bool) -> Result<Head, Fail> {
        loop {
            let lines = loop {
                if let Some(lines) = self.take_lines() {
                    break lines;
                }
                if self.buffer.first().is_some_and(|byte| *byte < 0x21) {
                    return Err(remote("illegal request line"));
                }
                self.check_size()?;
                if !self.fill().await? {
                    return Err(remote("Server disconnected without sending a response."));
                }
            };
            let head = parse_head(&lines)?;
            if head.status == 101 && !upgrade {
                return Err(remote(
                    "Received server _SWITCH_UPGRADE event without a pending proposal",
                ));
            }
            if head.status == 101 || head.status >= 200 {
                return Ok(head);
            }
        }
    }

    async fn read_length(&mut self, length: u128) -> Result<Vec<u8>, Fail> {
        while (self.buffer.len() as u128) < length {
            if !self.fill().await? {
                return Err(remote(format!(
                    "peer closed connection without sending complete message body (received {} bytes, expected {length})",
                    self.buffer.len()
                )));
            }
        }
        let length = usize::try_from(length).unwrap_or(self.buffer.len());
        Ok(self.buffer.drain(..length).collect())
    }

    async fn fill_chunk(&mut self) -> Result<(), Fail> {
        if self.fill().await? {
            return Ok(());
        }
        Err(remote(
            "peer closed connection without sending complete message body (incomplete chunked read)",
        ))
    }

    async fn chunk_size(&mut self) -> Result<usize, Fail> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|pair| pair == b"\r\n") {
                let line: Vec<u8> = self.buffer.drain(..end + 2).collect();
                return parse_chunk_size(&line).ok_or_else(|| {
                    remote(format!(
                        "illegal chunk header: bytearray({})",
                        bytes_repr(&line)
                    ))
                });
            }
            self.check_size()?;
            self.fill_chunk().await?;
        }
    }

    async fn chunk_footer(&mut self) -> Result<(), Fail> {
        let mut expected = b"\r\n".as_slice();
        while !expected.is_empty() {
            while self.buffer.is_empty() {
                self.fill_chunk().await?;
            }
            let count = expected.len().min(self.buffer.len());
            let data: Vec<u8> = self.buffer.drain(..count).collect();
            if !expected.starts_with(&data) {
                return Err(remote(format!(
                    "malformed chunk footer: bytearray({}) (expected {})",
                    bytes_repr(&data),
                    bytes_repr(expected)
                )));
            }
            expected = &expected[count..];
        }
        Ok(())
    }

    async fn read_chunks(&mut self) -> Result<Vec<u8>, Fail> {
        let mut body = Vec::new();
        loop {
            let mut left = self.chunk_size().await?;
            if left == 0 {
                break;
            }
            while left > 0 {
                if self.buffer.is_empty() {
                    self.fill_chunk().await?;
                }
                let count = left.min(self.buffer.len());
                body.extend(self.buffer.drain(..count));
                left -= count;
            }
            self.chunk_footer().await?;
        }
        loop {
            if let Some(lines) = self.take_lines() {
                normalize(decode_header_lines(&lines)?).map_err(remote)?;
                return Ok(body);
            }
            self.check_size()?;
            self.fill_chunk().await?;
        }
    }
}

fn parse_head(lines: &[Vec<u8>]) -> Result<Head, Fail> {
    let (line, fields) = lines
        .split_first()
        .ok_or_else(|| remote("no response line received"))?;
    let (status, reason) = status_line(line).ok_or_else(|| {
        remote(format!(
            "illegal status line: bytearray({})",
            bytes_repr(line)
        ))
    })?;
    let headers = normalize(decode_header_lines(fields)?).map_err(remote)?;
    if status < 100 {
        return Err(remote(format!(
            "InformationalResponse status_code should be in range [100, 200), not {status}"
        )));
    }
    Ok(Head {
        status,
        reason,
        headers,
    })
}

fn parse_chunk_size(line: &[u8]) -> Option<usize> {
    let digits = line
        .iter()
        .take_while(|byte| byte.is_ascii_hexdigit())
        .count();
    let (size, rest) = line.split_at(digits);
    let rest = rest.strip_suffix(b"\r\n")?;
    let extension = rest.starts_with(b";") && !rest.contains(&b'\n');
    if !(1..=20).contains(&digits) || !(extension || trim_blanks(rest).is_empty()) {
        return None;
    }
    let size = u128::from_str_radix(std::str::from_utf8(size).ok()?, 16).ok()?;
    Some(usize::try_from(size).unwrap_or(usize::MAX))
}

impl Exchange {
    pub(super) async fn read_body(&mut self) -> Result<Vec<u8>, Fail> {
        match self.framing {
            Framing::Upgraded => Ok(Vec::new()),
            Framing::Length(length) => self.wire.read_length(length).await,
            Framing::Chunked => self.wire.read_chunks().await,
            Framing::UntilClose => {
                while self.wire.fill().await? {}
                Ok(std::mem::take(&mut self.wire.buffer))
            }
        }
    }

    pub(super) fn into_wire(self) -> Wire {
        self.wire
    }
}
