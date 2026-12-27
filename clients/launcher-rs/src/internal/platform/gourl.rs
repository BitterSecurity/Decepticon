//! Go's `net/url`: parsing with its errors, and printing.

mod print;
#[cfg(test)]
mod tests;

use super::go::quote;
use super::goaddr::parse_addr;

#[derive(Debug, Default, PartialEq)]
pub struct GoUrl {
    pub scheme: String,
    /// What follows the scheme when that is not a path or a host.
    pub opaque: String,
    pub user: Option<UserInfo>,
    /// The host with its port, and brackets around an IPv6 address.
    pub host: String,
    pub path: Encoded,
    /// The address ends with a `?` that no query follows.
    pub force_query: bool,
    pub raw_query: String,
    pub fragment: Encoded,
    /// A scheme and a path without `//` between them.
    omit_host: bool,
}

/// A decoded part of an address. Text that is not UTF-8 stays as it was.
#[derive(Debug, Default, PartialEq)]
pub struct Encoded {
    pub decoded: Vec<u8>,
    /// The original spelling, which printing prefers while it still fits.
    raw: String,
}

#[derive(Debug, PartialEq)]
pub struct UserInfo {
    name: Vec<u8>,
    password: Option<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Host,
    Zone,
    Other,
}

impl GoUrl {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let (address, fragment) = raw.split_once('#').unwrap_or((raw, ""));
        let error = |shown: &str, cause| format!("parse {}: {cause}", quote(shown));
        let mut url = parse_address(address).map_err(|cause| error(address, cause))?;
        url.fragment = Encoded::parse(fragment).map_err(|cause| error(raw, cause))?;
        Ok(url)
    }

    /// `url.Hostname()`.
    pub fn hostname(&self) -> &str {
        let host = self.split_port().0;
        let inner = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        inner.unwrap_or(host)
    }

    /// `url.Port()`.
    pub fn port(&self) -> &str {
        self.split_port().1
    }

    fn split_port(&self) -> (&str, &str) {
        match self.host.rfind(':') {
            Some(colon) if valid_optional_port(&self.host[colon..]) => {
                (&self.host[..colon], &self.host[colon + 1..])
            }
            _ => (&self.host, ""),
        }
    }
}

impl UserInfo {
    pub fn new(name: &str, password: &str) -> Self {
        Self {
            name: name.into(),
            password: Some(password.into()),
        }
    }
}

impl GoUrl {
    /// Reads the part between `//` and the path, and returns the path.
    fn take_authority<'a>(&mut self, rest: &'a str) -> Result<&'a str, String> {
        let has_scheme = !self.scheme.is_empty();
        let has_authority = has_scheme || !rest.starts_with("///");
        let Some(after) = rest.strip_prefix("//").filter(|_| has_authority) else {
            self.omit_host = has_scheme && rest.starts_with('/');
            return Ok(rest);
        };
        let (authority, path) = after.split_at(after.find('/').unwrap_or(after.len()));
        (self.user, self.host) = parse_authority(authority)?;
        Ok(path)
    }
}

impl Encoded {
    fn parse(raw: &str) -> Result<Self, String> {
        Ok(Self {
            decoded: unescape(raw, Part::Other)?,
            raw: raw.to_owned(),
        })
    }
}

impl From<String> for Encoded {
    fn from(decoded: String) -> Self {
        Self {
            decoded: decoded.into_bytes(),
            raw: String::new(),
        }
    }
}

fn parse_address(raw: &str) -> Result<GoUrl, String> {
    if raw.bytes().any(|c| c < b' ' || c == 0x7f) {
        return Err("net/url: invalid control character in URL".to_owned());
    }
    let mut url = GoUrl::default();
    if raw == "*" {
        url.path = Encoded::parse(raw)?;
        return Ok(url);
    }
    let (scheme, rest) = split_scheme(raw)?;
    url.scheme = scheme.to_ascii_lowercase();
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    url.force_query = query.is_empty() && raw.ends_with('?');
    query.clone_into(&mut url.raw_query);
    if !rest.starts_with('/') {
        if !url.scheme.is_empty() {
            rest.clone_into(&mut url.opaque);
            return Ok(url);
        }
        let segment = rest.split('/').next().unwrap_or_default();
        if segment.contains(':') {
            return Err("first path segment in URL cannot contain colon".to_owned());
        }
    }
    let path = url.take_authority(rest)?;
    url.path = Encoded::parse(path)?;
    Ok(url)
}

