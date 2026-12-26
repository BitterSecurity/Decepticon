//! `httpx.URL`: the exact text httpx puts on the request line and in `Host`.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use quantum_agent_harness::prelude::Fail;

use crate::evidence::python_repr_str;
use crate::python_tool::python_error;
use crate::python_url::{unquote, urljoin};

const MAX_LENGTH: usize = 65_536;
const QUERY_UNSAFE: &str = " \"#<>";
const FRAGMENT_UNSAFE: &str = " \"<>`";
const PATH_UNSAFE: &str = " \"#<>?`{}";
const USERINFO_UNSAFE: &str = " \"#<>?`{}/;=@[\\]^|";
const HOST_UNSAFE: &str = " #/:<>?@[]^";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Url {
    pub(crate) scheme: String,
    userinfo: String,
    pub(crate) host: String,
    pub(super) port: Option<i64>,
    path: String,
    query: Option<String>,
    pub(super) fragment: Option<String>,
}

fn invalid(message: impl Into<String>) -> Fail {
    python_error("InvalidURL", message)
}

/// Percent-encode everything outside printable ASCII and the characters named.
fn quote(text: &str, unsafe_characters: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut buffer = [0; 4];
    for ch in text.chars() {
        if ch.is_ascii_graphic() && !unsafe_characters.contains(ch) {
            out.push(ch);
        } else {
            for byte in ch.encode_utf8(&mut buffer).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

fn check_characters(text: &str) -> Result<(), Fail> {
    if text.chars().count() > MAX_LENGTH {
        return Err(invalid("URL too long"));
    }
    match text
        .chars()
        .enumerate()
        .find(|(_, ch)| ch.is_ascii_control())
    {
        Some((index, ch)) => Err(invalid(format!(
            "Invalid non-printable ASCII character in URL, {} at position {index}.",
            python_repr_str(&ch.to_string())
        ))),
        None => Ok(()),
    }
}

fn split_scheme(text: &str) -> (&str, &str) {
    let is_scheme = |scheme: &str| {
        scheme.is_empty()
            || scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
    };
    match text.split_once(':') {
        Some((scheme, rest)) if is_scheme(scheme) => (scheme, rest),
        _ => ("", text),
    }
}

/// The userinfo, host and port of an authority, as httpx's pattern splits them.
fn split_authority(authority: &str) -> (&str, &str, &str) {
    let (userinfo, rest) = authority.rsplit_once('@').unwrap_or(("", authority));
    let end = match rest.rfind(']') {
        Some(end) if rest.starts_with('[') => end + 1,
        _ => rest.find(':').unwrap_or(rest.len()),
    };
    let (host, port) = rest.split_at(end);
    (userinfo, host, port.strip_prefix(':').unwrap_or(port))
}

/// IDNA 2008, which httpx uses, allows letters, marks and digits. The `url` crate
/// also accepts symbols and drops invisible characters.
fn is_idna_character(ch: char) -> bool {
    use unicode_general_category::GeneralCategory as Kind;
    if ch.is_ascii() || matches!(ch, '\u{3002}' | '\u{ff0e}' | '\u{ff61}') {
        return ch.is_ascii_alphanumeric() || !ch.is_ascii() || matches!(ch, '-' | '.');
    }
    matches!(
        unicode_general_category::get_general_category(ch),
        Kind::LowercaseLetter
            | Kind::OtherLetter
            | Kind::ModifierLetter
            | Kind::NonspacingMark
            | Kind::SpacingMark
            | Kind::DecimalNumber
    )
}

fn encode_host(host: &str) -> Result<String, Fail> {
    let shown = || python_repr_str(host);
    let octets: Vec<&str> = host.split('.').collect();
    let numeric = |part: &&str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if octets.len() == 4 && octets.iter().all(numeric) {
        return match host.parse::<Ipv4Addr>() {
            Ok(_) => Ok(host.into()),
            Err(_) => Err(invalid(format!("Invalid IPv4 address: {}", shown()))),
        };
    }
    if let Some(address) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        let (number, zone) = address.split_once('%').unwrap_or((address, "zone"));
        return if number.parse::<Ipv6Addr>().is_ok() && !zone.is_empty() && !zone.contains('%') {
            Ok(address.into())
        } else {
            Err(invalid(format!("Invalid IPv6 address: {}", shown())))
        };
    }
    if host.is_ascii() {
        return Ok(quote(&host.to_ascii_lowercase(), HOST_UNSAFE));
    }
    let host_name = host.to_lowercase();
    match url::Host::parse(&host_name) {
        Ok(url::Host::Domain(domain)) if host_name.chars().all(is_idna_character) => Ok(domain),
        _ => Err(invalid(format!("Invalid IDNA hostname: {}", shown()))),
    }
}

/// Python `int(text)`, for the sizes a port can have.
fn python_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let grouped = digits
        .split('_')
        .all(|group| !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit()));
    if grouped {
        text.replace('_', "").parse().ok()
    } else {
        None
    }
}

