//! `util.parseEnv` from Node 22.

use std::collections::BTreeMap;

fn is_blank(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n')
}

/// The text after the next newline, if there is one.
fn next_line(text: &str) -> &str {
    text.split_once('\n').map_or("", |(_, rest)| rest)
}

/// Entries sorted by name; a repeated name keeps the last value.
pub fn parse_env(input: &str) -> BTreeMap<String, String> {
    let input = input.replace('\r', "");
    let mut entries = BTreeMap::new();
    let mut rest = input.trim_matches(is_blank);
    while !rest.is_empty() {
        let line = rest.split('\n').next().unwrap_or_default();
        if line.is_empty() || line.starts_with('#') || !line.contains('=') {
            rest = next_line(rest).trim_start_matches(is_blank);
            continue;
        }
        let (name, value) = rest.split_once('=').unwrap_or((line, ""));
        let name = name.trim_matches(is_blank);
        let empty = value.is_empty() || value.starts_with('\n');
        if name.is_empty() && !empty {
            // Node reads on right after the `=`.
            rest = value.trim_start_matches(is_blank);
            continue;
        }
        // Node keeps `export ` when nothing follows the `=`.
        let name = name
            .strip_prefix("export ")
            .map(|name| name.trim_matches(is_blank))
            .filter(|_| !empty)
            .unwrap_or(name);
        let (value, remaining) = parse_value(value);
        entries.insert(name.into(), value);
        rest = remaining.trim_start_matches(is_blank);
    }
    entries
}

/// The value and the text after its line. Quoted values may span lines.
fn parse_value(text: &str) -> (String, &str) {
    if let Some(rest) = text.strip_prefix('\n') {
        return (String::new(), rest);
    }
    let text = text.trim_start_matches(is_blank);
    let Some(quote) = text
        .chars()
        .next()
        .filter(|ch| matches!(ch, '"' | '\'' | '`'))
    else {
        let line = text.split('\n').next().unwrap_or_default();
        let value = line.split('#').next().unwrap_or_default();
        return (value.trim_matches(is_blank).into(), next_line(text));
    };
    let Some(end) = text[1..].find(quote) else {
        return (
            text.split('\n').next().unwrap_or_default().into(),
            next_line(text),
        );
    };
    let value = &text[1..=end];
    let value = if quote == '"' {
        value.replace("\\n", "\n")
    } else {
        value.into()
    };
    (value, next_line(&text[end + 2..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/golden/dotenv.json`: results recorded from Node 22.
    #[test]
    fn parses_like_node() {
        type Case = (String, Vec<(String, String)>);
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../tests/golden/dotenv.json")).expect("golden");
        assert!(cases.len() > 600);
        for (input, expected) in cases {
            let expected = expected.into_iter().collect();
            assert_eq!(parse_env(&input), expected, "{input:?}");
        }
    }
}
