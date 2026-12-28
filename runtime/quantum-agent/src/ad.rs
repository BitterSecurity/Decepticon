//! Active Directory analysis tools ported from `decepticon.tools.ad`.
//!
//! They mirror the Python `@tool` surface one-for-one. `kerberos_classify` is
//! attached to `ad_operator`; `adcs_audit` is deprecated and stays UNATTACHED.

pub mod adcs;
pub mod kerberos;

use quantum_agent_harness::prelude::ToolRef;

/// Every ported AD tool.
pub fn tools() -> Vec<ToolRef> {
    let mut all = kerberos::tools();
    all.extend(adcs::tools());
    all
}
