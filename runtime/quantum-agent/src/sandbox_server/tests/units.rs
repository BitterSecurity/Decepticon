//! Pure helpers against what Python returned.

use super::super::output::{
    completed, looks_like_prompt, new_output, strip_terminal_noise, truncate,
};
use super::super::process::utf8_locale;
use super::super::tmux::export_command;
use super::super::wait::next_interval;
use super::super::workspace::{
    WORKSPACE_ROOT, manager_key, normalize, safe_session_name, tmux_name,
};
use super::super::{decode_base64_lenient, decode_base64_strict, safe_log};
use super::*;

fn decoded(bytes: Option<Vec<u8>>) -> Value {
    bytes.map_or(json!({"raises": "error"}), |bytes| {
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        json!(hex)
    })
}

fn call(name: &str, args: &Value) -> Value {
    let text = |at: usize| args[at].as_str().unwrap();
    match name {
        "strip_noise" => json!(strip_terminal_noise(text(0))),
        "prompt" => json!(looks_like_prompt(text(0))),
        "new_output" => json!(new_output(text(0), text(1))),
        "truncate" => json!(truncate(text(0))),
        "completed" => {
            let code = i32::try_from(args[1].as_i64().unwrap()).unwrap();
            json!(completed(text(0), code, text(2)))
        }
        "normalize" => json!(normalize(WORKSPACE_ROOT, text(0))),
        "names" => {
            let workspace = normalize(WORKSPACE_ROOT, text(1));
            let session = text(0);
            json!([
                manager_key(WORKSPACE_ROOT, session, &workspace),
                tmux_name(WORKSPACE_ROOT, session, &workspace),
                format!("{workspace}/.sessions/{}.log", safe_session_name(session)),
            ])
        }
        "exports" => json!(export_command(
            &serde_json::from_value(args[0].clone()).unwrap()
        )),
        "base64" => decoded(decode_base64_lenient(text(0))),
        "base64_strict" => decoded(decode_base64_strict(text(0))),
        "interval" => json!(next_interval(args[0].as_f64().unwrap(), 0.5)),
        other => panic!("unknown unit {other}"),
    }
}

#[test]
fn helpers_match_recorded_python_results() {
    let fixture = fixture();
    for (name, cases) in fixture["units"].as_object().unwrap() {
        for case in cases.as_array().unwrap() {
            let actual = call(name, &case["args"]);
            let expected = &case["expected"];
            if expected.get("raises").is_some() {
                assert!(actual.get("raises").is_some(), "{name} {case}: {actual}");
            } else {
                assert_eq!(&actual, expected, "{name} {}", case["args"]);
            }
        }
    }
}

#[test]
fn only_proxy_and_own_variables_are_exported() {
    let names = ["SANDBOX_TOKEN", "AWS_SECRET_ACCESS_KEY", "PATH", "HOME"];
    let environment = names.map(|name| (name.to_owned(), "synthetic".to_owned()));
    assert_eq!(export_command(&environment.into()), "");
}

#[test]
fn caller_text_cannot_forge_a_log_line() {
    assert_eq!(safe_log("a\r\nb"), "a\\r\\nb");
}

#[test]
fn a_plain_locale_becomes_utf8_unless_it_was_demanded() {
    let added = |variables: &[(&str, &str)]| {
        let found = |name: &str| variables.iter().find(|(known, _)| *known == name);
        utf8_locale(|name| found(name).map(|(_, value)| value.into())).is_some()
    };
    assert!(added(&[]));
    assert!(added(&[("LANG", "C")]));
    assert!(added(&[("LC_ALL", ""), ("LANG", "POSIX")]));
    assert!(added(&[("LC_CTYPE", "C"), ("LANG", "en_US.UTF-8")]));
    assert!(!added(&[("LANG", "en_US.UTF-8")]));
    assert!(!added(&[("LC_ALL", "C")]));
}
