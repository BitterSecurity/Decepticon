//! ADCS ESC1-ESC13 scanner ported from `decepticon.tools.ad.adcs` and the
//! `adcs_audit` tool. Parses `certipy find --json` output and scores every
//! template / CA against the ADCS abuse matrix.
//!
//! JSON is parsed with the Python-compatible parser shared from
//! `reporting::finding_epistemics`, so a malformed document yields the exact
//! `JSONDecodeError` message the Python tool embeds. All Python numeric and
//! truthiness coercions (`int(x, 0)`, `int(mapping)`, `(x or 0) > 0`) are
//! reproduced; a list field whose elements are not strings raises the same
//! `AttributeError` / `TypeError` Python would.

use std::path::Path;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use crate::python_tool::{
    error_json, object, pretty, python_error, python_tool, text_arg, type_name,
};
use crate::reporting::finding_epistemics::parse_python_json;

const LOW_PRIV_NAMES: [&str; 6] = [
    "domain users",
    "authenticated users",
    "everyone",
    "domain computers",
    "users",
    "pre-windows 2000 compatible access",
];

fn finding(template: &str, esc: &str, severity: &str, detail: &str) -> Value {
    json!({"template": template, "esc": esc, "severity": severity, "detail": detail})
}

/// Python `[x.lower() for x in (value or [])]`, iterating exactly as Python
/// does: a string by characters, a mapping by keys; a non-string element of a
/// list raises `AttributeError`, a non-iterable raises `TypeError`.
fn lower_list(value: Option<&Value>) -> Result<Vec<String>, Fail> {
    let Some(value) = value.filter(|value| crate::reporting::kg::python_truthy(value)) else {
        return Ok(Vec::new());
    };
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.to_lowercase()),
                other => Err(python_error(
                    "AttributeError",
                    format!("'{}' object has no attribute 'lower'", type_name(other)),
                )),
            })
            .collect(),
        Value::String(text) => Ok(text
            .chars()
            .map(|ch| ch.to_lowercase().to_string())
            .collect()),
        Value::Object(map) => Ok(map.keys().map(|key| key.to_lowercase()).collect()),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

fn has_low_priv(value: Option<&Value>) -> Result<bool, Fail> {
    Ok(lower_list(value)?
        .iter()
        .any(|right| LOW_PRIV_NAMES.contains(&right.as_str())))
}

fn has_auth_eku(template: &Map<String, Value>) -> Result<bool, Fail> {
    Ok(lower_list(template.get("Extended Key Usage"))?
        .iter()
        .any(|eku| {
            eku.contains("client authentication")
                || eku.contains("smart card logon")
                || eku.contains("pkinit client authentication")
                || eku.contains("any purpose")
        }))
}

/// Python `(value or 0) > 0` for `Authorized Signatures Required`.
fn gt_zero(value: Option<&Value>) -> Result<bool, Fail> {
    match value.filter(|value| crate::reporting::kg::python_truthy(value)) {
        None => Ok(false),
        Some(Value::Bool(true)) => Ok(true),
        Some(Value::Number(number)) => Ok(number.as_f64().is_some_and(|number| number > 0.0)),
        Some(other) => Err(python_error(
            "TypeError",
            format!(
                "'>' not supported between instances of '{}' and 'int'",
                type_name(other)
            ),
        )),
    }
}

/// Python `int(value, 0)` applied to `msPKI-Enrollment-Flag` when it is a
/// string. Numbers pass through; anything else keeps Python's type behaviour.
fn enrollment_flags(value: Option<&Value>) -> Result<i64, Fail> {
    match value {
        None => Ok(0),
        Some(Value::Number(number)) => number.as_i64().ok_or_else(|| {
            python_error(
                "TypeError",
                "unsupported operand type(s) for &: 'float' and 'int'",
            )
        }),
        Some(Value::Bool(flag)) => Ok(i64::from(*flag)),
        Some(Value::String(text)) => int_base0(text),
        Some(other) => Err(python_error(
            "TypeError",
            format!(
                "unsupported operand type(s) for &: '{}' and 'int'",
                type_name(other)
            ),
        )),
    }
}

