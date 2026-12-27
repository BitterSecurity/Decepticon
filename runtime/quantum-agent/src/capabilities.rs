//! Evidence gates and scorecards for specialist capabilities.
//!
//! Ports `decepticon/capabilities/evidence.py` and `scorecards.py`; the skill
//! contracts live in [`crate::skill_audit::contracts`].

pub mod evidence;
pub mod scorecards;

#[cfg(test)]
mod tests;
