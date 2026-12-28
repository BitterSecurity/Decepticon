//! Fallback, effort and compaction controls, and the observed runtime status.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::env::Env;
use crate::error::{Error, Result};
use crate::js;

static MODEL_ID: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/+@-]{0,255}$").ok());

const INVALID: &str = "Invalid runtime controls: use up to 8 unique fallback model IDs, effort auto/low/medium/high/max, and autocompact auto or 1024–10000000 tokens.";

/// Validated controls in the server's JSON form; members may be absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunControls(Map<String, Value>);

impl RunControls {
    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    fn parse(value: &Value) -> Option<Self> {
        let input = value.as_object()?;
        let known = ["fallback_models", "effort", "autocompact"];
        if input.keys().any(|key| !known.contains(&key.as_str())) {
            return None;
        }
        let mut output = Map::new();
        for (name, valid) in known.iter().zip([
            valid_fallback as fn(&Value) -> bool,
            valid_effort,
            valid_compact,
        ]) {
            if let Some(value) = input.get(*name) {
                if !valid(value) {
                    return None;
                }
                output.insert((*name).into(), value.clone());
            }
        }
        Some(Self(output))
    }
}

/// Whether text is a safe model identifier.
pub fn valid_model(id: &str) -> bool {
    MODEL_ID
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(id))
}

fn valid_fallback(value: &Value) -> bool {
    let Some(models) = value.as_array() else {
        return value.is_null();
    };
    models.len() <= 8
        && models
            .iter()
            .all(|model| model.as_str().is_some_and(valid_model))
        && models
            .iter()
            .enumerate()
            .all(|(index, model)| !models[..index].contains(model))
}

fn valid_effort(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|effort| ["auto", "low", "medium", "high", "max"].contains(&effort))
}

fn valid_compact(value: &Value) -> bool {
    value == "auto"
        || value.as_f64().is_some_and(|tokens| {
            tokens.fract() == 0.0 && (1024.0..=10_000_000.0).contains(&tokens)
        })
}

/// Controls requested by the environment; `None` when there are none.
pub fn read_run_controls(env: &Env) -> Result<Option<RunControls>> {
    let text = |name| js::trim(&env.text(name)).to_owned();
    let mut result = Map::new();
    let fallback = text("DECEPTICON_LLM__FALLBACK_MODELS");
    if !fallback.is_empty() {
        result.insert("fallback_models".into(), parse_fallback(&fallback)?);
    }
    let effort = text("DECEPTICON_LLM__EFFORT");
    if !effort.is_empty() {
        result.insert("effort".into(), effort.into());
    }
    let compact = text("DECEPTICON_LLM__AUTOCOMPACT");
    if !compact.is_empty() {
        let digits = compact.bytes().all(|byte| byte.is_ascii_digit());
        let tokens = compact.parse::<u64>().ok().filter(|_| digits);
        result.insert(
            "autocompact".into(),
            tokens.map_or_else(|| compact.into(), Value::from),
        );
    }
    let controls = RunControls::parse(&Value::Object(result)).ok_or_else(|| Error::new(INVALID))?;
    Ok((!controls.0.is_empty()).then_some(controls))
}

fn parse_fallback(text: &str) -> Result<Value> {
    Ok(match text {
        "auto" | "null" => Value::Null,
        "none" => Value::Array(Vec::new()),
        list if list.starts_with('[') => js::parse(list).map_err(|_| {
            Error::new("DECEPTICON_LLM__FALLBACK_MODELS must be a model list, auto or none.")
        })?,
        list => list
            .split(',')
            .map(|model| Value::from(js::trim(model)))
            .collect(),
    })
}

pub fn describe_run_controls(value: Option<&Value>) -> String {
    let empty = Value::Object(Map::new());
    let value = value.filter(|value| !value.is_null()).unwrap_or(&empty);
    let Some(RunControls(controls)) = RunControls::parse(value) else {
        return "unavailable (invalid checkpoint controls)".into();
    };
    let fallback = match controls.get("fallback_models").and_then(Value::as_array) {
        None => "configured chain".into(),
        Some(models) if models.is_empty() => "disabled".into(),
        Some(models) => models
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" → "),
    };
    let text = |name| controls.get(name).map_or_else(|| "auto".into(), js::string);
    format!(
        "fallback {fallback} · effort {} · autocompact {}",
        text("effort"),
        text("autocompact")
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compaction {
    #[default]
    NotChecked,
    Checking,
    Checked,
    Skipped,
}

impl Compaction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotChecked => "not checked",
            Self::Checking => "checking",
            Self::Checked => "checked",
            Self::Skipped => "skipped",
        }
    }
}

/// What the server reported about the active model call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeStatus {
    pub agent: String,
    pub route: String,
    pub served_model: Option<String>,
    pub effort: String,
    pub context_tokens: Option<f64>,
    pub context_window: Option<f64>,
    pub estimated: bool,
    /// Token limit, or `None` for `auto`.
    pub autocompact: Option<f64>,
    pub fallback_attempt: f64,
    pub compaction: Compaction,
}

