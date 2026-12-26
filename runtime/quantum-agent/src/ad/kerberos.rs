//! Kerberos ticket and hash classification (ported from
//! `decepticon.tools.ad.kerberos` + the `kerberos_classify` tool).
//!
//! Parses hashcat-formatted Kerberos hashes and base64 `.kirbi` blobs,
//! classifies the encryption type and recommends a hashcat mode. It never
//! cracks anything — that is hashcat's job.

use std::path::Path;
use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::python_tool::{pretty, python_tool, strip, text_arg};

/// `(prefix, kind, hashcat_mode)` — the Python `_HASH_PATTERNS`, whose regexes
/// are all literal prefixes, so a `starts_with` reproduces `pat.match`.
const HASH_PATTERNS: [(&str, &str, i64); 9] = [
    ("$krb5tgs$23$", "tgs-rc4", 13100),
    ("$krb5tgs$17$", "tgs-aes128", 19600),
    ("$krb5tgs$18$", "tgs-aes256", 19700),
    ("$krb5asrep$23$", "asrep-rc4", 18200),
    ("$krb5asrep$17$", "asrep-aes128", 29700),
    ("$krb5asrep$18$", "asrep-aes256", 29800),
    ("$krb5pa$23$", "preauth-rc4", 7500),
    ("$krb5pa$17$", "preauth-aes128", 19900),
    ("$krb5pa$18$", "preauth-aes256", 19800),
];

static PRINCIPAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\$krb5(?:tgs|asrep|pa)\$\d+\$\*?([^$*]+)\$([^$*]+)\$").expect("valid regex")
});
static BASE64: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9+/=]+$").expect("valid regex"));

const RC4_NOTE: &str = "RC4 encryption — attempt hashcat with rockyou.txt + common AD rule sets. \
Weak passwords crack in seconds.";

fn ticket(
    kind: &str,
    etype: &str,
    principal: Value,
    realm: Value,
    mode: Value,
    note: &str,
) -> Value {
    json!({
        "kind": kind,
        "etype": etype,
        "principal": principal,
        "realm": realm,
        "hashcat_mode": mode,
        "notes": [note],
    })
}

fn unknown(note: &str) -> Value {
    ticket(
        "unknown",
        "unknown",
        Value::Null,
        Value::Null,
        Value::Null,
        note,
    )
}

/// Principal + realm from a matched hash line, mirroring Python's `re.match`.
fn principal_realm(hash_line: &str) -> (Value, Value) {
    match PRINCIPAL.captures(hash_line) {
        Some(groups) => (json!(&groups[1]), json!(&groups[2])),
        None => (Value::Null, Value::Null),
    }
}

/// Classify one hashcat-format Kerberos hash line.
fn classify_hashcat_hash(hash_line: &str) -> Value {
    let hash_line = strip(hash_line);
    for (prefix, kind, mode) in HASH_PATTERNS {
        if !hash_line.starts_with(prefix) {
            continue;
        }
        let etype = if kind.contains("aes128") {
            "aes128"
        } else if kind.contains("aes256") {
            "aes256"
        } else {
            "rc4"
        };
        let (principal, realm) = principal_realm(hash_line);
        let note = if etype == "rc4" {
            RC4_NOTE.to_owned()
        } else {
            format!(
                "{} — crack only if a constrained wordlist + username heuristics are available. \
Slow without GPU.",
                etype.to_uppercase()
            )
        };
        let short_kind = kind.split('-').next().unwrap_or(kind);
        return ticket(short_kind, etype, principal, realm, json!(mode), &note);
    }
    unknown("hash format not recognised")
}

/// Classify a raw ticket string (hashcat hash or base64 `.kirbi`).
fn parse_ticket(raw: &str) -> Value {
    let raw = strip(raw);
    if raw.starts_with("$krb5") {
        return classify_hashcat_hash(raw);
    }
    if raw.len() >= 100 && BASE64.is_match(raw) {
        return ticket(
            "kirbi",
            "unknown",
            Value::Null,
            Value::Null,
            Value::Null,
            "looks like a base64 .kirbi — use `rubeus describe /ticket:<b64>` or \
`impacket-ticketConverter` to inspect encryption type and principal.",
        );
    }
    unknown("unrecognised ticket format")
}

fn call(_name: &str, _workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let input = text_arg(args, "hash_or_ticket", "");
    let ticket = if input.starts_with("$krb5") {
        classify_hashcat_hash(input)
    } else {
        parse_ticket(input)
    };
    Ok(pretty(&ticket))
}

pub fn tools() -> Vec<ToolRef> {
    vec![python_tool(
        "kerberos_classify",
        "Classify a Kerberos hash or .kirbi ticket and recommend a hashcat mode.\n\nAccepts ``$krb5tgs$...``, ``$krb5asrep$...``, and base64 .kirbi blobs.",
        &[("hash_or_ticket", None)],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn kerberos_tools_match_recorded_python_calls() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/ad_kerberos.json"),
            &tools(),
            call,
        );
    }

    #[tokio::test]
    async fn graph_call_classifies_in_a_real_graph() {
        let reply = parity::invoke_in_graph(
            tools(),
            "kerberos_classify",
            json!({"hash_or_ticket": "$krb5tgs$23$*svc$CORP.LOCAL$spn*$ck$ci"}),
            None,
        )
        .await;
        assert!(reply.contains("\"hashcat_mode\": 13100"), "{reply}");
    }
}
