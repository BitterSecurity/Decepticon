//! Library pieces around an engagement run: recordings of model and tool calls
//! and their replay, continuous red teaming on infrastructure changes, and the
//! checkpoint written when the process gets a termination signal. No agent or
//! server uses them; a host program installs what it needs.

pub mod cart;
pub mod recording;
pub mod shutdown;
pub mod task_spec;
