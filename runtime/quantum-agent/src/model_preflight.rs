//! Refuses a model id that is not a real one.

use quantum_agent_harness::prelude::Fail;

use crate::evidence::python_repr_str;
use crate::python_tool::{python_error, strip};
use crate::role_models::is_placeholder;

const ERROR: &str = "ModelPreflightError";

/// Refuses a model id that is missing or still the text of a template.
pub fn require_callable_model(model: &str) -> Result<(), Fail> {
    let name = strip(model);
    let slug = name.split_once('/').map_or(name, |(_, slug)| slug);
    if !is_placeholder(name) && !is_placeholder(slug) {
        return Ok(());
    }
    let shown = if name.is_empty() { "<empty>" } else { name };
    Err(python_error(
        ERROR,
        format!(
            "Model {} is missing or a placeholder, not a configured model. Run `decepticon onboard` to select a provider and a real model id, or set the matching *_MODEL value in ~/.decepticon/.env.",
            python_repr_str(shown)
        ),
    ))
}
