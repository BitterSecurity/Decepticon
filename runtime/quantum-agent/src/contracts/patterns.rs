//! Regex heuristics for common Solidity bugs.

use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;
use serde::Serialize;

use crate::python_text::{python_regex, regex_error, splitlines};
use crate::python_tool::strip;

/// One pattern match, serialized in Python's key order.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ContractFinding {
    pub(crate) id: String,
    pub(crate) rule: &'static str,
    pub(crate) severity: &'static str,
    pub(crate) line: usize,
    pub(crate) snippet: String,
    pub(crate) description: &'static str,
    pub(crate) cwe: &'static str,
    pub(crate) recommendation: &'static str,
}

struct Pattern {
    rule: &'static str,
    regex: &'static str,
    severity: &'static str,
    description: &'static str,
    cwe: &'static str,
    recommendation: &'static str,
}

const PATTERNS: &[Pattern] = &[
    Pattern {
        rule: "reentrancy.external-call-before-write",
        regex: r"(?i)\.call\s*\{[^}]*value\s*:\s*[^}]*\}\(",
        severity: "high",
        description: "Low-level .call{value:...} is used. Ensure state updates happen BEFORE the external call (checks-effects-interactions) and add ReentrancyGuard.",
        cwe: "CWE-841",
        recommendation: "Move state updates above the external call; add nonReentrant modifier.",
    },
    Pattern {
        rule: "auth.tx-origin",
        regex: r"\btx\.origin\b",
        severity: "high",
        description: "tx.origin used for authorization. Phishing contracts can impersonate users via relayed calls.",
        cwe: "CWE-290",
        recommendation: "Use msg.sender with access-controlled roles.",
    },
    Pattern {
        rule: "delegatecall.unchecked-target",
        regex: r"(?i)delegatecall\s*\(",
        severity: "critical",
        description: "delegatecall to a non-constant address lets the callee read/write this contract's storage — often catastrophic (parity multisig class).",
        cwe: "CWE-829",
        recommendation: "Only delegatecall to an immutable, audited implementation.",
    },
    Pattern {
        rule: "randomness.block-timestamp",
        regex: r"\b(block\.timestamp|now)\b",
        severity: "medium",
        description: "block.timestamp / now used as entropy. Miners can influence timestamps within a ~15s window.",
        cwe: "CWE-338",
        recommendation: "Use Chainlink VRF or commit-reveal for randomness.",
    },
    Pattern {
        rule: "signature.ecrecover-unchecked",
        regex: r"ecrecover\s*\(",
        severity: "medium",
        description: "ecrecover can return address(0) on malformed input. Unchecked callers accept zero-address signatures as valid.",
        cwe: "CWE-347",
        recommendation: "require(recovered != address(0), \"bad sig\") immediately after ecrecover.",
    },
    Pattern {
        rule: "proxy.uninitialized-impl",
        regex: r"\binitialize\b\s*\([^)]*\)\s*(external|public)",
        severity: "high",
        description: "initialize() is public/external. Upgradeable proxies must invoke initialize() in the same transaction as deployment OR guard it with the Initializable modifier.",
        cwe: "CWE-665",
        recommendation: "Add `initializer` modifier from OZ Initializable and call _disableInitializers() in the implementation constructor.",
    },
    Pattern {
        rule: "access.missing-modifier",
        regex: r"function\s+\w+\s*\([^)]*\)\s*(public|external)(?!.*(onlyOwner|onlyRole|onlyAdmin|nonReentrant|whenNotPaused|only\w+))",
        severity: "medium",
        description: "Public/external function without an access modifier. Confirm it is intentionally callable by anyone.",
        cwe: "CWE-284",
        recommendation: "Add an access modifier, or comment why it is intentionally permissionless.",
    },
    Pattern {
        rule: "math.unchecked-cast",
        regex: r"\buint(?:8|16|32|64|128)\s*\(\s*\w+\s*\)",
        severity: "medium",
        description: "Narrowing uint → smaller uint without SafeCast. Values above the target range wrap silently and can bypass checks.",
        cwe: "CWE-197",
        recommendation: "Use OZ SafeCast.toUintNN or explicit range check.",
    },
    Pattern {
        rule: "flashloan.callback-no-auth",
        regex: r"function\s+(executeOperation|onFlashLoan|flashLoanCallback)\s*\([^)]*\)\s*(external|public)",
        severity: "high",
        description: "Flash loan callback without an initiator check. Attackers can directly call it to impersonate an in-progress flash loan.",
        cwe: "CWE-306",
        recommendation: "require(msg.sender == address(LENDING_POOL)) and require(initiator == address(this)).",
    },
    Pattern {
        rule: "oracle.single-source-price",
        regex: r"(getPrice|latestAnswer|slot0|getReserves)\s*\(",
        severity: "medium",
        description: "Reads from a single on-chain price source without TWAP or secondary oracle. Manipulable via large swaps / flash loans.",
        cwe: "CWE-345",
        recommendation: "Use Chainlink with heartbeat check + a TWAP fallback.",
    },
    Pattern {
        rule: "call.return-ignored",
        regex: r"\b(bool\s+success,\s*bytes\s+memory\s*\w*\s*=\s*)?\w+\.call\b[^;]*;",
        severity: "low",
        description: "Low-level call result not explicitly required to be true. Failing external calls may be silently ignored.",
        cwe: "CWE-252",
        recommendation: "require(success) after every .call().",
    },
];

static REGEXES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    PATTERNS
        .iter()
        .map(|pattern| python_regex(pattern.regex))
        .collect()
});

/// Runs every pattern over `source` and orders the findings by line, then rule.
///
/// Line numbers count `\n` only, while snippets come from `splitlines()`, which
/// also breaks on other separators, as in Python.
pub(crate) fn scan_solidity_source(source: &str) -> Result<Vec<ContractFinding>, Fail> {
    let lines = splitlines(source);
    let newlines: Vec<_> = source.match_indices('\n').map(|(at, _)| at).collect();
    let mut findings = Vec::new();
    for (pattern, regex) in PATTERNS.iter().zip(REGEXES.iter()) {
        for found in regex.find_iter(source) {
            let start = found.map_err(regex_error)?.start();
            let line = newlines.partition_point(|at| *at < start) + 1;
            let snippet = lines.get(line - 1).map_or("", |line| strip(line));
            findings.push(ContractFinding {
                id: format!("sol-{:04}", findings.len() + 1),
                rule: pattern.rule,
                severity: pattern.severity,
                line,
                snippet: snippet.chars().take(160).collect(),
                description: pattern.description,
                cwe: pattern.cwe,
                recommendation: pattern.recommendation,
            });
        }
    }
    findings.sort_by(|left, right| (left.line, left.rule).cmp(&(right.line, right.rule)));
    Ok(findings)
}