fn default_port(scheme: &str) -> Option<i64> {
    match scheme {
        "ftp" => Some(21),
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

fn normalize_port(port: &str, scheme: &str) -> Result<Option<i64>, Fail> {
    if port.is_empty() {
        return Ok(None);
    }
    let number = python_int(port)
        .ok_or_else(|| invalid(format!("Invalid port: {}", python_repr_str(port))))?;
    Ok((Some(number) != default_port(scheme)).then_some(number))
}

fn validate_path(path: &str, has_scheme: bool, has_authority: bool) -> Result<(), Fail> {
    if has_authority && !path.is_empty() && !path.starts_with('/') {
        return Err(invalid(
            "For absolute URLs, path must be empty or begin with '/'",
        ));
    }
    if !has_scheme && !has_authority {
        for start in ["//", ":"] {
            if path.starts_with(start) {
                return Err(invalid(format!(
                    "Relative URLs cannot have a path starting with '{start}'"
                )));
            }
        }
    }
    Ok(())
}

/// Resolve literal `.` and `..` segments. `%2e%2e` stays as it is.
fn normalize_path(path: &str) -> String {
    if !path.split('/').any(|part| part == "." || part == "..") {
        return path.into();
    }
    let mut output: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." if output == [""] => {}
            ".." => {
                output.pop();
            }
            part => output.push(part),
        }
    }
    output.join("/")
}

impl Url {
    pub(crate) fn parse(text: &str) -> Result<Self, Fail> {
        check_characters(text)?;
        let (scheme, rest) = split_scheme(text);
        let (rest, fragment) = match rest.split_once('#') {
            Some((rest, fragment)) => (rest, Some(fragment)),
            None => (rest, None),
        };
        let (rest, query) = match rest.split_once('?') {
            Some((rest, query)) => (rest, Some(query)),
            None => (rest, None),
        };
        let (authority, path) = match rest.strip_prefix("//") {
            Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
            None => ("", rest),
        };
        let (userinfo, host, port) = split_authority(authority);
        let mut url = Self {
            scheme: scheme.to_ascii_lowercase(),
            userinfo: quote(userinfo, USERINFO_UNSAFE),
            host: encode_host(host)?,
            port: normalize_port(port, scheme)?,
            path: String::new(),
            query: query.map(|query| quote(query, QUERY_UNSAFE)),
            fragment: fragment.map(|fragment| quote(fragment, FRAGMENT_UNSAFE)),
        };
        let has_scheme = !url.scheme.is_empty();
        let has_authority = !url.userinfo.is_empty() || !url.host.is_empty() || url.port.is_some();
        validate_path(path, has_scheme, has_authority)?;
        url.path = if has_scheme || has_authority {
            quote(&normalize_path(path), PATH_UNSAFE)
        } else {
            quote(path, PATH_UNSAFE)
        };
        Ok(url)
    }

    pub(super) fn with_host(&self, host: &str) -> Result<Self, Fail> {
        let mut url = self.clone();
        url.host = host.into();
        validate_path(&url.path, true, true)?;
        Ok(url)
    }

    pub(super) fn is_relative(&self) -> bool {
        self.scheme.is_empty() || self.host.is_empty()
    }

    pub(super) fn join(&self, other: &Self) -> Result<Self, Fail> {
        Self::parse(&urljoin(&self.to_string(), &other.to_string())?)
    }

    pub(super) fn port_or_default(&self) -> Option<i64> {
        self.port.or(match self.scheme.as_str() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        })
    }

    pub(super) fn origin(&self) -> (&str, &str, Option<i64>) {
        (&self.scheme, &self.host, self.port_or_default())
    }

    /// The port to connect to.
    pub(super) fn connect_port(&self) -> i64 {
        self.port
            .or_else(|| default_port(&self.scheme))
            .unwrap_or(0)
    }

    /// Host and port as they appear in the `Host` header.
    pub(super) fn netloc(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }
    }

    pub(super) fn authority(&self) -> String {
        if self.userinfo.is_empty() {
            self.netloc()
        } else {
            format!("{}@{}", self.userinfo, self.netloc())
        }
    }

    pub(super) fn path(&self) -> &str {
        &self.path
    }

    /// The path and query for the request line.
    pub(super) fn target(&self) -> String {
        let path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        match &self.query {
            Some(query) => format!("{path}?{query}"),
            None => path.into(),
        }
    }

    pub(super) fn credentials(&self) -> Option<(String, String)> {
        let (user, password) = self
            .userinfo
            .split_once(':')
            .unwrap_or((&self.userinfo, ""));
        (!user.is_empty() || !password.is_empty()).then(|| (unquote(user), unquote(password)))
    }

    /// `repr(url)`, which hides the password.
    pub(super) fn repr(&self) -> String {
        let mut shown = self.clone();
        if let Some((user, _)) = shown.userinfo.split_once(':') {
            shown.userinfo = format!("{user}:[secure]");
        }
        format!("URL({})", python_repr_str(&shown.to_string()))
    }
}

impl fmt::Display for Url {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.scheme.is_empty() {
            write!(out, "{}:", self.scheme)?;
        }
        let authority = self.authority();
        if !authority.is_empty() {
            write!(out, "//{authority}")?;
        }
        out.write_str(&self.path)?;
        if let Some(query) = &self.query {
            write!(out, "?{query}")?;
        }
        if let Some(fragment) = &self.fragment {
            write!(out, "#{fragment}")?;
        }
        Ok(())
    }
}
