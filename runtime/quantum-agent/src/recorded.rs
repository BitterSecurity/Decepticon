//! Replays the calls that were recorded from the Python code.

use serde_json::Value;

/// A recorded file, without the `<cut>` that splits fake tokens in it, so that
/// secret scanners do not report them.
pub(crate) fn read_fixture(text: &str) -> Value {
    serde_json::from_str(&text.replace("<cut>", "")).unwrap()
}

/// Runs `check` on the arguments and result of each recorded `unit` call.
pub(crate) fn each_unit(fixture: &str, unit: &str, check: impl Fn(&[Value], &Value)) {
    let recorded = read_fixture(fixture);
    let calls = recorded["units"][unit].as_array().unwrap();
    assert!(!calls.is_empty());
    for call in calls {
        check(call["args"].as_array().unwrap(), &call["expected"]);
    }
}
