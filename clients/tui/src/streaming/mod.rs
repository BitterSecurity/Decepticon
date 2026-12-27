//! Shared LangGraph stream types and helpers (port of `clients/shared/streaming`).

mod scope;
mod sessions;
mod utils;

pub use scope::machine_scope_targets;
pub use sessions::{SessionStatus, StreamEvent, SubAgentSession, derive_sub_agent_sessions};
pub use utils::{extract_text, strip_result_tags};

/// Stream modes requested for every run.
pub const STREAM_MODES: [&str; 4] = ["values", "messages", "updates", "custom"];
