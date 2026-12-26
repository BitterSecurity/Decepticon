use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::time::Duration;

use super::connect_unix;
use crate::internal::platform::go::{Error, errno_text};

const RESPONSE_LIMIT: u64 = 1024 * 1024;

/// Requests `route` from the daemon and returns the status and body. Errors
/// read like those of Go's HTTP client.
pub fn daemon_get(
    socket_path: &Path,
    route: &str,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), Error> {
    let fail = |cause: String| Error::new(format!("Get \"http://opscontrol{route}\": {cause}"));
    let io_error = |error: std::io::Error| match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => fail(
            "context deadline exceeded (Client.Timeout exceeded while awaiting headers)".to_owned(),
        ),
        _ => fail(errno_text(&error)),
    };
    let mut stream = connect_unix(socket_path, timeout).map_err(|error| {
        fail(format!(
            "dial unix {}: connect: {}",
            socket_path.display(),
            errno_text(&error)
        ))
    })?;
    // An HTTP/1.0 answer is never chunked and ends with the connection.
    let request = format!(
        "GET {route} HTTP/1.0\r\nHost: opscontrol\r\nUser-Agent: Go-http-client/1.1\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(io_error)?;
    let mut answer = Vec::new();
    stream
        .take(RESPONSE_LIMIT)
        .read_to_end(&mut answer)
        .map_err(io_error)?;
    if answer.is_empty() {
        return Err(fail("EOF".to_owned()));
    }
    split_response(&answer).ok_or_else(|| fail("malformed HTTP response".to_owned()))
}

fn split_response(answer: &[u8]) -> Option<(u16, Vec<u8>)> {
    let end = answer.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&answer[..end]).ok()?;
    let status = head.strip_prefix("HTTP/1.")?.split(' ').nth(1)?;
    Some((status.parse().ok()?, answer[end + 4..].to_vec()))
}
