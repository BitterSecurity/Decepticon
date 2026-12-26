//! Python values as `json.loads` gives them, with the operations ported tools use
//! on them. Unlike `serde_json::Value` this holds NaN and the infinities, and
//! every failed operation carries Python's exception type and text.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde_json::Value;

use crate::evidence::{python_float, python_repr_str};
use crate::python_tool::python_error;

pub(crate) type Dict = IndexMap<String, Py>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Py {
    None,
    Bool(bool),
    /// Decimal digits; Python integers have no size limit.
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<Py>),
    Dict(Dict),
}

impl From<bool> for Py {
    fn from(flag: bool) -> Self {
        Self::Bool(flag)
    }
}

impl From<usize> for Py {
    fn from(number: usize) -> Self {
        Self::Int(number.to_string())
    }
}

impl From<u16> for Py {
    fn from(number: u16) -> Self {
        Self::Int(number.to_string())
    }
}

impl From<f64> for Py {
    fn from(number: f64) -> Self {
        Self::Float(number)
    }
}

impl From<&str> for Py {
    fn from(text: &str) -> Self {
        Self::Str(text.to_owned())
    }
}

impl From<String> for Py {
    fn from(text: String) -> Self {
        Self::Str(text)
    }
}

impl<T: Into<Py>> From<Option<T>> for Py {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::None, Into::into)
    }
}

impl<T: Into<Py>> From<Vec<T>> for Py {
    fn from(items: Vec<T>) -> Self {
        Self::List(items.into_iter().map(Into::into).collect())
    }
}

impl From<&Value> for Py {
    fn from(value: &Value) -> Self {
        match value {
            Value::Null => Self::None,
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Number(number) => {
                let text = number.to_string();
                if text.contains(['.', 'e', 'E']) {
                    Self::Float(number.as_f64().unwrap_or(f64::NAN))
                } else {
                    Self::Int(text)
                }
            }
            Value::String(text) => Self::Str(text.clone()),
            Value::Array(items) => Self::List(items.iter().map(Self::from).collect()),
            Value::Object(map) => Self::Dict(
                map.iter()
                    .map(|(key, item)| (key.clone(), Self::from(item)))
                    .collect(),
            ),
        }
    }
}

