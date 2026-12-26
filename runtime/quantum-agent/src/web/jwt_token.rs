//! JWT (RFC 7519) parsing, forging and weak-secret cracking. The `jwt_parse` tool
//! has its own parser in `web::jwt`, which gives no access to the signature.
//!
//! This is a research toolkit: a malformed token is parsed as far as possible and
//! its defects are reported as findings.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use quantum_agent_harness::prelude::Fail;
use sha2::{Sha256, Sha384, Sha512};

use crate::python_json;
use crate::python_tool::{now_seconds, python_error, strip};
use crate::python_value::{Dict, Py, encode_ascii, type_error};

/// The weak secrets scanners try first.
pub(crate) const DEFAULT_WEAK_SECRETS: [&str; 17] = [
    "",
    "secret",
    "password",
    "admin",
    "changeme",
    "token",
    "jwt",
    "key",
    "your-256-bit-secret",
    "mysecret",
    "supersecret",
    "secretkey",
    "default",
    "test",
    "hello",
    "123456",
    "example",
];

const CLAIM_NAMES: [&str; 7] = ["iss", "sub", "aud", "exp", "nbf", "iat", "jti"];
const HEADER_NAMES: [&str; 5] = ["alg", "typ", "kid", "jku", "x5u"];

/// A parsed token. `header` and `claims` hold the known fields first, in the order
/// the tools print them.
#[derive(Debug)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the knowledge graph tools read the findings")
)]
pub(crate) struct Token {
    pub(crate) header: Dict,
    pub(crate) claims: Dict,
    pub(crate) expired: bool,
    pub(crate) findings: Vec<String>,
    signature: Vec<u8>,
    raw: String,
}

/// Python `base64.urlsafe_b64decode(text + padding)`: characters outside the
/// alphabet are skipped, and only the padding after the last of them counts.
pub(crate) fn b64url_decode(text: &str) -> Result<Vec<u8>, Fail> {
    if !text.is_ascii() {
        return Err(python_error(
            "ValueError",
            "string argument should contain only ASCII characters",
        ));
    }
    let padding = "=".repeat((4 - text.len() % 4) % 4);
    let mut out = Vec::new();
    let (mut filled, mut pads, mut last) = (0, 0, 0u8);
    for byte in text.bytes().chain(padding.bytes()) {
        let bits = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => {
                pads += 1;
                continue;
            }
            _ => continue,
        };
        pads = 0;
        match filled {
            0 => {}
            1 => out.push(last << 2 | bits >> 4),
            2 => out.push(last << 4 | bits >> 2),
            _ => out.push(last << 6 | bits),
        }
        filled = (filled + 1) % 4;
        last = bits;
    }
    if filled == 0 || (filled >= 2 && filled + pads >= 4) {
        Ok(out)
    } else {
        Err(python_error("ValueError", "Incorrect padding"))
    }
}

