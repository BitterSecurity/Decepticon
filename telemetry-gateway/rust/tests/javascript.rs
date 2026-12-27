//! JavaScript number, date and JSON texts. The expected values were printed by
//! Node 22 with `String`, `JSON.stringify` and `Date.prototype.toISOString`.

use decepticon_telemetry_gateway::json::{Json, Malformed, number_text, parse, write_value};
use decepticon_telemetry_gateway::posthog;
use decepticon_telemetry_gateway::schema::Batch;

#[test]
fn numbers_are_written_as_in_javascript() {
    for (number, expected) in [
        (0.0, "0"),
        (-0.0, "0"),
        (1.0, "1"),
        (-1.5, "-1.5"),
        (0.000001, "0.000001"),
        (0.0000001, "1e-7"),
        (0.00000015, "1.5e-7"),
        (123456789012345680000.0, "123456789012345680000"),
        (1e21, "1e+21"),
        (1.5e300, "1.5e+300"),
        (5e-324, "5e-324"),
        (0.1 + 0.2, "0.30000000000000004"),
        (100.0, "100"),
        (1718880000.1239, "1718880000.1239"),
    ] {
        assert_eq!(number_text(number), expected);
    }
}

#[test]
fn texts_keep_half_pairs_and_escape_controls() {
    let text = r#""a\"\\\/\b\f\n\r\t\u0001\ud800\u00e9\ud83d\ude42 ""#;
    let mut out = String::new();
    write_value(&mut out, &parse(text).unwrap());
    assert_eq!(out, r#""a\"\\/\b\f\n\r\t\u0001\ud800é🙂 ""#);
}

#[test]
fn malformed_documents_are_refused() {
    for text in [
        "",
        " ",
        "{",
        "[1,]",
        "{\"a\":1,}",
        "{\"a\"}",
        "01",
        "1.",
        ".5",
        "-",
        "+1",
        "1e",
        "tru",
        "nul",
        "NaN",
        "\"",
        "\"\\x\"",
        "\"\\u12\"",
        "\"\\u12g4\"",
        "\"\n\"",
        "1 2",
        "[1}",
        "\u{a0}1",
        "'a'",
        "{a:1}",
    ] {
        assert_eq!(parse(text), Err(Malformed), "{text:?}");
    }
}

#[test]
fn deep_nesting_does_not_exhaust_the_stack() {
    let depth = 1_000_000;
    let text = "[".repeat(depth) + &"]".repeat(depth);
    assert!(matches!(parse(&text), Ok(Json::List(_))));
    assert_eq!(parse(&text[1..]), Err(Malformed));
}

fn timestamp(seconds: &str) -> Option<String> {
    let batch = format!(
        r#"{{"schema_version":"1.0","tier":"A","install_id":"1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
        "client":{{"decepticon_version":"1","os":"linux"}},"events":[{{"type":"tool.call","ts":{seconds}}}]}}"#
    );
    let batch = Batch::check(parse(&batch).unwrap()).unwrap();
    let body = posthog::body(&batch, None).ok()?;
    let (_, rest) = body.split_once(r#""timestamp":""#)?;
    Some(rest.split_once('"')?.0.to_owned())
}

#[test]
fn times_are_written_as_in_javascript() {
    for (seconds, expected) in [
        ("0", Some("1970-01-01T00:00:00.000Z")),
        ("1718880000.1239", Some("2024-06-20T10:40:00.123Z")),
        ("951782400", Some("2000-02-29T00:00:00.000Z")),
        ("4107542399", Some("2100-02-28T23:59:59.000Z")),
        ("253402300800", Some("+010000-01-01T00:00:00.000Z")),
        ("8640000000000", Some("+275760-09-13T00:00:00.000Z")),
        ("8640000000001", None),
    ] {
        assert_eq!(timestamp(seconds).as_deref(), expected, "{seconds}");
    }
}
