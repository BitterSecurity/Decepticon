//! Active Directory analysis tools ported from `decepticon.tools.ad`.
//!
//! Every tool here is UNATTACHED: `tools()` returns the `ToolRef`s but no role
//! wires them in. They mirror the Python `@tool` surface one-for-one.

pub mod kerberos;

use quantum_agent_harness::prelude::ToolRef;

/// Every ported AD tool.
pub fn tools() -> Vec<ToolRef> {
    kerberos::tools()
}
