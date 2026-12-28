//! Replays the calls that were recorded from the Python code.

use serde_json::Value;

/// Runs `check` on the arguments and result of each recorded `unit` call.
/// `<cut>` splits fake tokens, so that secret scanners do not report them.
pub(crate) fn each_unit(fixture: &str, unit: &str, check: impl Fn(&[Value], &Value)) {
    let recorded: Value = serde_json::from_str(&fixture.replace("<cut>", "")).unwrap();
    let calls = recorded["units"][unit].as_array().unwrap();
    assert!(!calls.is_empty());
    for call in calls {
        check(call["args"].as_array().unwrap(), &call["expected"]);
    }
}
