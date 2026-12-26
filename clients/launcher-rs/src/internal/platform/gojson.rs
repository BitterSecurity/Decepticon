//! Go's `encoding/json`. Decoding has case-insensitive keys, duplicate keys that
//! merge, replaced broken text, and Go's error messages. Serde differs in each,
//! and these documents decide what an engagement is authorized to touch.

mod decode;
mod encode;
mod parse;
#[cfg(test)]
mod tests;

pub(crate) use decode::{GoValue, RawMessage, go_struct, mismatch, same_key};
pub(crate) use encode::{json_html_escape, marshal};
pub(crate) use parse::Node;

use crate::internal::platform::go::Error;

const UNEXPECTED_END: &str = "unexpected end of JSON input";

/// `json.Unmarshal` into a fresh value.
pub(crate) fn unmarshal<T: GoValue>(data: &[u8]) -> Result<T, Error> {
    let mut parser = parse::Parser::new(data);
    let node = parser.document()?;
    decode(&node)
}

/// `json.NewDecoder(body).Decode`: only the first value is read.
pub(crate) fn decode_first<T: GoValue>(data: &[u8]) -> Result<T, Error> {
    let mut parser = parse::Parser::new(data);
    if parser.at_end() {
        return Err(Error::new("EOF"));
    }
    let node = parser.first_value().map_err(|error| {
        if error.to_string() == UNEXPECTED_END {
            return Error::new("unexpected EOF");
        }
        error
    })?;
    decode(&node)
}

/// Decodes an already parsed part of a document.
pub(crate) fn decode<T: GoValue>(node: &Node) -> Result<T, Error> {
    let mut value = T::default();
    value.merge(node, &root_name(&T::go_type()))?;
    Ok(value)
}

/// Errors start with the name of the type that is decoded into, if it has one:
/// `Release.assets.0.name`.
fn root_name(go_type: &str) -> String {
    let named = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_';
    match go_type.split_once('.') {
        Some((_, name)) if go_type.chars().all(named) => name.to_owned(),
        _ => String::new(),
    }
}