fn split_scheme(raw: &str) -> Result<(&str, &str), String> {
    for (index, c) in raw.char_indices() {
        match c {
            'a'..='z' | 'A'..='Z' => {}
            '0'..='9' | '+' | '-' | '.' if index > 0 => {}
            ':' if index == 0 => return Err("missing protocol scheme".to_owned()),
            ':' => return Ok((&raw[..index], &raw[index + 1..])),
            _ => break,
        }
    }
    Ok(("", raw))
}

fn parse_authority(authority: &str) -> Result<(Option<UserInfo>, String), String> {
    let Some((user, host)) = authority.rsplit_once('@') else {
        return Ok((None, parse_host(authority)?));
    };
    let host = parse_host(host)?;
    let valid = |c: char| c.is_ascii_alphanumeric() || "-._:~!$&'()*+,;=%@".contains(c);
    if !user.chars().all(valid) {
        return Err("net/url: invalid userinfo".to_owned());
    }
    let (name, password) = match user.split_once(':') {
        Some((name, password)) => (name, Some(password)),
        None => (user, None),
    };
    let user = UserInfo {
        name: unescape(name, Part::Other)?,
        password: password
            .map(|password| unescape(password, Part::Other))
            .transpose()?,
    };
    Ok((Some(user), host))
}

fn parse_host(host: &str) -> Result<String, String> {
    match host.rfind('[') {
        Some(0) => return parse_ip_literal(host),
        Some(_) => return Err("invalid IP-literal".to_owned()),
        None => {}
    }
    // The launcher's go.mod predates the stricter rule for several colons
    // (GODEBUG urlstrictcolons), so only the last one starts the port.
    if let Some(colon) = host.rfind(':') {
        check_port(&host[colon..])?;
    }
    unescape_text(host, Part::Host)
}

fn parse_ip_literal(host: &str) -> Result<String, String> {
    let Some(close) = host.rfind(']') else {
        return Err("missing ']' in host".to_owned());
    };
    let port = &host[close + 1..];
    check_port(port)?;
    let name = &host[1..close];
    // `%25` starts the zone, which may use percent-encoding more freely.
    let (address, zone) = name.split_at(name.find("%25").unwrap_or(name.len()));
    let name = unescape_text(address, Part::Host)? + &unescape_text(zone, Part::Zone)?;
    let (ip, _) = parse_addr(&name).map_err(|cause| format!("invalid host: {cause}"))?;
    if ip.is_ipv4() {
        return Err("invalid IP-literal".to_owned());
    }
    Ok(format!("[{name}]{port}"))
}

fn check_port(port: &str) -> Result<(), String> {
    if valid_optional_port(port) {
        return Ok(());
    }
    Err(format!("invalid port {} after host", quote(port)))
}

fn valid_optional_port(port: &str) -> bool {
    let digits = port.strip_prefix(':');
    port.is_empty() || digits.is_some_and(|digits| digits.bytes().all(|c| c.is_ascii_digit()))
}

fn unescape_text(text: &str, part: Part) -> Result<String, String> {
    let bytes = unescape(text, part)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn unescape(text: &str, part: Part) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            out.push(unescape_byte(&bytes[at..], part)?);
            at += 3;
            continue;
        }
        if part != Part::Other && byte.is_ascii() && !allowed_in_host(byte) {
            let shown = quote(char::from(byte).encode_utf8(&mut [0; 4]));
            return Err(format!("invalid character {shown} in host name"));
        }
        out.push(byte);
        at += 1;
    }
    Ok(out)
}

fn unescape_byte(rest: &[u8], part: Part) -> Result<u8, String> {
    let escape = &rest[..rest.len().min(3)];
    let shown = String::from_utf8_lossy(escape);
    let invalid = || format!("invalid URL escape {}", quote(&shown));
    let digit = |index: usize| escape.get(index).and_then(|&c| char::from(c).to_digit(16));
    let (Some(high), Some(low)) = (digit(1), digit(2)) else {
        return Err(invalid());
    };
    let byte = (high * 16 + low) as u8;
    let allowed = match part {
        Part::Other => true,
        Part::Host => high >= 8 || escape == b"%25",
        Part::Zone => escape == b"%25" || byte == b' ' || allowed_in_host(byte),
    };
    allowed.then_some(byte).ok_or_else(invalid)
}

fn allowed_in_host(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-_.~!$&'()*+,;=:[]<>\"".contains(&byte)
}
