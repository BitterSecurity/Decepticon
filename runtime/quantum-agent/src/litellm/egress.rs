//! The check, at start, that Anthropic's hosts can be reached.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::httpx::os_error_text;

pub(super) const HOSTS: [(&str, u16); 2] =
    [("api.anthropic.com", 443), ("platform.claude.com", 443)];

/// Python `socket.create_connection`, which tries every address in turn.
fn connect(host: &str, port: u16, timeout: Duration) -> io::Result<()> {
    let mut last = io::Error::other("getaddrinfo returns an empty list");
    for address in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(_) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// A warning for each host that cannot be reached.
pub(super) fn warnings(hosts: &[(&str, u16)], timeout: Duration) -> Vec<String> {
    hosts
        .iter()
        .filter_map(|(host, port)| {
            let error = connect(host, *port, timeout).err()?;
            let reason = if error.kind() == io::ErrorKind::TimedOut && error.raw_os_error().is_none()
            {
                "timed out".into()
            } else {
                os_error_text(&error)
            };
            Some(format!(
                "[litellm-startup] WARN egress probe failed for {host}:{port} — {reason}\n\
                 [litellm-startup]      Anthropic / Claude-Code auth providers may fail at first request.\n"
            ))
        })
        .collect()
}
