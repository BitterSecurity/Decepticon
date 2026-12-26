//! The cookie rules of Python's `http.cookiejar`, which httpx uses.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate, Utc};
use fancy_regex::Regex;
use indexmap::IndexMap;

use super::Url;

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

#[expect(clippy::expect_used, reason = "constant pattern, covered by the tests")]
static WEEKDAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:Sun|Mon|Tue|Wed|Thu|Fri|Sat)[a-z]*,?\s*").expect("weekday pattern")
});

#[expect(clippy::expect_used, reason = "constant pattern, covered by the tests")]
static LOOSE_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^([0-9]{1,2})(?:\s+|[-/])([A-Za-z0-9_]+)(?:\s+|[-/])([0-9]+)",
        r"(?:(?:\s+|:)([0-9]{1,2}):([0-9]{2})(?::([0-9]{2}))?)?\s*",
        r"(?:([-+]?[0-9]{2,4}|(?![APap][Mm]\b)[A-Za-z]+)\s*)?(?:\([A-Za-z0-9_]+\)\s*)?$",
    ))
    .expect("date pattern")
});

#[derive(Debug)]
struct Cookie {
    name: String,
    value: Option<String>,
    version: i64,
    port: Option<String>,
    port_specified: bool,
    domain: String,
    domain_specified: bool,
    path: String,
    secure: bool,
    expires: Option<i64>,
}

/// Cookies by domain, path and name, in the order they were first set.
#[derive(Default)]
pub(super) struct Jar(IndexMap<String, IndexMap<String, IndexMap<String, Cookie>>>);

/// The URL parts the cookie rules look at.
struct Origin {
    /// `eff_request_host`: a host without a dot counts as `host.local`.
    host: String,
    path: String,
    port: Option<String>,
    secure: bool,
}

impl Origin {
    fn new(url: &Url) -> Self {
        let authority = url.authority();
        let host = match authority.rsplit_once(':') {
            Some((host, port))
                if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                host
            }
            _ => &authority,
        }
        .to_lowercase();
        let path = escape_path(url.path());
        Self {
            host: if host.contains('.') {
                host
            } else {
                format!("{host}.local")
            },
            path: if path.starts_with('/') {
                path
            } else {
                format!("/{path}")
            },
            port: match authority.split_once(':') {
                None => Some("80".into()),
                Some((_, port)) => port.trim().parse::<i64>().is_ok().then(|| port.into()),
            },
            secure: matches!(url.scheme.as_str(), "https" | "wss"),
        }
    }

    fn port(&self) -> &str {
        self.port.as_deref().unwrap_or("80")
    }

    fn default_path(&self, version: i64) -> String {
        let slash = self.path.rfind('/').unwrap_or(0);
        let end = if version == 0 { slash } else { slash + 1 };
        match &self.path[..end] {
            "" => "/".into(),
            path => path.into(),
        }
    }

    fn is_below(&self, path: &str) -> bool {
        self.path
            .strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || path.ends_with('/') || rest.starts_with('/'))
    }
}

fn escape_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~%/;:@&=+$,!*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    let mut upper = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(at) = rest.find('%') {
        upper.push_str(&rest[..at]);
        let escape = rest.get(at..at + 3).unwrap_or("%");
        let is_escape =
            escape.len() == 3 && escape.bytes().skip(1).all(|byte| byte.is_ascii_hexdigit());
        let escape = if is_escape { escape } else { "%" };
        upper.push_str(&escape.to_ascii_uppercase());
        rest = &rest[at + escape.len()..];
    }
    upper + rest
}

fn strip_quotes(text: &str) -> &str {
    let text = text.strip_prefix('"').unwrap_or(text);
    text.strip_suffix('"').unwrap_or(text)
}

fn timestamp(year: i32, month: u32, day: i64, clock: [i64; 3]) -> Option<i64> {
    let [hour, minute, second] = clock;
    let valid = year >= 1970
        && (1..=31).contains(&day)
        && (0..=24).contains(&hour)
        && (0..=59).contains(&minute)
        && (0..=61).contains(&second);
    let first = NaiveDate::from_ymd_opt(year, month, 1)?.and_hms_opt(0, 0, 0)?;
    let start = first.and_utc().timestamp();
    valid.then(|| start + (day - 1) * 86_400 + hour * 3600 + minute * 60 + second)
}

