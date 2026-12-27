//! Maps runner actions to Obscura's MCP tools and their arguments.

use serde_json::{Map, Value, json};

use super::{Fault, invalid_request};
use crate::python_tool::{strip, truthy, type_name};

type Args = Map<String, Value>;

const DEFAULT_TIMEOUT: f64 = 60.0;
const WAIT_TIMEOUT: f64 = 30.0;

/// Python `float(value)`.
fn float(value: &Value) -> Result<f64, Fault> {
    match value {
        Value::Bool(flag) => Ok(f64::from(u8::from(*flag))),
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| Fault::Crash("number out of range".into())),
        Value::String(text) => strip(text)
            .parse()
            .map_err(|_| Fault::Crash("could not convert string to float".into())),
        // The runner reports a TypeError as an unavailable provider.
        other => Err(Fault::Coded(
            "provider_unavailable",
            format!(
                "float() argument must be a string or a real number, not '{}'",
                type_name(other)
            ),
        )),
    }
}

fn given<'a>(args: &'a Args, name: &str) -> Option<&'a Value> {
    args.get(name).filter(|value| truthy(value))
}

/// `args[name] or default` as a number.
fn number(args: &Args, name: &str, default: f64) -> Result<f64, Fault> {
    given(args, name).map_or(Ok(default), float)
}

/// How long the browser may take for one action.
pub(super) fn timeout(args: &Args) -> Result<f64, Fault> {
    let seconds = number(args, "timeout_s", 0.0)?;
    let milliseconds = number(args, "timeout_ms", 0.0)?;
    Ok(DEFAULT_TIMEOUT + seconds + milliseconds / 1000.0)
}

/// Copies the arguments that are present, under Obscura's names.
fn pick(args: &Args, names: &[(&str, &str)]) -> Args {
    names
        .iter()
        .filter_map(|(name, renamed)| Some(((*renamed).to_owned(), args.get(*name)?.clone())))
        .filter(|(_, value)| !value.is_null())
        .collect()
}

fn same(args: &Args, names: &[&str]) -> Args {
    let names: Vec<_> = names.iter().map(|name| (*name, *name)).collect();
    pick(args, &names)
}

/// The element to act on, with one more argument that defaults to empty text.
fn on_element(args: &Args, extra: Option<(&str, &str)>) -> Result<Args, Fault> {
    let mut mapped: Args = ["ref", "selector"]
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), given(args, name)?.clone())))
        .collect();
    if mapped.is_empty() {
        return Err(invalid_request(
            "pass `ref` (from browser_snapshot) or `selector`",
        ));
    }
    if let Some((name, renamed)) = extra {
        let value = args.get(name).cloned().unwrap_or_else(|| json!(""));
        mapped.insert(renamed.into(), value);
    }
    Ok(mapped)
}

fn wait(args: &Args) -> Result<(&'static str, Args), Fault> {
    let seconds = number(args, "timeout_s", WAIT_TIMEOUT)?;
    let (tool, name, timeout) = if given(args, "selector").is_some() {
        ("browser_wait_for", "selector", json!(seconds))
    } else if given(args, "text").is_some() {
        ("browser_wait_for_text", "text", json!(seconds))
    } else if given(args, "function").is_some() {
        let milliseconds = json!((seconds * 1000.0) as i64);
        ("browser_wait_for_function", "function", milliseconds)
    } else {
        return Err(invalid_request(
            "wait needs one of `selector`, `text` or `function`",
        ));
    };
    let mut mapped = same(args, &[name]);
    mapped.insert("timeout".into(), timeout);
    Ok((tool, mapped))
}

/// Actions that need an element or a condition.
fn checked_tool(action: &str, args: &Args) -> Option<Result<(&'static str, Args), Fault>> {
    let mapped = match action {
        "click" => on_element(args, None).map(|args| ("browser_click", args)),
        "fill" => on_element(args, Some(("value", "value"))).map(|args| ("browser_fill", args)),
        "type_text" => on_element(args, Some(("text", "text"))).map(|args| ("browser_type", args)),
        "wait" => wait(args),
        _ => return None,
    };
    Some(mapped)
}

/// Obscura's tool for `action`, and the arguments it takes over by name.
fn plain_tool(action: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match action {
        "back" => ("browser_back", &[]),
        "forward" => ("browser_forward", &[]),
        "reload" => ("browser_reload", &[]),
        "snapshot" => ("browser_snapshot", &["max_chars"]),
        "markdown" => ("browser_markdown", &["max_chars"]),
        "links" => ("browser_links", &["limit", "internal_only"]),
        "forms" => ("browser_detect_forms", &[]),
        "search_text" => (
            "browser_search",
            &["query", "case_sensitive", "limit", "context_chars"],
        ),
        "press" => ("browser_press_key", &["key", "selector"]),
        "select" => ("browser_select_option", &["selector", "value"]),
        "fill_form" => (
            "browser_fill_form",
            &["fields", "submit_ref", "submit_selector"],
        ),
        "scroll" => (
            "browser_scroll",
            &["direction", "amount", "ref", "selector"],
        ),
        "network_list" => ("browser_network_requests", &[]),
        "console_list" => ("browser_console_messages", &[]),
        "cookies_get" => ("browser_get_cookies", &["domain"]),
        "cookie_set" => (
            "browser_set_cookie",
            &["name", "value", "domain", "path", "secure", "http_only"],
        ),
        "cookies_clear" => ("browser_clear_cookies", &[]),
        "tab_new" => ("browser_tab_new", &["url"]),
        "tab_list" => ("browser_tab_list", &[]),
        "tab_switch" => ("browser_tab_switch", &["tab_id"]),
        "tab_close" => ("browser_tab_close", &["tab_id"]),
        "screenshot" => ("browser_screenshot", &["width", "height"]),
        "pdf" => ("browser_pdf", &["landscape", "print_background"]),
        "close" => ("browser_close", &[]),
        _ => return None,
    })
}

pub(super) fn tool_call(action: &str, args: &Args) -> Result<(&'static str, Args), Fault> {
    if let Some(mapped) = checked_tool(action, args) {
        return mapped;
    }
    match action {
        "navigate" => {
            let names = [("url", "url"), ("wait_until", "waitUntil")];
            Ok(("browser_navigate", pick(args, &names)))
        }
        "evaluate" => {
            let names = [("expression", "expression"), ("timeout_ms", "timeoutMs")];
            Ok(("browser_evaluate", pick(args, &names)))
        }
        _ => plain_tool(action)
            .map(|(tool, names)| (tool, same(args, names)))
            .ok_or_else(|| {
                Fault::Coded(
                    "unsupported_action",
                    format!("obscura does not implement {action}"),
                )
            }),
    }
}
