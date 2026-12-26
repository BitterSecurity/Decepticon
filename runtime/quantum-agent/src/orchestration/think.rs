//! A scratchpad tool with no side effects.

use std::path::Path;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value};

use crate::python_tool::python_tool;

fn call(
    _name: &str,
    _workspace: Option<&Path>,
    _args: &Map<String, Value>,
) -> Result<String, Fail> {
    Ok("Thought recorded. Continue with your next action.".into())
}

pub fn tools() -> Vec<ToolRef> {
    vec![python_tool(
        "think",
        "Use this tool to think through a problem step by step.\n\nWHEN TO USE: When you need to reason through a complex decision,\nplan an attack chain, or work through exploit logic without taking\nany action. This tool has NO side effects.\n\nArgs:\n    thought: Your reasoning/analysis",
        &[("thought", None)],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn think_matches_the_recorded_python_call() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/orchestration.json"),
            &tools(),
            call,
        );
    }
}
