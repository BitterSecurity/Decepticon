//! Subdomain alias resolution.
//!
//! Parity port of `decepticon.skill_audit.aliases`. Unknown values pass
//! through unchanged (trimmed + lowercased) so the validator can flag them
//! against the canonical list directly.

/// Explicit alias -> canonical mapping.
pub const SUBDOMAIN_ALIASES: &[(&str, &str)] = &[
    ("reverser", "reverse-engineering"),
    ("re", "reverse-engineering"),
    ("contracts", "smart-contracts"),
    ("cloud-native", "cloud"),
    ("ad", "active-directory"),
    // Abbreviations and spelling variants.
    ("phish", "phishing"),
    ("ics", "ics-ot"),
    ("c2", "command-and-control"),
    ("post-exploitation", "post-exploit"),
    ("supplychain", "supply-chain"),
    // Web-exploitation sub-categories collapsed into the parent phase.
    ("api", "web-exploitation"),
    ("injection", "web-exploitation"),
    ("client-side", "web-exploitation"),
    ("authentication", "web-exploitation"),
    ("authorization", "web-exploitation"),
    ("redirect", "web-exploitation"),
    ("cache", "web-exploitation"),
    // Specialized values aliased to the closest canonical phase.
    ("infrastructure", "command-and-control"),
    ("cryptanalysis", "credential-access"),
    ("verification", "analyst"),
    ("deconfliction", "orchestration"),
];

/// Translate a possibly-aliased subdomain into its canonical form.
///
/// Case-insensitive. Unknown values pass through unchanged (trimmed and
/// lowercased) so the validator can report a precise error.
pub fn resolve_subdomain(raw: &str) -> String {
    let key = raw.trim().to_ascii_lowercase();
    for (alias, canonical) in SUBDOMAIN_ALIASES {
        if *alias == key {
            return (*canonical).to_owned();
        }
    }
    key
}