/// Apply one custom stream event.
pub fn runtime_event(
    current: Option<RuntimeStatus>,
    kind: &str,
    data: &Value,
) -> Option<RuntimeStatus> {
    let model = data["model"].as_str().filter(|model| valid_model(model));
    if kind == "runtime_status" {
        return model.map(|model| initial_status(model, data)).or(current);
    }
    let mut status = current?;
    match (kind, model) {
        ("model_fallback_engaged", Some(model)) => {
            status.route = model.into();
            status.served_model = None;
            status.fallback_attempt = data["attempt"]
                .as_f64()
                .unwrap_or(status.fallback_attempt + 1.0);
        }
        ("compact.start", _) => status.compaction = Compaction::Checking,
        ("compact.end", _) => status.compaction = Compaction::Checked,
        ("summarization_skipped", _) => status.compaction = Compaction::Skipped,
        _ => {}
    }
    Some(status)
}

fn initial_status(model: &str, data: &Value) -> RuntimeStatus {
    RuntimeStatus {
        agent: js::slice(data["agent"].as_str().unwrap_or_default(), 0, 128),
        route: model.into(),
        effort: data["effort"]
            .as_str()
            .map_or_else(|| "provider default".into(), |text| js::slice(text, 0, 64)),
        context_tokens: data["context_tokens"]
            .as_f64()
            .filter(|tokens| *tokens >= 0.0),
        context_window: data["context_window"]
            .as_f64()
            .filter(|tokens| *tokens > 0.0),
        estimated: true,
        autocompact: data["autocompact"].as_f64(),
        ..RuntimeStatus::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NAMES: [&str; 3] = [
        "DECEPTICON_LLM__FALLBACK_MODELS",
        "DECEPTICON_LLM__EFFORT",
        "DECEPTICON_LLM__AUTOCOMPACT",
    ];

    fn read(values: [&str; 3]) -> Result<Option<Value>> {
        let env = Env::from_pairs(NAMES.into_iter().zip(values));
        Ok(read_run_controls(&env)?.map(|controls| controls.to_value()))
    }

    #[test]
    fn omits_unspecified_controls_and_parses_explicit_choices_and_resets() {
        assert_eq!(read(["", "", ""]), Ok(None));
        let expected = json!({ "fallback_models": ["openai/one", "openai/two"], "effort": "low", "autocompact": 4096 });
        assert_eq!(
            read(["openai/one,openai/two", "low", "4096"]),
            Ok(Some(expected))
        );
        assert_eq!(
            read(["none", "", ""]),
            Ok(Some(json!({ "fallback_models": [] })))
        );
        assert_eq!(
            read(["auto", "", ""]),
            Ok(Some(json!({ "fallback_models": null })))
        );
        assert_eq!(
            describe_run_controls(Some(&json!({ "fallback_models": [] }))),
            "fallback disabled · effort auto · autocompact auto"
        );
        assert_eq!(
            describe_run_controls(None),
            "fallback configured chain · effort auto · autocompact auto"
        );
        assert_eq!(
            describe_run_controls(Some(&json!({ "x": 1 }))),
            "unavailable (invalid checkpoint controls)"
        );
    }

    #[test]
    fn rejects_malformed_controls_before_dispatch() {
        for values in [
            ["", "extreme", ""],
            ["", "", "1023"],
            ["", "", "10000001"],
            ["a,a", "", ""],
            ["bad model", "", ""],
            ["[1]", "", ""],
        ] {
            assert_eq!(read(values), Err(Error::new(INVALID)), "{values:?}");
        }
        let message = read(["[", "", ""]).expect_err("list").message;
        assert_eq!(
            message,
            "DECEPTICON_LLM__FALLBACK_MODELS must be a model list, auto or none."
        );
    }

    #[test]
    fn tracks_observed_fallback_and_skipped_compaction_without_claiming_a_reduced_context() {
        let data = json!({ "model": "openai/primary", "effort": "low", "context_tokens": 5000, "autocompact": 4096 });
        let status = runtime_event(None, "runtime_status", &data);
        let fallback = json!({ "model": "openai/fallback", "attempt": 1 });
        let status = runtime_event(status, "model_fallback_engaged", &fallback);
        let status = runtime_event(status, "summarization_skipped", &json!({})).expect("status");
        assert_eq!(
            (status.route.as_str(), status.fallback_attempt),
            ("openai/fallback", 1.0)
        );
        assert_eq!(
            (status.context_tokens, status.estimated),
            (Some(5000.0), true)
        );
        assert_eq!(status.compaction.as_str(), "skipped");
        assert_eq!(runtime_event(None, "compact.start", &json!({})), None);
    }
}
