//! More of Go's standard library: unquoting, JSON escaping and lexical path
//! cleaning.

use std::path::{Path, PathBuf};

use crate::internal::platform::go::clean;

/// Go's `strconv.Unquote` for the double-quoted form that `%q` writes. Any other
/// input is `None`, as Go's error is for text that was never quoted.
pub fn unquote(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\n' => return None,
            '\\' => unquote_escape(&mut chars, &mut bytes)?,
            c => push_char(&mut bytes, c),
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn push_char(bytes: &mut Vec<u8>, c: char) {
    bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

fn unquote_escape(chars: &mut std::str::Chars<'_>, bytes: &mut Vec<u8>) -> Option<()> {
    let escape = chars.next()?;
    match escape {
        'a' => bytes.push(7),
        'b' => bytes.push(8),
        'f' => bytes.push(12),
        'n' => bytes.push(b'\n'),
        'r' => bytes.push(b'\r'),
        't' => bytes.push(b'\t'),
        'v' => bytes.push(11),
        '\\' | '"' => push_char(bytes, escape),
        'x' => bytes.push(u8::try_from(digits(chars, 2, 16, 0)?).ok()?),
        'u' => push_char(bytes, char::from_u32(digits(chars, 4, 16, 0)?)?),
        'U' => push_char(bytes, char::from_u32(digits(chars, 8, 16, 0)?)?),
        '0'..='7' => {
            let value = digits(chars, 2, 8, escape.to_digit(8)?)?;
            bytes.push(u8::try_from(value).ok()?);
        }
        _ => return None,
    }
    Some(())
}

fn digits(chars: &mut std::str::Chars<'_>, count: usize, radix: u32, start: u32) -> Option<u32> {
    let mut value = start;
    for _ in 0..count {
        value = value
            .checked_mul(radix)?
            .checked_add(chars.next()?.to_digit(radix)?)?;
    }
    Some(value)
}

/// Go's `encoding/json` also escapes `<`, `>`, `&` and the two JavaScript line
/// separators. They can only occur inside strings, so the rewrite is safe on a
/// whole document.
pub fn json_html_escape(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

/// Go's `filepath.Join`, for a base and further parts of another type.
pub fn join<P: AsRef<Path>>(base: impl AsRef<Path>, parts: impl IntoIterator<Item = P>) -> PathBuf {
    let mut path = base.as_ref().to_path_buf();
    for part in parts {
        path.push(part);
    }
    clean(&path)
}

/// Go's `filepath.Abs`.
pub fn abs(path: &Path) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(clean(path));
    }
    Ok(clean(&std::env::current_dir()?.join(path)))
}
