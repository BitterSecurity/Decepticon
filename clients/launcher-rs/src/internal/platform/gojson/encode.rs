use serde::Serialize;

use crate::internal::platform::go::Error;

/// `json.Marshal`.
pub(crate) fn marshal(value: &impl Serialize) -> Result<String, Error> {
    let json = serde_json::to_string(value).map_err(|error| Error::new(error.to_string()))?;
    Ok(json_html_escape(&json))
}

/// Go's `encoding/json` also escapes `<`, `>`, `&` and the two JavaScript line
/// separators. They can only occur inside strings, so the rewrite is safe on a
/// whole document.
pub(crate) fn json_html_escape(json: &str) -> String {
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
