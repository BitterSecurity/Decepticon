use std::collections::BTreeMap;

use super::{Node, RawMessage, decode_first, unmarshal};

fn parse(text: &str) -> Result<Node, String> {
    let value = unmarshal::<RawMessage>(text.as_bytes());
    value
        .map(|raw| raw.0.unwrap())
        .map_err(|error| error.to_string())
}

#[test]
fn nesting_is_limited_and_does_not_exhaust_the_stack() {
    let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
    assert_eq!(parse(&nested(10_001)).unwrap_err(), "exceeded max depth");
    assert!(parse(&nested(10_000)).is_ok());
    let objects = r#"{"a":"#.repeat(10_001) + "1" + &"}".repeat(10_001);
    assert_eq!(parse(&objects).unwrap_err(), "exceeded max depth");
}

#[test]
fn escapes_decode_and_broken_ones_are_named() {
    let decoded = parse(r#""\"\\\/\b\f\n\r\t\u00e9\uD83D\uDE00\ud800\u0041\udc00""#);
    let expected = "\"\\/\u{8}\u{c}\n\r\t\u{e9}\u{1f600}\u{fffd}A\u{fffd}";
    assert_eq!(decoded, Ok(Node::String(expected.to_owned())));
    for (text, error) in [
        (r#""\u12"#, "unexpected end of JSON input"),
        (r#""\u12""#, r#"invalid escape sequence `\u12"` in string"#),
        (r#""\u12xy""#, r"invalid escape sequence `\u12xy` in string"),
        ("\"\\`\"", r#"invalid escape sequence "\\`" in string"#),
        (
            "'",
            r"invalid character '\'' looking for beginning of value",
        ),
    ] {
        assert_eq!(parse(text).unwrap_err(), error, "{text}");
    }
}

#[test]
fn numbers_keep_their_text() {
    for text in ["0", "-0", "12", "1.50", "1e2", "1E+2", "-1.5e-3"] {
        assert_eq!(parse(text), Ok(Node::Number(text.to_owned())));
    }
    for text in ["1.", "1.x", "1e", "1e+", "-", "-x", "+1", ".5"] {
        assert!(parse(text).is_err(), "{text}");
    }
}

#[test]
fn a_stream_yields_its_first_value_only() {
    let first = decode_first::<i64>(b" 1 garbage").unwrap();
    assert_eq!(first, 1);
    assert_eq!(decode_first::<i64>(b" ").unwrap_err().to_string(), "EOF");
}

#[test]
fn maps_replace_values_and_name_the_failed_key() {
    super::go_struct! {
        struct Network {
            id: String = "ID", "Id";
            labels: BTreeMap<String, Vec<i64>> = "Labels", "Labels";
        }
    }
    let parse = |text: &str| {
        let network: Network = unmarshal(text.as_bytes()).map_err(|error| error.to_string())?;
        Ok((network.id, network.labels))
    };
    let labels = |pairs: &[(&str, i64)]| -> BTreeMap<String, Vec<i64>> {
        let entry = |(key, value): &(&str, i64)| (key.to_string(), vec![*value]);
        pairs.iter().map(entry).collect()
    };
    let text = r#"{"ID":"x","Labels":{"a":[1],"a":[2]},"labels":{"b":[3]}}"#;
    let want = ("x".to_owned(), labels(&[("a", 2), ("b", 3)]));
    assert_eq!(parse(text), Ok(want));
    let text = r#"{"Labels":{"a":[1]},"Labels":null}"#;
    assert_eq!(parse(text), Ok((String::new(), labels(&[]))));
    for (text, error) in [
        (
            r#"{"Labels":[]}"#,
            "json: cannot unmarshal array into Go struct field .Labels of type map[string][]int",
        ),
        (
            r#"{"Labels":{"a":3}}"#,
            "json: cannot unmarshal number into Go struct field .Labels.a of type []int",
        ),
    ] {
        assert_eq!(parse(text), Err(error.to_owned()));
    }
}
