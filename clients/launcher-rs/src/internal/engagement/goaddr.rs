//! Go's `net/netip` parsing with its error texts, and `net/url` as far as target
//! normalization uses it. What parses decides which host a scope entry names.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::internal::platform::go::quote;

/// `netip.ParseAddr`: the address and its zone.
pub fn parse_addr(text: &str) -> Result<(IpAddr, String), String> {
    match text.chars().find(|c| matches!(c, '.' | ':' | '%')) {
        Some('.') => parse_ipv4(text, text).map(|ip| (IpAddr::V4(ip), String::new())),
        Some(':') => parse_ipv6(text),
        Some(_) => Err(addr_error(text, "missing IPv6 address", "")),
        None => Err(addr_error(text, "unable to parse IP", "")),
    }
}

/// `net.ParseIP`, which takes no zone.
pub fn is_ip(text: &str) -> bool {
    parse_addr(text).is_ok_and(|(_, zone)| zone.is_empty())
}

/// `netip.ParsePrefix`.
pub fn parse_prefix(text: &str) -> Option<(IpAddr, u32)> {
    let (address, bits) = text.rsplit_once('/')?;
    let (ip, zone) = parse_addr(address).ok()?;
    let digits = !bits.is_empty() && bits.bytes().all(|c| c.is_ascii_digit());
    if !zone.is_empty() || !digits || (bits.len() > 1 && bits.starts_with('0')) {
        return None;
    }
    let bits = bits.parse().ok()?;
    let widest = if ip.is_ipv4() { 32 } else { 128 };
    (bits <= widest).then_some((ip, bits))
}

/// `prefix.Masked().String()`.
pub fn masked((ip, bits): (IpAddr, u32)) -> String {
    let network = match ip {
        IpAddr::V4(ip) => {
            let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
            IpAddr::V4(Ipv4Addr::from(u32::from(ip) & mask))
        }
        IpAddr::V6(ip) => {
            let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
            IpAddr::V6(Ipv6Addr::from(u128::from(ip) & mask))
        }
    };
    format!("{network}/{bits}")
}

fn addr_error(input: &str, message: &str, at: &str) -> String {
    let input = quote(input);
    if at.is_empty() {
        return format!("ParseAddr({input}): {message}");
    }
    format!("ParseAddr({input}): {message} (at {})", quote(at))
}

/// Parses `text`, the IPv4 part of `input`.
fn parse_ipv4(input: &str, text: &str) -> Result<Ipv4Addr, String> {
    let fail = |message: &str, at: &str| Err(addr_error(input, message, at));
    let mut fields = [0; 4];
    let (mut value, mut position, mut digits) = (0, 0, 0);
    for (index, c) in text.char_indices() {
        if let Some(digit) = c.to_digit(10) {
            if digits == 1 && value == 0 {
                return fail("IPv4 field has octet with leading zero", "");
            }
            value = value * 10 + digit;
            digits += 1;
            if value > 255 {
                return fail("IPv4 field has value >255", "");
            }
        } else if c == '.' {
            if digits == 0 || index == text.len() - 1 {
                return fail("IPv4 field must have at least one digit", &text[index..]);
            }
            if position == 3 {
                return fail("IPv4 address too long", "");
            }
            fields[position] = value as u8;
            position += 1;
            (value, digits) = (0, 0);
        } else {
            return fail("unexpected character", &text[index..]);
        }
    }
    if position < 3 {
        return fail("IPv4 address too short", "");
    }
    fields[3] = value as u8;
    Ok(Ipv4Addr::from(fields))
}

/// The 16-bit groups read so far and where `::` stood among them.
#[derive(Default)]
struct Groups {
    values: Vec<u16>,
    ellipsis: Option<usize>,
}

fn parse_ipv6(input: &str) -> Result<(IpAddr, String), String> {
    let (address, zone) = match input.split_once('%') {
        Some((_, "")) => {
            return Err(addr_error(input, "zone must be a non-empty string", ""));
        }
        Some((address, zone)) => (address, zone),
        None => (input, ""),
    };
    let mut groups = Groups::default();
    let mut rest = address;
    if let Some(after) = rest.strip_prefix("::") {
        groups.ellipsis = Some(0);
        rest = after;
    }
    let finished = groups.ellipsis.is_some() && rest.is_empty();
    while !finished && groups.values.len() < 8 {
        rest = groups
            .read(rest)
            .map_err(|(message, at)| addr_error(input, message, at))?
            .map_or_else(
                |text| parse_ipv4(input, text).map(|ip| groups.embed(ip)),
                Ok,
            )?;
        if rest.is_empty() {
            break;
        }
    }
    if !rest.is_empty() {
        return Err(addr_error(input, "trailing garbage after address", rest));
    }
    let ip = groups.finish().map_err(|e| addr_error(input, e, ""))?;
    Ok((IpAddr::V6(ip), zone.to_owned()))
}

type AtError<'a> = (&'static str, &'a str);

impl Groups {
    /// Reads one group and what separates it from the next, and returns the rest.
    /// The inner error is the embedded IPv4 text that ends the address.
    fn read<'a>(&mut self, text: &'a str) -> Result<Result<&'a str, &'a str>, AtError<'a>> {
        let length = text.bytes().take_while(u8::is_ascii_hexdigit).count();
        let (digits, rest) = text.split_at(length);
        if length > 4 {
            return Err(("each group must have 4 or less digits", text));
        }
        let Ok(value) = u16::from_str_radix(digits, 16) else {
            let message = "each colon-separated field must have at least one digit";
            return Err((message, text));
        };
        if rest.starts_with('.') {
            self.check_embedded(text)?;
            return Ok(Err(text));
        }
        self.values.push(value);
        if rest.is_empty() {
            return Ok(Ok(rest));
        }
        let Some(next) = rest.strip_prefix(':') else {
            return Err(("unexpected character, want colon", rest));
        };
        if next.is_empty() {
            return Err(("colon must be followed by more characters", rest));
        }
        let Some(after) = next.strip_prefix(':') else {
            return Ok(Ok(next));
        };
        if self.ellipsis.is_some() {
            return Err(("multiple :: in address", next));
        }
        self.ellipsis = Some(self.values.len());
        Ok(Ok(after))
    }

    fn check_embedded<'a>(&self, text: &'a str) -> Result<(), AtError<'a>> {
        if self.ellipsis.is_none() && self.values.len() != 6 {
            let message = "embedded IPv4 address must replace the final 2 fields of the address";
            return Err((message, text));
        }
        if self.values.len() > 6 {
            let message = "too many hex fields to fit an embedded IPv4 at the end of the address";
            return Err((message, text));
        }
        Ok(())
    }

    fn embed(&mut self, ip: Ipv4Addr) -> &'static str {
        let [a, b, c, d] = ip.octets();
        self.values.push(u16::from_be_bytes([a, b]));
        self.values.push(u16::from_be_bytes([c, d]));
        ""
    }

    fn finish(mut self) -> Result<Ipv6Addr, &'static str> {
        let missing = 8 - self.values.len();
        match self.ellipsis {
            None if missing > 0 => return Err("address string too short"),
            Some(_) if missing == 0 => {
                return Err("the :: must expand to at least one field of zeros");
            }
            Some(at) => {
                self.values.splice(at..at, vec![0; missing]);
            }
            None => {}
        }
        let mut groups = [0; 8];
        groups.copy_from_slice(&self.values);
        Ok(Ipv6Addr::from(groups))
    }
}
