//! The graph partition that a tool call may use. The run's state and its
//! configuration both name it, and a call is refused when they disagree.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value};

use super::binding::valid_label;
use crate::python_tool::{strip, truthy};

const REPORT_TOOLS: [&str; 5] = [
    "report_hackerone",
    "report_bugcrowd_csv",
    "report_executive",
    "report_timeline",
    "report_sarif",
];

fn refused(message: &str) -> Fail {
    Fail::Py("ReportingScopeError", message.into())
}

/// The partition for a call of `tool`. Report tools read operator state, so
/// they always need one. Other tools need a valid one only when the state
/// names an engagement.
pub(super) fn trusted_tool_scope(
    tool: &str,
    state: &Value,
    context: Option<&Value>,
) -> Result<Option<String>, Fail> {
    let state = state.as_object();
    let name = state.and_then(label);
    if name.is_none() && !REPORT_TOOLS.contains(&tool) {
        return Ok(None);
    }
    let state = state.ok_or_else(|| refused("trusted engagement state missing"))?;
    let empty = Map::new();
    let config = match context {
        None => &empty,
        Some(context) => {
            super::configurable(Some(context)).ok_or_else(|| refused("run config invalid"))?
        }
    };
    let name = name
        .and_then(Value::as_str)
        .filter(|name| *name == strip(name) && valid_label(name))
        .ok_or_else(|| refused("trusted graph engagement label invalid"))?;
    for key in ["engagement_name", "kg_engagement", "workspace_path"] {
        if let Some(configured) = config.get(key)
            && configured != state.get(key).unwrap_or(&Value::Null)
        {
            return Err(refused("run config and engagement state mismatch"));
        }
    }
    Ok(Some(name.to_owned()))
}

fn label(state: &Map<String, Value>) -> Option<&Value> {
    ["kg_engagement", "engagement_name"]
        .iter()
        .find_map(|key| state.get(*key).filter(|name| truthy(name)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::research::recon_replay::each_unit;

    #[test]
    fn scopes_match_recorded_python_calls() {
        let units = include_str!("../../fixtures/parity-units/internals_middleware.json");
        each_unit(units, "report_scope", |args, expected| {
            let context = Some(&args[2]).filter(|config| !config.is_null());
            let actual = match trusted_tool_scope(args[0].as_str().unwrap(), &args[1], context) {
                Ok(scope) => json!({"scope": scope}),
                Err(Fail::Py(kind, message)) => json!({"raises": kind, "message": message}),
                Err(error) => panic!("{error:?}"),
            };
            assert_eq!(actual, *expected, "{args:?}");
        });
    }
}
