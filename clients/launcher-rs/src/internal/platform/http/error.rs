use std::error::Error as StdError;
use std::io;
use std::net::ToSocketAddrs as _;

use reqwest::Url;

use crate::internal::platform::go::{Error, ErrorKind, errno_text};

const HEADER_TIMEOUT: &str =
    "context deadline exceeded (Client.Timeout exceeded while awaiting headers)";
const BODY_TIMEOUT: &str =
    "context deadline exceeded (Client.Timeout or context cancellation while reading body)";
/// How hyper words an answer that ends too early.
const CUT_ANSWER: &str = "connection closed before message completed";

fn causes(error: &reqwest::Error) -> impl Iterator<Item = &(dyn StdError + 'static)> + Clone {
    std::iter::successors(error.source(), |&cause| cause.source())
}

/// The innermost cause.
pub fn chain(error: &reqwest::Error) -> String {
    causes(error)
        .last()
        .map_or_else(|| error.to_string(), ToString::to_string)
}

/// Words a failure as Go's transport does, without the method and URL.
pub fn transport_error(error: &reqwest::Error, in_body: bool) -> Error {
    if error.is_timeout() {
        let text = if in_body {
            BODY_TIMEOUT
        } else {
            HEADER_TIMEOUT
        };
        return Error::with_kind(ErrorKind::DeadlineExceeded, text);
    }
    let mut io_errors = causes(error).filter_map(|cause| cause.downcast_ref::<io::Error>());
    if in_body
        && io_errors
            .clone()
            .any(|cause| cause.kind() == io::ErrorKind::UnexpectedEof)
    {
        return Error::new("unexpected EOF");
    }
    let system = io_errors.find(|cause| cause.raw_os_error().is_some());
    let cause = match system.map_or_else(|| chain(error), errno_text) {
        text if text == CUT_ANSWER => "EOF".to_owned(),
        text => text,
    };
    if !error.is_connect() || system.is_none() {
        return Error::new(cause);
    }
    let kind = match system.map(io::Error::kind) {
        Some(io::ErrorKind::TimedOut) => ErrorKind::DeadlineExceeded,
        _ => ErrorKind::Other,
    };
    let message = match error.url().and_then(first_address) {
        Some(address) => format!("dial tcp {address}: connect: {cause}"),
        None => format!("dial tcp: {cause}"),
    };
    Error::with_kind(kind, message)
}

fn first_address(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_matches(['[', ']']);
    let mut addresses = (host, url.port_or_known_default()?)
        .to_socket_addrs()
        .ok()?;
    addresses.next().map(|address| address.to_string())
}