/// A Python dict literal.
pub(crate) fn dict<const N: usize>(entries: [(&str, Py); N]) -> Py {
    Py::Dict(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

impl Py {
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
        }
    }

    pub(crate) fn truthy(&self) -> bool {
        match self {
            Self::None => false,
            Self::Bool(flag) => *flag,
            Self::Int(digits) => digits != "0",
            Self::Float(number) => *number != 0.0,
            Self::Str(text) => !text.is_empty(),
            Self::List(items) => !items.is_empty(),
            Self::Dict(map) => !map.is_empty(),
        }
    }

    pub(crate) fn repr(&self) -> String {
        match self {
            Self::None => "None".into(),
            Self::Bool(true) => "True".into(),
            Self::Bool(false) => "False".into(),
            Self::Int(digits) => digits.clone(),
            Self::Float(number) => python_float(*number),
            Self::Str(text) => python_repr_str(text),
            Self::List(items) => {
                let items: Vec<_> = items.iter().map(Self::repr).collect();
                format!("[{}]", items.join(", "))
            }
            Self::Dict(map) => {
                let items: Vec<_> = map
                    .iter()
                    .map(|(key, item)| format!("{}: {}", python_repr_str(key), item.repr()))
                    .collect();
                format!("{{{}}}", items.join(", "))
            }
        }
    }

    /// Python `str(value)`.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Str(text) => text.clone(),
            other => other.repr(),
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn is(&self, text: &str) -> bool {
        self.as_str() == Some(text)
    }

    /// Python `value.<method>` on something that must be a `str`.
    pub(crate) fn str_method(&self, method: &str) -> Result<&str, Fail> {
        self.as_str().ok_or_else(|| self.missing_attribute(method))
    }

    fn missing_attribute(&self, name: &str) -> Fail {
        python_error(
            "AttributeError",
            format!("'{}' object has no attribute '{name}'", self.type_name()),
        )
    }

    /// Python `value.get(key)`.
    pub(crate) fn get(&self, key: &str) -> Result<Option<&Self>, Fail> {
        match self {
            Self::Dict(map) => Ok(map.get(key)),
            other => Err(other.missing_attribute("get")),
        }
    }

    /// Python `value.get(key, default)`.
    pub(crate) fn get_or(&self, key: &str, default: impl Into<Self>) -> Result<Self, Fail> {
        Ok(self.get(key)?.cloned().unwrap_or_else(|| default.into()))
    }

    /// Python `value[key]` with a string key.
    pub(crate) fn item(&self, key: &str) -> Result<&Self, Fail> {
        match self {
            Self::Dict(map) => map
                .get(key)
                .ok_or_else(|| python_error("KeyError", python_repr_str(key))),
            Self::List(_) => Err(type_error(
                "list indices must be integers or slices, not str",
            )),
            Self::Str(_) => Err(type_error("string indices must be integers, not 'str'")),
            other => Err(other.not_subscriptable()),
        }
    }

    /// Python `value[0]`.
    pub(crate) fn first(&self) -> Result<Self, Fail> {
        match self {
            Self::List(items) => items
                .first()
                .cloned()
                .ok_or_else(|| python_error("IndexError", "list index out of range")),
            Self::Str(text) => text
                .chars()
                .next()
                .map(|ch| Self::Str(ch.to_string()))
                .ok_or_else(|| python_error("IndexError", "string index out of range")),
            Self::Dict(_) => Err(python_error("KeyError", "0")),
            other => Err(other.not_subscriptable()),
        }
    }

    /// Python `value[:end]`.
    pub(crate) fn head(&self, end: usize) -> Result<Self, Fail> {
        match self {
            Self::List(items) => Ok(Self::List(items.iter().take(end).cloned().collect())),
            Self::Str(text) => Ok(Self::Str(text.chars().take(end).collect())),
            Self::Dict(_) => Err(python_error(
                "KeyError",
                format!("slice(None, {end}, None)"),
            )),
            other => Err(other.not_subscriptable()),
        }
    }

    fn not_subscriptable(&self) -> Fail {
        type_error(&format!(
            "'{}' object is not subscriptable",
            self.type_name()
        ))
    }

    /// Python `text in value`.
    pub(crate) fn contains(&self, text: &str) -> Result<bool, Fail> {
        match self {
            Self::Dict(map) => Ok(map.contains_key(text)),
            Self::List(items) => Ok(items.iter().any(|item| item.is(text))),
            Self::Str(whole) => Ok(whole.contains(text)),
            other => Err(type_error(&format!(
                "argument of type '{}' is not iterable",
                other.type_name()
            ))),
        }
    }

    /// The items of `for item in value`.
    pub(crate) fn items(&self) -> Result<Vec<Self>, Fail> {
        match self {
            Self::List(items) => Ok(items.clone()),
            Self::Dict(map) => Ok(map.keys().map(|key| Self::Str(key.clone())).collect()),
            Self::Str(text) => Ok(text.chars().map(|ch| Self::Str(ch.to_string())).collect()),
            other => Err(type_error(&format!(
                "'{}' object is not iterable",
                other.type_name()
            ))),
        }
    }

    /// Python `len(value)`.
    pub(crate) fn len(&self) -> Result<usize, Fail> {
        match self {
            Self::List(items) => Ok(items.len()),
            Self::Dict(map) => Ok(map.len()),
            Self::Str(text) => Ok(text.chars().count()),
            other => Err(type_error(&format!(
                "object of type '{}' has no len()",
                other.type_name()
            ))),
        }
    }

    /// A text that is equal for two values exactly when Python treats them as the
    /// same dict key. Lists and dicts cannot be keys.
    pub(crate) fn hash_key(&self) -> Result<String, Fail> {
        match self {
            Self::None => Ok("none".into()),
            Self::Bool(flag) => Ok(format!("n:{}", i32::from(*flag))),
            Self::Int(digits) => Ok(format!("n:{digits}")),
            Self::Float(number) if number.fract() == 0.0 => {
                Ok(format!("n:{number:.0}").replace("n:-0", "n:0"))
            }
            Self::Float(number) => Ok(format!("n:{number}")),
            Self::Str(text) => Ok(format!("s:{text}")),
            Self::List(_) | Self::Dict(_) => Err(type_error(&format!(
                "unhashable type: '{}'",
                self.type_name()
            ))),
        }
    }
}