fn zone_offset(zone: &str) -> Option<i64> {
    let zone = zone.to_ascii_uppercase();
    if matches!(zone.as_str(), "GMT" | "UTC" | "UT" | "Z") {
        return Some(0);
    }
    let digits = zone.strip_prefix(['+', '-']).unwrap_or(&zone);
    if !(1..=4).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let (hours, minutes) = digits.split_at(if digits.len() < 3 {
        digits.len()
    } else {
        digits.len() - 2
    });
    let minutes = if minutes.is_empty() {
        0
    } else {
        minutes.parse().ok()?
    };
    let offset: i64 = hours.parse::<i64>().ok()? * 3600 + minutes * 60;
    Some(if zone.starts_with('-') {
        -offset
    } else {
        offset
    })
}

/// Two- and three-digit years mean the century nearest to now.
fn full_year(year: i32) -> i32 {
    if year >= 1000 {
        return year;
    }
    let now = Utc::now().year();
    let distance = now % 100 - year;
    let year = year + now - now % 100;
    match distance {
        51.. => year + 100,
        ..=-51 => year - 100,
        _ => year,
    }
}

/// Python `http2time(text)`.
fn http_time(text: &str) -> Option<i64> {
    let text = text.trim_start();
    let text = WEEKDAY.replace(text, "");
    let found = LOOSE_DATE.captures(text.as_ref()).ok()??;
    let part = |index: usize| found.get(index).map(|group| group.as_str());
    let number = |index: usize| part(index).map_or(Some(0), |digits| digits.parse::<i64>().ok());
    let name = part(2)?.to_ascii_lowercase();
    let month = match MONTHS.iter().position(|month| *month == name) {
        Some(index) => u32::try_from(index).ok()? + 1,
        None => name.parse().ok()?,
    };
    let year: i32 = part(3)?.parse().ok().filter(|year| *year <= 9999)?;
    let clock = [number(4)?, number(5)?, number(6)?];
    let time = timestamp(full_year(year), month, number(1)?, clock)?;
    Some(time - zone_offset(part(7).unwrap_or("UTC"))?)
}

/// Python `int(text)`, limited to what a time can hold.
fn seconds(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let limit = if text.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    };
    Some(text.parse().unwrap_or(limit))
}

/// The attributes `http.cookiejar` keeps, first one wins.
#[derive(Default)]
struct Attributes {
    version: Option<String>,
    expires: Option<i64>,
    domain: Option<String>,
    path: Option<String>,
    port: Option<Option<String>>,
    secure: Option<bool>,
}

/// Why a `Set-Cookie` header is not used.
enum Refused {
    Cookie,
    /// Python raises `int(None)` for a bare `Max-Age`, which drops every cookie
    /// of the response.
    Response,
}

impl Attributes {
    fn parse<'a>(parts: impl Iterator<Item = &'a str>, now: i64) -> Result<Self, Refused> {
        let mut found = Self::default();
        let mut max_age = false;
        for part in parts {
            let (key, value) = match part.split_once('=') {
                Some((key, value)) => (key.trim(), Some(value.trim())),
                None => (part.trim(), None),
            };
            let owned = || value.map(str::to_owned).ok_or(Refused::Cookie);
            match key.to_lowercase().as_str() {
                "version" if found.version.is_none() => {
                    found.version = Some(strip_quotes(&owned()?).into());
                }
                "expires" if found.expires.is_none() && !max_age => {
                    found.expires = value.and_then(|value| http_time(strip_quotes(value)));
                }
                "max-age" => {
                    max_age = true;
                    let age = seconds(value.ok_or(Refused::Response)?).ok_or(Refused::Cookie)?;
                    found.expires = Some(now.saturating_add(age));
                }
                "domain" if found.domain.is_none() => found.domain = Some(owned()?.to_lowercase()),
                "path" if found.path.is_none() => found.path = Some(owned()?),
                "port" if found.port.is_none() => found.port = Some(value.map(str::to_owned)),
                "secure" if found.secure.is_none() => {
                    found.secure = Some(value.is_none_or(|value| !value.is_empty()));
                }
                _ => {}
            }
        }
        Ok(found)
    }
}