/// Python `int(text, 0)` for the realistic certipy forms: optional sign and an
/// optional `0x`/`0o`/`0b` radix prefix, else base-10 without a leading zero.
fn int_base0(text: &str) -> Result<i64, Fail> {
    let value_error = || {
        python_error(
            "ValueError",
            format!("invalid literal for int() with base 0: '{text}'"),
        )
    };
    let trimmed = text.trim();
    let (negative, body) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let body = body.replace('_', "");
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16)
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        i64::from_str_radix(oct, 8)
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        i64::from_str_radix(bin, 2)
    } else if body == "0"
        || (!body.starts_with('0') && body.bytes().all(|byte| byte.is_ascii_digit()))
    {
        body.parse::<i64>()
    } else {
        return Err(value_error());
    };
    parsed
        .map(|magnitude| if negative { -magnitude } else { magnitude })
        .map_err(|_| value_error())
}

/// Python `int(mapping)` for `CertificateMappingMethods`, wrapped by the
/// `except (TypeError, ValueError): m = 0` guard.
fn mapping_int(mapping: Option<&Value>) -> i64 {
    match mapping {
        None | Some(Value::Null) => 0,
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => int_base10(text).unwrap_or(0),
        Some(_) => 0,
    }
}

fn int_base10(text: &str) -> Option<i64> {
    let trimmed = text.trim().replace('_', "");
    let (negative, body) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest.to_owned()),
        None => (
            false,
            trimmed.strip_prefix('+').unwrap_or(&trimmed).to_owned(),
        ),
    };
    if body.is_empty() || !body.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    body.parse::<i64>()
        .ok()
        .map(|magnitude| if negative { -magnitude } else { magnitude })
}

fn present_or(map: &Map<String, Value>, primary: &str, secondary: &str) -> Value {
    match map.get(primary) {
        Some(value) => value.clone(),
        None => map.get(secondary).cloned().unwrap_or_else(|| json!([])),
    }
}

fn present_opt<'a>(
    map: &'a Map<String, Value>,
    primary: &str,
    secondary: &str,
) -> Option<&'a Value> {
    match map.get(primary) {
        Some(value) => Some(value),
        None => map.get(secondary),
    }
}

fn template_core(name: &str, template: &Map<String, Value>) -> Result<Vec<Value>, Fail> {
    let cert_name_flag = lower_list(template.get("Certificate Name Flag"))?;
    let ekus = lower_list(template.get("Extended Key Usage"))?;
    let flags = lower_list(template.get("Enrollment Flag"))?;
    let enroll = template.get("Enrollment Rights");
    let supplies_subject = cert_name_flag
        .iter()
        .any(|flag| flag.contains("supplies_subject") || flag.contains("supplies subject"));
    let auth_eku = has_auth_eku(template)?;
    let any_purpose = ekus
        .iter()
        .any(|eku| eku.contains("any purpose") || eku.contains("smart card"));
    let manager_approval = flags.iter().any(|flag| flag.contains("manager approval"));
    let mut out = Vec::new();
    if supplies_subject
        && auth_eku
        && has_low_priv(enroll)?
        && !manager_approval
        && !gt_zero(template.get("Authorized Signatures Required"))?
    {
        out.push(finding(name, "ESC1", "critical", "Template lets low-priv users supply the subject AND has client-auth EKU. Impersonate any domain account by enrolling with altSubjectName=Administrator."));
    }
    if any_purpose && has_low_priv(enroll)? {
        out.push(finding(name, "ESC2", "high", "Any Purpose EKU enabled for low-priv enrollees. Certificate is usable for code signing, smart card logon, and client auth."));
    }
    let flag_bits = enrollment_flags(template.get("msPKI-Enrollment-Flag"))?;
    if ekus
        .iter()
        .any(|eku| eku.contains("certificate request agent"))
        && has_low_priv(enroll)?
    {
        out.push(finding(name, "ESC3", "high", "Certificate Request Agent EKU with low-priv enrollment — enrollment agent abuse candidate."));
    }
    if has_low_priv(template.get("Write Dacl Principals"))?
        || has_low_priv(template.get("Write Owner Principals"))?
        || has_low_priv(template.get("Write Property Principals"))?
    {
        out.push(finding(name, "ESC4", "high", "Template ACL grants Write* to a low-priv group. Attacker can rewrite the template to ESC1/ESC2 and then enroll."));
    }
    if (crate::reporting::kg::python_truthy(
        template
            .get("no_security_extension")
            .unwrap_or(&Value::Null),
    ) || (flag_bits & 0x80000) != 0)
        && has_auth_eku(template)?
    {
        out.push(finding(name, "ESC9", "high", "CT_FLAG_NO_SECURITY_EXTENSION set with authentication EKU — certificate mapping may allow UPN/DNS impersonation when StrongCertificateBindingEnforcement < 2"));
    }
    out.extend(template_esc13(name, template)?);
    Ok(out)
}