/// `value or default` for a missing key or a falsy value.
pub(crate) fn or_default(value: Option<&Py>, default: Py) -> Py {
    match value {
        Some(value) if value.truthy() => value.clone(),
        _ => default,
    }
}

pub(crate) fn type_error(message: &str) -> Fail {
    python_error("TypeError", message)
}

fn is_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// Python `text.split()`.
pub(crate) fn split_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_space).filter(|word| !word.is_empty())
}

/// Python `text.splitlines()`.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    let breaks = |ch: char| {
        matches!(
            ch,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'
                ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(end) = rest.find(breaks) {
        lines.push(&rest[..end]);
        let ch_len = rest[end..].chars().next().map_or(1, char::len_utf8);
        let skip = if rest[end..].starts_with("\r\n") {
            2
        } else {
            ch_len
        };
        rest = &rest[end + skip..];
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

/// Python `text.encode("ascii")`.
pub(crate) fn encode_ascii(text: &str) -> Result<Vec<u8>, Fail> {
    let chars: Vec<char> = text.chars().collect();
    let Some(start) = chars.iter().position(|ch| !ch.is_ascii()) else {
        return Ok(text.as_bytes().to_vec());
    };
    let run = chars[start..]
        .iter()
        .take_while(|ch| !ch.is_ascii())
        .count();
    let place = if run == 1 {
        let code = chars[start] as u32;
        let escaped = match code {
            0..=0xff => format!("\\x{code:02x}"),
            0x100..=0xffff => format!("\\u{code:04x}"),
            _ => format!("\\U{code:08x}"),
        };
        format!("character '{escaped}' in position {start}")
    } else {
        format!("characters in position {start}-{}", start + run - 1)
    };
    Err(python_error(
        "UnicodeEncodeError",
        format!("'ascii' codec can't encode {place}: ordinal not in range(128)"),
    ))
}

/// Python `int(text)`, when the number fits.
pub(crate) fn python_int(text: &str) -> Option<i64> {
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

/// Python `repr(data)` for bytes.
pub(crate) fn bytes_repr(data: &[u8]) -> String {
    let quote = if data.contains(&b'\'') && !data.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = format!("b{quote}");
    for &byte in data {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\'' if quote == '\'' => out.push_str("\\'"),
            0x20..=0x7e => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push(quote);
    out
}

/// Python `f"{type(error).__name__}: {error}"`.
pub(crate) fn error_line(error: &Fail) -> String {
    match error {
        Fail::Py(kind, message) => format!("{kind}: {message}"),
        other => format!("{other:?}"),
    }
}

/// Python `str(error)`.
pub(crate) fn error_text(error: &Fail) -> String {
    match error {
        Fail::Py(_, message) => message.clone(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_python_keys_share_one_hash_key() {
        let one = Py::Int("1".into()).hash_key().unwrap();
        assert_eq!(Py::Bool(true).hash_key().unwrap(), one);
        assert_eq!(Py::Float(1.0).hash_key().unwrap(), one);
        assert_ne!(Py::from("1").hash_key().unwrap(), one);
        assert_eq!(
            Py::Float(-0.0).hash_key().unwrap(),
            Py::Int("0".into()).hash_key().unwrap()
        );
        assert_ne!(
            Py::Float(-0.5).hash_key().unwrap(),
            Py::Float(0.5).hash_key().unwrap()
        );
        assert!(Py::List(vec![]).hash_key().is_err());
    }

    #[test]
    fn split_lines_uses_every_python_line_break() {
        assert_eq!(
            split_lines("a\r\nb\rc\n\nd\u{85}e\u{2028}f\n"),
            ["a", "b", "c", "", "d", "e", "f"]
        );
        assert!(split_lines("").is_empty());
    }
}
