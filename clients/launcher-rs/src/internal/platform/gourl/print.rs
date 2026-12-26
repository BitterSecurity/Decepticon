use std::fmt;

use super::{Encoded, GoUrl, UserInfo, allowed_in_host};

#[derive(Clone, Copy, PartialEq)]
enum Place {
    User,
    Host,
    Path,
    Fragment,
}

impl fmt::Display for GoUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.scheme.is_empty() {
            write!(f, "{}:", self.scheme)?;
        }
        if self.opaque.is_empty() {
            self.print_address(f)?;
        } else {
            f.write_str(&self.opaque)?;
        }
        if self.force_query || !self.raw_query.is_empty() {
            write!(f, "?{}", self.raw_query)?;
        }
        if !self.fragment.decoded.is_empty() {
            write!(f, "#{}", self.fragment.escaped(Place::Fragment))?;
        }
        Ok(())
    }
}

impl GoUrl {
    fn print_address(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.path.escaped(Place::Path);
        let nobody = self.host.is_empty() && self.user.is_none();
        if nobody && self.omit_host {
            return match path.strip_prefix("//") {
                Some(rest) => write!(f, "%2F/{rest}"),
                None => f.write_str(&path),
            };
        }
        if nobody && self.scheme.is_empty() {
            let segment = path.split('/').next().unwrap_or_default();
            let dot = if segment.contains(':') { "./" } else { "" };
            return write!(f, "{dot}{path}");
        }
        if !nobody || !path.is_empty() {
            f.write_str("//")?;
        }
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        f.write_str(&escape(self.host.as_bytes(), Place::Host))?;
        if !path.is_empty() && !path.starts_with('/') && !self.host.is_empty() {
            f.write_str("/")?;
        }
        f.write_str(&path)
    }
}

impl fmt::Display for UserInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&escape(&self.name, Place::User))?;
        match &self.password {
            Some(password) => write!(f, ":{}", escape(password, Place::User)),
            None => Ok(()),
        }
    }
}

impl Encoded {
    fn escaped(&self, place: Place) -> String {
        // `raw` is only set together with the value that it decodes to.
        if !self.raw.is_empty() && self.raw.bytes().all(|byte| is_valid(byte, place)) {
            return self.raw.clone();
        }
        if self.decoded == b"*" {
            return "*".to_owned();
        }
        escape(&self.decoded, place)
    }
}

fn is_valid(byte: u8, place: Place) -> bool {
    b"!$&'()*+,;=:@[]%".contains(&byte) || !must_escape(byte, place)
}

fn escape(text: &[u8], place: Place) -> String {
    let mut out = String::with_capacity(text.len());
    for &byte in text {
        if must_escape(byte, place) {
            out.push_str(&format!("%{byte:02X}"));
        } else {
            out.push(char::from(byte));
        }
    }
    out
}

fn must_escape(byte: u8, place: Place) -> bool {
    if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
        return false;
    }
    let allowed: &[u8] = match place {
        Place::User => b"$&+,;=",
        Place::Host => return !allowed_in_host(byte),
        Place::Path => b"$&+,/:;=@",
        Place::Fragment => b"$&+,/:;=?@!()*",
    };
    !allowed.contains(&byte)
}
