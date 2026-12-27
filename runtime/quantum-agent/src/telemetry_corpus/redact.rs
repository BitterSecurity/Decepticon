//! The redaction gate between the exported corpus and training.
//!
//! The client's masker knows patterns; it cannot know a company name in free
//! prose. Here one model call reports what still identifies a target, code
//! masks it, and a second call without knowledge of the first looks for
//! anything left. A trajectory that fails in any way is quarantined.

mod cli;
mod masking;
mod reply;

use futures::{StreamExt, TryStreamExt};
use quantum_agent_harness::prelude::Fail;

use crate::python_object::{Py, or_default};
use crate::python_tool::{python_error, strip};

#[cfg(test)]
pub(super) use cli::Script;
pub use cli::run;
pub(super) use masking::{Identifier, apply_identifiers, text_windows};
use masking::{is_placeholder, occurs};
pub(super) use reply::{parse_json, redaction_identifiers, verification_verdict};

pub(super) const FIND_PROMPT: &str = include_str!("redact/find.txt");
pub(super) const VERIFY_PROMPT: &str = include_str!("redact/verify.txt");

pub(super) const CLEAN: &str = "clean";

/// A model that answers one window of text; the answer is its raw message.
pub(super) trait Model {
    async fn ask(&self, prompt: &'static str, window: &str) -> Result<Py, Fail>;
}

pub(super) struct Limits {
    /// Characters of one model call.
    pub(super) window: i64,
    /// Calls at the same time for one trajectory.
    pub(super) workers: i64,
}

/// A reply that breaks the contract of the gate.
fn invalid_reply() -> Fail {
    python_error(reply::INVALID, "")
}

/// Gives the trajectory and `clean`, or the reason to keep it out of training.
/// The reason never holds text from the corpus, a reply or an error.
pub(super) async fn redact_trajectory(
    trajectory: &Py,
    limits: &Limits,
    model: &impl Model,
) -> (Py, &'static str) {
    match examine(trajectory, limits, model).await {
        Ok(result) => result,
        Err(Fail::Py(reply::INVALID, _)) => (trajectory.clone(), "error: invalid_model_reply"),
        Err(_) => (trajectory.clone(), "error: processing_failed"),
    }
}

async fn examine(
    trajectory: &Py,
    limits: &Limits,
    model: &impl Model,
) -> Result<(Py, &'static str), Fail> {
    let steps = or_default(trajectory.get("steps")?, Py::List(Vec::new())).items()?;
    let size = usize::try_from(limits.window)
        .ok()
        .filter(|size| *size > 0)
        .ok_or_else(|| python_error("ValueError", ""))?;
    let windows = text_windows(&steps, size)?;
    if windows.iter().all(|window| strip(window).is_empty()) {
        return Ok((trajectory.clone(), "empty"));
    }
    let replies = ask_all(model, FIND_PROMPT, &windows, limits.workers).await?;
    let found = reported(&steps, &windows, &replies)?;
    let (steps, _) = apply_identifiers(&steps, &found)?;
    let left = |found: &Identifier| !is_placeholder(&found.value) && occurs(&steps, &found.value);
    if found.iter().any(left) {
        return Err(invalid_reply());
    }
    let windows = text_windows(&steps, size)?;
    let replies = ask_all(model, VERIFY_PROMPT, &windows, limits.workers).await?;
    let targets = replies
        .iter()
        .map(verification_verdict)
        .collect::<Result<Vec<_>, _>>()?;
    let mut redacted = trajectory.clone();
    if let Py::Dict(fields) = &mut redacted {
        fields.insert("steps".into(), Py::List(steps));
    }
    let named = targets.iter().flatten().any(|target| !target.is_masked());
    let verdict = if named {
        "verifier: identifying_target"
    } else {
        CLEAN
    };
    Ok((redacted, verdict))
}

/// Asks about every window, a few at a time, until one fails in window order.
async fn ask_all(
    model: &impl Model,
    prompt: &'static str,
    windows: &[String],
    workers: i64,
) -> Result<Vec<Py>, Fail> {
    let workers = usize::try_from(workers).unwrap_or(0).max(1);
    let calls = windows.iter().map(|window| async move {
        let answer = model.ask(prompt, window).await?;
        parse_json(answer.str_method("strip")?)
    });
    futures::stream::iter(calls)
        .buffered(workers)
        .try_collect()
        .await
}

/// The distinct identifiers of all replies. Each must be literal text of its
/// window and of one field, and a value must keep one type.
fn reported(steps: &[Py], windows: &[String], replies: &[Py]) -> Result<Vec<Identifier>, Fail> {
    let mut found: Vec<Identifier> = Vec::new();
    for (window, reply) in windows.iter().zip(replies) {
        for item in redaction_identifiers(reply)? {
            if !window.contains(&item.value) || !occurs(steps, &item.value) {
                return Err(invalid_reply());
            }
            match found.iter().find(|known| known.value == item.value) {
                Some(known) if known.kind != item.kind => return Err(invalid_reply()),
                Some(_) => {}
                None => found.push(item),
            }
        }
    }
    Ok(found)
}
