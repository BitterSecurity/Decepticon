//! Replays `packages/decepticon/tests/unit/capabilities/test_rust_capability_parity.py`.

use serde_json::{Value, json};

use super::compile;
use crate::python_tool::parity::assert_units;

const FIXTURE: &str = include_str!("../../fixtures/parity-units/python_patterns.json");

/// Where a pattern is found, in characters, or Python's error text.
fn search(args: &Value) -> Value {
    let (pattern, text) = (args[0].as_str().unwrap(), args[1].as_str().unwrap());
    match compile(pattern) {
        Ok(regex) => {
            let chars = |end: usize| text[..end].chars().count();
            let found = regex.find(text).unwrap();
            json!(found.map(|found| [chars(found.start()), chars(found.end())]))
        }
        Err(error) => json!(error),
    }
}

#[test]
fn patterns_match_recorded_python_searches() {
    assert_units(FIXTURE, |_, args| json!({"returns": search(args)}));
}

/// Python accepts these; refusing them never passes a proof by mistake.
#[test]
fn unsupported_patterns_are_refused() {
    for pattern in ["(?a)\\w", "(?a:\\w)", "\\N{EM DASH}", "(a(?(1)b|c))"] {
        assert!(compile(pattern).unwrap_err().contains("not supported"));
    }
}
