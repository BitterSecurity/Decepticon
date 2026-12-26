use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{Fail, messages};
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use serde_json::{Map, Value, json};

pub const DEFAULT_BUDGET_TOKENS: i64 = 400_000;
const BUDGET_ENV: &str = "AUTOBOT_BUDGET_TOKENS";

pub fn configured_budget_tokens(raw: Option<&str>) -> Result<i64, String> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_BUDGET_TOKENS);
    };
    let value = raw
        .parse::<i64>()
        .map_err(|error| format!("{BUDGET_ENV} must be an integer: {error}"))?;
    if value < 0 {
        return Err(format!("{BUDGET_ENV} must be >= 0 (0 disables the cap)"));
    }
    Ok(value)
}

pub struct TokenBudgetMiddleware {
    cap_override: Option<i64>,
}

impl TokenBudgetMiddleware {
    pub fn from_env() -> Self {
        Self { cap_override: None }
    }

    pub fn with_cap(cap_tokens: i64) -> Self {
        Self {
            cap_override: Some(cap_tokens),
        }
    }

    fn cap(&self) -> Result<i64, Fail> {
        if let Some(cap) = self.cap_override {
            return Ok(cap);
        }
        configured_budget_tokens(std::env::var(BUDGET_ENV).ok().as_deref())
            .map_err(|error| Fail::Py("ValueError", error))
    }
}

impl Middleware for TokenBudgetMiddleware {
    fn name(&self) -> String {
        "TokenBudgetMiddleware".into()
    }

    fn has_after_model(&self) -> bool {
        true
    }

    fn can_jump_to(&self, hook: &str) -> Vec<&'static str> {
        if hook == "after_model" {
            vec!["end"]
        } else {
            Vec::new()
        }
    }

    fn after_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let cap = self.cap()?;
            if cap <= 0 {
                return Ok(None);
            }
            let total = cumulative_tokens(state);
            if total < cap {
                return Ok(None);
            }
            let note = format!(
                "[AutoBot budget] Token cap reached ({total} >= {cap} tokens, \
AUTOBOT_BUDGET_TOKENS). The run stopped here; findings so far stand \
as reported. Raise AUTOBOT_BUDGET_TOKENS or run focused follow-ups."
            );
            Ok(Some(vec![
                ("jump_to".into(), json!("end")),
                (
                    "messages".into(),
                    json!([messages::ai(note.as_str(), None, &[])]),
                ),
            ]))
        })
    }
}

fn cumulative_tokens(state: &Map<String, Value>) -> i64 {
    state
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| is_ai(message))
        .map(usage_tokens)
        .sum()
}

fn is_ai(message: &Value) -> bool {
    matches!(
        message.get("type").and_then(Value::as_str),
        Some("ai" | "AIMessage")
    ) || message.get("role").and_then(Value::as_str) == Some("assistant")
}

fn usage_tokens(message: &Value) -> i64 {
    let Some(usage) = message.get("usage_metadata") else {
        return 0;
    };
    usage
        .get("input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + usage
            .get("output_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_defaults_and_zero_disables() {
        assert_eq!(configured_budget_tokens(None).unwrap(), 400_000);
        assert_eq!(configured_budget_tokens(Some("")).unwrap(), 400_000);
        assert_eq!(configured_budget_tokens(Some("0")).unwrap(), 0);
        assert_eq!(configured_budget_tokens(Some("12")).unwrap(), 12);
        assert!(configured_budget_tokens(Some("-1")).is_err());
        assert!(configured_budget_tokens(Some("nope")).is_err());
    }

    #[test]
    fn cumulative_usage_counts_ai_input_and_output_tokens() {
        let state = json!({
            "messages": [
                {"type": "human", "content": "hi"},
                {"type": "ai", "content": "a", "usage_metadata": {"input_tokens": 10, "output_tokens": 4}},
                {"type": "ai", "content": "b", "usage_metadata": {"input_tokens": 3, "output_tokens": 2}},
            ]
        });
        assert_eq!(cumulative_tokens(state.as_object().unwrap()), 19);
    }
}
