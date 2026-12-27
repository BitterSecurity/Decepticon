//! Replays the lenient reading that `test_rust_document_parity.py` records.

use serde::Serialize;
use serde_json::{Value, json};

use super::{Field, Timestamp, validate};
use crate::python_tool::parity::assert_units;

const FIXTURE: &str = include_str!("../../fixtures/parity-units/pydantic_fields.json");

fn read<T: Field + Serialize>(value: &Value) -> Value {
    match validate::<T>(value) {
        Ok(value) => json!({"returns": value}),
        Err(_) => json!({"returns": "<ValidationError>"}),
    }
}

fn time(value: &Value) -> Value {
    match validate::<Timestamp>(value) {
        Ok(time) => json!({"returns": [time, time.isoformat()]}),
        Err(_) => json!({"returns": "<ValidationError>"}),
    }
}

#[test]
fn fields_match_recorded_python_results() {
    assert_units(FIXTURE, |name, value| match name {
        "int" => read::<i64>(value),
        "bool" => read::<bool>(value),
        "float" => read::<f64>(value),
        _ => time(value),
    });
}

/// Python takes these numbers. JSON or a 64-bit integer cannot hold them.
#[test]
fn numbers_without_a_json_or_64_bit_form_are_refused() {
    for text in ["nan", "inf", "-Infinity"] {
        assert!(validate::<f64>(&json!(text)).is_err());
    }
    assert!(validate::<i64>(&json!("99999999999999999999")).is_err());
}