fn parse_cookie(header: &str, origin: &Origin, now: i64) -> Result<Cookie, Refused> {
    let mut parts = header.split(';');
    let first = parts.next().unwrap_or_default();
    let (name, value) = match first.split_once('=') {
        Some((name, value)) => (name, Some(value.trim().to_owned())),
        None => (first, None),
    };
    if name.trim().is_empty() {
        return Err(Refused::Cookie);
    }
    let found = Attributes::parse(parts, now)?;
    let version = found.version.as_deref().map_or(Some(0), seconds);
    let version = version
        .filter(|version| *version >= 0)
        .ok_or(Refused::Cookie)?;
    let port_specified = matches!(found.port, Some(Some(_)));
    let domain_specified = found.domain.is_some();
    let domain = match found.domain {
        None => origin.host.clone(),
        Some(domain) if domain.starts_with('.') => domain,
        Some(domain) => format!(".{domain}"),
    };
    let path = match found.path.filter(|path| !path.is_empty()) {
        Some(path) => escape_path(&path),
        None => origin.default_path(version),
    };
    Ok(Cookie {
        name: name.trim().into(),
        value,
        // A version 1 cookie in Set-Cookie is treated as a Netscape one.
        version: if version == 1 { 0 } else { version },
        port: found.port.and_then(|port| match port {
            Some(port) => Some(port.split_whitespace().collect()),
            None => origin.port.clone(),
        }),
        port_specified,
        domain,
        domain_specified,
        path,
        secure: found.secure.unwrap_or(false),
        expires: found.expires,
    })
}

impl Cookie {
    /// `DefaultCookiePolicy.set_ok` for a version 0 cookie.
    fn is_acceptable(&self, origin: &Origin) -> bool {
        self.has_acceptable_domain(origin) && self.has_acceptable_port(origin)
    }

    fn has_acceptable_domain(&self, origin: &Origin) -> bool {
        if !self.domain_specified {
            return true;
        }
        let bare = self.domain.strip_prefix('.').unwrap_or(&self.domain);
        let host = &origin.host;
        (bare.contains('.') || host.ends_with(".local"))
            && (host.ends_with(&self.domain)
                || host.ends_with(&format!("{bare}.local"))
                || host.starts_with('.')
                || format!(".{host}").ends_with(&self.domain))
    }

    fn has_acceptable_port(&self, origin: &Origin) -> bool {
        let Some(ports) = self.port.as_deref().filter(|_| self.port_specified) else {
            return true;
        };
        for port in ports.split(',') {
            if port.parse::<i64>().is_err() {
                return false;
            }
            if port == origin.port() {
                return true;
            }
        }
        false
    }

    /// `DefaultCookiePolicy.return_ok`.
    fn is_sent_to(&self, origin: &Origin, now: i64) -> bool {
        let domain = if self.domain.is_empty() || self.domain.starts_with('.') {
            self.domain.clone()
        } else {
            format!(".{}", self.domain)
        };
        let ports = self.port.as_deref().filter(|ports| !ports.is_empty());
        self.version == 0
            && format!(".{}", origin.host).ends_with(&domain)
            && origin.is_below(&self.path)
            && (origin.secure || !self.secure)
            && self.expires.is_none_or(|expires| expires > now)
            && ports.is_none_or(|ports| ports.split(',').any(|port| port == origin.port()))
    }
}

impl Jar {
    /// Store the cookies of a response to `url`.
    pub(super) fn extract(&mut self, url: &Url, headers: &[(String, String)]) {
        let origin = Origin::new(url);
        let now = Utc::now().timestamp();
        let mut cookies = Vec::new();
        for (_, header) in headers.iter().filter(|(name, _)| name == "set-cookie") {
            match parse_cookie(header, &origin, now) {
                Ok(cookie) => cookies.push(cookie),
                Err(Refused::Cookie) => {}
                Err(Refused::Response) => return,
            }
        }
        for cookie in cookies {
            if cookie.expires.is_some_and(|expires| expires <= now) {
                self.forget(&cookie);
            } else if cookie.is_acceptable(&origin) {
                self.0
                    .entry(cookie.domain.clone())
                    .or_default()
                    .entry(cookie.path.clone())
                    .or_default()
                    .insert(cookie.name.clone(), cookie);
            }
        }
    }

    fn forget(&mut self, cookie: &Cookie) {
        if let Some(names) = self
            .0
            .get_mut(&cookie.domain)
            .and_then(|paths| paths.get_mut(&cookie.path))
        {
            names.shift_remove(&cookie.name);
        }
    }

    /// The `Cookie` header for a request to `url`, longest paths first.
    pub(super) fn header(&self, url: &Url) -> Option<String> {
        let origin = Origin::new(url);
        let now = Utc::now().timestamp();
        let mut cookies: Vec<&Cookie> = self
            .0
            .values()
            .flat_map(IndexMap::values)
            .flat_map(IndexMap::values)
            .filter(|cookie| cookie.is_sent_to(&origin, now))
            .collect();
        cookies.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.chars().count()));
        let pairs: Vec<String> = cookies
            .iter()
            .map(|cookie| match &cookie.value {
                Some(value) => format!("{}={value}", cookie.name),
                None => cookie.name.clone(),
            })
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}
