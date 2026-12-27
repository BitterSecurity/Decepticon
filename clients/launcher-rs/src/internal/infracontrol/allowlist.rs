use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use super::Error;
use crate::internal::platform::go::{getenv, quote};

/// The workload catalog from ADR-0006. It lives in the binary, not in
/// user-visible config, so editing `.env` cannot grant `ops_start("malicious")`.
/// Add a workload here and as a profile in docker-compose.yml.
pub const DEFAULT_ALLOWLIST: [&str; 12] = [
    "ad",
    "c2-sliver",
    "c2-havoc",
    "reversing",
    "phishing",
    "mobile",
    "wireless",
    "cloud",
    "iot",
    "ics",
    "forensics",
    "supply-chain",
];

/// Lets tests and plugin authors append (never remove) names without
/// rebuilding the binary.
pub const ALLOWLIST_EXTRA_ENV: &str = "DECEPTICON_OPS_ALLOWLIST_EXTRA";

/// The names compose accepts as profile labels, capped like a DNS label.
static WORKLOAD_NAME: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,62}$"));

fn is_workload_name(name: &str) -> bool {
    WORKLOAD_NAME.as_ref().is_ok_and(|re| re.is_match(name))
}

/// The resolved permission set used by the daemon.
#[derive(Debug, Clone)]
pub struct Allowlist {
    members: BTreeSet<String>,
}

/// The default catalog merged with `DECEPTICON_OPS_ALLOWLIST_EXTRA`. An invalid
/// extra name is an error rather than silently dropped.
pub fn load_allowlist() -> Result<Allowlist, Error> {
    let mut members: BTreeSet<String> = DEFAULT_ALLOWLIST.map(str::to_owned).into();
    for name in getenv(ALLOWLIST_EXTRA_ENV).split(',').map(str::trim) {
        if name.is_empty() {
            continue;
        }
        if !is_workload_name(name) {
            return Err(Error::new(format!(
                "{ALLOWLIST_EXTRA_ENV}: invalid workload name {}",
                quote(name)
            )));
        }
        members.insert(name.to_owned());
    }
    Ok(Allowlist { members })
}

impl Allowlist {
    /// Whether `name` is a valid workload and in the resolved allowlist. The
    /// server asks this before any docker shell-out.
    #[must_use]
    pub fn permits(&self, name: &str) -> bool {
        is_workload_name(name) && self.members.contains(name)
    }

    /// The resolved allowlist, sorted for stable health responses.
    #[must_use]
    pub fn members(&self) -> Vec<String> {
        self.members.iter().cloned().collect()
    }
}
