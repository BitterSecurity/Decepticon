//! Display parsing of the untrusted tool output envelope. The envelope is for
//! the model; the transcript shows its content with a compact badge.

const OPEN: &str = "<untrusted_tool_output>";
const OPEN_PREFIX: &str = "<untrusted_tool_output";
const CLOSE: &str = "</untrusted_tool_output>";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UntrustedParts {
    pub inner: String,
    pub origin: String,
    pub risk: String,
}

/// Byte offsets stand in for the original's indexes; every bound is ASCII.
pub fn parse_untrusted_envelope(content: &str) -> Option<UntrustedParts> {
    if !content.contains(OPEN_PREFIX) {
        return None;
    }
    let close = content.rfind(CLOSE)?;
    // The original carries on from index -1 when the tag has attributes.
    let (open, header_start) = match content.find(OPEN) {
        Some(open) => (open, open + OPEN.len()),
        None => (0, OPEN.len() - 1),
    };
    let newline = content[open..].find('\n').map(|at| open + at);
    // `slice(start, -1)` when there is no newline.
    let header_end = newline.unwrap_or_else(|| floor(content, content.len().saturating_sub(1)));
    let header = span(content, header_start, header_end);
    let inner = span(content, newline.map_or(0, |at| at + 1), close);
    Some(UntrustedParts {
        inner: crate::js::trim(inner).into(),
        origin: attribute(header, "origin="),
        risk: attribute(header, "risk="),
    })
}

fn span(text: &str, start: usize, end: usize) -> &str {
    let start = floor(text, start);
    text.get(start..end).unwrap_or_default()
}

fn floor(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// `/name="?([^"\n]*)"?/`.
fn attribute(header: &str, name: &str) -> String {
    let Some(at) = header.find(name) else {
        return String::new();
    };
    let value = &header[at + name.len()..];
    let value = value.strip_prefix('"').unwrap_or(value);
    value.split(['"', '\n']).next().unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_header_and_content() {
        let text = "<untrusted_tool_output> origin=\"web\" risk=high\na</untrusted_tool_output>b\n</untrusted_tool_output>";
        let parts = parse_untrusted_envelope(text).expect("envelope");
        assert_eq!(
            (
                parts.inner.as_str(),
                parts.origin.as_str(),
                parts.risk.as_str()
            ),
            ("a</untrusted_tool_output>b", "web", "high")
        );
        assert_eq!(parse_untrusted_envelope("plain"), None);
        assert_eq!(
            parse_untrusted_envelope("<untrusted_tool_output>\nopen"),
            None
        );
    }
}