/// Decodes one JSON segment. `None` means it is not base64url JSON.
fn segment(text: &str) -> Result<Option<Py>, Fail> {
    let raw = if text.is_empty() {
        Ok(b"{}".to_vec())
    } else {
        b64url_decode(text)
    };
    match raw.and_then(|raw| python_json::loads(&String::from_utf8_lossy(&raw))) {
        Ok(value) => Ok(Some(value)),
        Err(error) if python_json::is_value_error(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Moves the known fields of `data` to the front; null ones are dropped.
fn known_first(data: &Py, names: &[&str]) -> Result<Dict, Fail> {
    // Python reads every field with `.get`, which fails on anything but a dict.
    data.get("")?;
    let Py::Dict(data) = data else {
        return Ok(Dict::new());
    };
    let known = names
        .iter()
        .filter_map(|name| data.get(*name).map(|value| ((*name).to_owned(), value)))
        .filter(|(_, value)| **value != Py::None);
    let extra = data
        .iter()
        .filter(|(key, _)| !names.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value));
    Ok(known
        .chain(extra)
        .map(|(key, value)| (key, value.clone()))
        .collect())
}

/// `alg` and `typ` have defaults, and stay in the header even when null.
fn header_fields(data: &Py) -> Result<Dict, Fail> {
    let mut header = Dict::from_iter([
        ("alg".to_owned(), data.get_or("alg", "none")?),
        ("typ".to_owned(), data.get_or("typ", "JWT")?),
    ]);
    for (key, value) in known_first(data, &HEADER_NAMES)? {
        header.insert(key, value);
    }
    Ok(header)
}

/// Python `exp < int(time.time())`.
fn is_past(exp: &Py, now: i64) -> Result<bool, Fail> {
    match exp {
        Py::Bool(flag) => Ok(i64::from(*flag) < now),
        Py::Int(digits) => Ok(match digits.parse::<i64>() {
            Ok(exp) => exp < now,
            Err(_) => digits.starts_with('-'),
        }),
        Py::Float(exp) => Ok(*exp < now as f64),
        other => Err(type_error(&format!(
            "'<' not supported between instances of '{}' and 'int'",
            other.type_name()
        ))),
    }
}

/// Parses a token without verifying it. Defects are findings, not errors; it only
/// fails where Python does, on a header or body that is not a JSON object.
pub(crate) fn parse_token(token: &str) -> Result<Token, Fail> {
    let raw = strip(token).to_owned();
    let mut findings = Vec::new();
    let mut parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 3 {
        findings.push(format!(
            "malformed: expected 3 segments, got {}",
            parts.len()
        ));
        parts.resize(3, "");
    }
    let header = segment(parts[0])?.unwrap_or_else(|| {
        findings.push("header not valid base64url JSON".into());
        Py::Dict(Dict::new())
    });
    let claims = segment(parts[1])?.unwrap_or_else(|| {
        findings.push("body not valid base64url JSON".into());
        Py::Dict(Dict::new())
    });
    let signature = b64url_decode(parts[2]).unwrap_or_else(|_| {
        findings.push("signature not valid base64url".into());
        Vec::new()
    });
    let header = header_fields(&header)?;
    let claims = known_first(&claims, &CLAIM_NAMES)?;
    let expired = match claims.get("exp") {
        Some(exp) => is_past(exp, now_seconds() as i64)?,
        None => false,
    };
    header_findings(&header, &mut findings);
    if expired {
        findings.push("token already expired — test whether server enforces exp".into());
    }
    if !claims.contains_key("exp") {
        findings.push("no exp claim — server MAY accept forever-valid tokens".into());
    }
    Ok(Token {
        header,
        claims,
        expired,
        findings,
        signature,
        raw,
    })
}

fn header_findings(header: &Dict, findings: &mut Vec<String>) {
    let text = |name: &str| header.get(name).map(Py::text).unwrap_or_default();
    let alg = text("alg").to_lowercase();
    let (kid, jku, x5u) = (text("kid"), text("jku"), text("x5u"));
    let checks = [
        (
            alg == "none",
            "alg=none — server MAY accept unsigned tokens (CVE class)",
        ),
        (
            alg == "hs256" && !jku.is_empty(),
            "alg=HS256 with jku header — key confusion candidate",
        ),
        (
            kid.contains("../") || kid.to_lowercase().contains("%2f"),
            "kid contains path traversal — file read / SQLi candidate",
        ),
        (
            !jku.is_empty(),
            "jku points at an attacker-influenced host — key confusion",
        ),
        (
            !x5u.is_empty(),
            "x5u points at an attacker-influenced host — key confusion",
        ),
    ];
    for (_, finding) in checks.into_iter().filter(|(found, _)| *found) {
        findings.push(finding.into());
    }
}

/// `None` for an algorithm that is not HS256, HS384 or HS512.
fn hmac_digest(alg: &str, key: &[u8], message: &[u8]) -> Option<Vec<u8>> {
    macro_rules! digest {
        ($hash:ty) => {{
            let mut mac = Hmac::<$hash>::new_from_slice(key).ok()?;
            mac.update(message);
            Some(mac.finalize().into_bytes().to_vec())
        }};
    }
    match alg {
        "HS256" => digest!(Sha256),
        "HS384" => digest!(Sha384),
        "HS512" => digest!(Sha512),
        _ => None,
    }
}

/// A key of a dict that Python builds from pairs; JSON output needs its text, and
/// sorting needs its type.
struct Entry {
    key: Py,
    value: Py,
}

/// Fails where Python `dict(value)` does.
pub(crate) fn python_dict(value: &Py) -> Result<(), Fail> {
    dict_entries(value).map(drop)
}

/// Python `dict(value)`.
fn dict_entries(value: &Py) -> Result<Vec<Entry>, Fail> {
    if let Py::Dict(map) = value {
        return Ok(map
            .iter()
            .map(|(key, value)| Entry {
                key: Py::Str(key.clone()),
                value: value.clone(),
            })
            .collect());
    }
    let mut entries: Vec<(String, Entry)> = Vec::new();
    for (index, element) in value.items()?.iter().enumerate() {
        let pair = element.items().map_err(|_| {
            type_error(&format!(
                "cannot convert dictionary update sequence element #{index} to a sequence"
            ))
        })?;
        let [key, value] = pair.as_slice() else {
            return Err(python_error(
                "ValueError",
                format!(
                    "dictionary update sequence element #{index} has length {}; 2 is required",
                    pair.len()
                ),
            ));
        };
        let hash_key = key.hash_key()?;
        if let Some((_, entry)) = entries.iter_mut().find(|(seen, _)| *seen == hash_key) {
            entry.value = value.clone();
        } else {
            let (key, value) = (key.clone(), value.clone());
            entries.push((hash_key, Entry { key, value }));
        }
    }
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

fn number(key: &Py) -> Option<f64> {
    match key {
        Py::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Py::Int(digits) => digits.parse().ok(),
        Py::Float(number) => Some(*number),
        _ => None,
    }
}

fn unsortable(left: &Py, right: &Py) -> Fail {
    type_error(&format!(
        "'<' not supported between instances of '{}' and '{}'",
        left.type_name(),
        right.type_name()
    ))
}

/// Python `json.dumps(entries, separators=(",", ":"), sort_keys=True)`.
fn sorted_json(mut entries: Vec<Entry>) -> Result<String, Fail> {
    let numeric = entries.iter().all(|entry| number(&entry.key).is_some());
    let textual = entries.iter().all(|entry| entry.key.as_str().is_some());
    if entries.len() > 1 && !numeric && !textual {
        return Err(unsortable(&entries[1].key, &entries[0].key));
    }
    if numeric {
        entries.sort_by(|left, right| {
            number(&left.key)
                .partial_cmp(&number(&right.key))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let fields: Vec<_> = entries
            .iter()
            .map(|entry| {
                let key = python_json::compact_sorted(&entry.key);
                format!("\"{key}\":{}", python_json::compact_sorted(&entry.value))
            })
            .collect();
        return Ok(format!("{{{}}}", fields.join(",")));
    }
    let name = |key: Py| match key {
        Py::Str(text) => text,
        other => python_json::compact_sorted(&other),
    };
    let map = entries
        .into_iter()
        .map(|entry| (name(entry.key), entry.value))
        .collect();
    Ok(python_json::compact_sorted(&Py::Dict(map)))
}

/// Builds a token with any claims and extra header fields, signed with `none` or
/// HS256/HS384/HS512. An empty `secret` counts as no secret, as in the Python tool.
pub(crate) fn forge_token(
    claims: &Py,
    alg: &str,
    secret: &str,
    header: &Py,
) -> Result<String, Fail> {
    let alg = alg.to_uppercase();
    let unsigned = alg == "NONE";
    if !unsigned && !matches!(alg.as_str(), "HS256" | "HS384" | "HS512") {
        return Err(python_error(
            "ValueError",
            format!("unsupported alg: {alg} — use none/HS256/HS384/HS512"),
        ));
    }
    let mut header = if header.truthy() {
        dict_entries(header)?
    } else {
        Vec::new()
    };
    header.retain(|entry| !entry.key.is("alg"));
    let written = if unsigned { "none" } else { &alg };
    header.push(Entry {
        key: "alg".into(),
        value: written.into(),
    });
    if !header.iter().any(|entry| entry.key.is("typ")) {
        header.push(Entry {
            key: "typ".into(),
            value: "JWT".into(),
        });
    }
    let claims = dict_entries(claims)?;
    let signed = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(sorted_json(header)?),
        URL_SAFE_NO_PAD.encode(sorted_json(claims)?)
    );
    if unsigned {
        return Ok(format!("{signed}."));
    }
    let signature = Some(secret)
        .filter(|secret| !secret.is_empty())
        .and_then(|secret| hmac_digest(&alg, secret.as_bytes(), signed.as_bytes()))
        .ok_or_else(|| python_error("ValueError", "secret required for HMAC alg"))?;
    Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// The first candidate that signs the token, if its algorithm is HS*.
pub(crate) fn crack_hs_secret<'a>(
    token: &Token,
    candidates: &[&'a str],
) -> Result<Option<&'a str>, Fail> {
    let alg = token
        .header
        .get("alg")
        .unwrap_or(&Py::None)
        .str_method("upper")?
        .to_uppercase();
    if hmac_digest(&alg, b"", b"").is_none() || candidates.is_empty() {
        return Ok(None);
    }
    let parts: Vec<&str> = token.raw.split('.').collect();
    let message = match parts.as_slice() {
        [header, body, _] => format!("{header}.{body}"),
        _ => format!("{}.", parts[0]),
    };
    let message = encode_ascii(&message)?;
    Ok(candidates.iter().copied().find(|secret| {
        hmac_digest(&alg, secret.as_bytes(), &message).as_deref()
            == Some(token.signature.as_slice())
    }))
}