fn template_esc13(name: &str, template: &Map<String, Value>) -> Result<Vec<Value>, Fail> {
    let mut policies = present_or(template, "issuance_policies", "msPKI-Certificate-Policy");
    if let Value::String(text) = &policies {
        policies = json!([text]);
    }
    let enroll = present_opt(template, "enrollment_rights", "Enrollment Rights");
    if !crate::reporting::kg::python_truthy(&policies) || !has_low_priv(enroll)? {
        return Ok(Vec::new());
    }
    let oid = present_opt(template, "oid_group_link", "msDS-OIDToGroupLink");
    if let Some(oid) = oid.filter(|oid| crate::reporting::kg::python_truthy(oid)) {
        let group = crate::reporting::kg::python_str(oid);
        return Ok(vec![finding(
            name,
            "ESC13",
            "high",
            &format!(
                "Issuance policy OID linked to group '{group}' — enrolling in this template grants group membership via OID link"
            ),
        )]);
    }
    Ok(Vec::new())
}

fn endpoint_items(value: &Value) -> Result<Vec<Value>, Fail> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::String(text) => Ok(text.chars().map(|ch| json!(ch.to_string())).collect()),
        Value::Object(map) => Ok(map.keys().map(|key| json!(key)).collect()),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

fn ca_http_endpoint(ca: &Map<String, Value>) -> Result<bool, Fail> {
    let endpoints = match ca
        .get("Web Enrollment")
        .filter(|v| crate::reporting::kg::python_truthy(v))
    {
        Some(value) => value.clone(),
        None => ca
            .get("Enrollment Endpoints")
            .filter(|v| crate::reporting::kg::python_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!([])),
    };
    for endpoint in endpoint_items(&endpoints)? {
        let text = if crate::reporting::kg::python_truthy(&endpoint) {
            match endpoint {
                Value::String(text) => text,
                other => {
                    return Err(python_error(
                        "AttributeError",
                        format!("'{}' object has no attribute 'lower'", type_name(&other)),
                    ));
                }
            }
        } else {
            String::new()
        };
        if text.to_lowercase().contains("http://") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ca_core(name: &str, ca: &Map<String, Value>) -> Result<Vec<Value>, Fail> {
    let mut out = Vec::new();
    let san_enabled = lower_list(ca.get("User Specified SAN"))?
        .iter()
        .any(|flag| flag.contains("enabled"));
    if san_enabled || ca.get("EDITF_ATTRIBUTESUBJECTALTNAME2") == Some(&Value::Bool(true)) {
        out.push(finding(name, "ESC6", "critical", "CA has EDITF_ATTRIBUTESUBJECTALTNAME2 enabled — any user can request a certificate with a SAN of another principal (domain-wide impersonation)."));
    }
    if ca_http_endpoint(ca)? {
        out.push(finding(name, "ESC8", "high", "Web Enrollment reachable over HTTP — NTLM relay candidate. Pair with PetitPotam / PrinterBug for account takeover."));
    }
    let manage_ca = has_low_priv(ca.get("ManageCA Principals"))?;
    let manage_certs = has_low_priv(ca.get("ManageCertificates Principals"))?;
    if manage_ca {
        out.push(finding(name, "ESC7", "high", "Vulnerable CA ACL — low-priv principal has ManageCA rights. Attacker can flip EDITF_ATTRIBUTESUBJECTALTNAME2 or add new officers."));
    }
    if manage_certs {
        out.push(finding(name, "ESC7", "high", "Vulnerable CA ACL — low-priv principal has ManageCertificates rights. Attacker can approve pending certificate requests."));
    }
    if has_low_priv(ca.get("Access Rights"))? && !manage_ca && !manage_certs {
        out.push(finding(
            name,
            "ESC7",
            "high",
            "Vulnerable CA ACL — low-priv principal has CA access rights.",
        ));
    }
    if (mapping_int(present_opt(
        ca,
        "certificate_mapping_methods",
        "CertificateMappingMethods",
    )) & 0x4)
        != 0
    {
        out.push(finding(name, "ESC10", "high", "CertificateMappingMethods includes UPN mapping (0x4) — allows certificate-based impersonation via UPN mismatch"));
    }
    if let Some(value) = present_opt(
        ca,
        "enforce_encryption_icpr",
        "IF_ENFORCEENCRYPTICERTREQUEST",
    ) && !value.is_null()
        && !crate::reporting::kg::python_truthy(value)
    {
        out.push(finding(
            name,
            "ESC11",
            "high",
            "IF_ENFORCEENCRYPTICERTREQUEST disabled — NTLM relay to ICPR endpoint possible",
        ));
    }
    Ok(out)
}

/// Python `template or {}` / `ca or {}`: a falsy member value becomes `{}`;
/// a truthy non-object raises `AttributeError` when `.get` is called.
fn sub_object(value: &Value) -> Result<Map<String, Value>, Fail> {
    if !crate::reporting::kg::python_truthy(value) {
        return Ok(Map::new());
    }
    Ok(object(value)?.clone())
}

fn analyze(certipy: &Map<String, Value>) -> Result<Vec<Value>, Fail> {
    let mut findings = Vec::new();
    let templates = member_map(certipy.get("Certificate Templates"))?;
    for (name, template) in &templates {
        findings.extend(template_core(name, &sub_object(template)?)?);
    }
    let cas = member_map(certipy.get("Certificate Authorities"))?;
    for (name, ca) in &cas {
        findings.extend(ca_core(name, &sub_object(ca)?)?);
    }
    Ok(findings)
}

/// Python `certipy_output.get(key) or {}` then `.items()`.
fn member_map(value: Option<&Value>) -> Result<Map<String, Value>, Fail> {
    match value.filter(|value| crate::reporting::kg::python_truthy(value)) {
        None => Ok(Map::new()),
        Some(value) => Ok(object(value)?.clone()),
    }
}

fn call(_name: &str, _workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let certipy_json = text_arg(args, "certipy_json", "");
    let data = match parse_python_json(certipy_json) {
        Ok(data) => data,
        Err(message) => {
            return Ok(error_json(format!(
                "certipy output must be JSON: {message}"
            )));
        }
    };
    let findings = analyze(object(&data)?)?;
    Ok(pretty(&Value::Array(findings)))
}

pub fn tools() -> Vec<ToolRef> {
    vec![python_tool(
        "adcs_audit",
        "Deprecated. Prefer ``bhce_cypher`` over BHCE-ingested ADCS data.\n\nCertipy JSON parsing remains available for runs where BHCE wasn't\nused, but BHCE's PostProcessedRelationships covers ESC1-13 +\nGoldenCert + TrustedForNTAuth more comprehensively than this\noffline analyser.",
        &[("certipy_json", None)],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn adcs_tools_match_recorded_python_calls() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/ad_adcs.json"),
            &tools(),
            call,
        );
    }

    #[tokio::test]
    async fn graph_call_audits_in_a_real_graph() {
        let template = r#"{"Certificate Templates":{"VulnTmpl":{"Certificate Name Flag":["ENROLLEE_SUPPLIES_SUBJECT"],"Extended Key Usage":["Client Authentication"],"Enrollment Rights":["Domain Users"]}}}"#;
        let reply = parity::invoke_in_graph(
            tools(),
            "adcs_audit",
            json!({"certipy_json": template}),
            None,
        )
        .await;
        assert!(reply.contains("\"ESC1\""), "{reply}");
    }
}
