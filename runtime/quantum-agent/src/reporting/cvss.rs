//! Deterministic CVSS 3.1 base and environmental scoring from the OSS tool.

use std::collections::BTreeMap;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Value, json};

const BASE: [&str; 8] = ["AV", "AC", "PR", "UI", "S", "C", "I", "A"];
const TEMPORAL: [&str; 3] = ["E", "RL", "RC"];
const ENVIRONMENTAL: [&str; 11] = [
    "CR", "IR", "AR", "MAV", "MAC", "MPR", "MUI", "MS", "MC", "MI", "MA",
];

fn allowed(key: &str, value: &str) -> bool {
    let choices = match key {
        "AV" | "MAV" => "NALP",
        "AC" | "MAC" => "LH",
        "PR" | "MPR" => "NLH",
        "UI" | "MUI" => "NR",
        "S" | "MS" => "UC",
        "C" | "I" | "A" | "MC" | "MI" | "MA" => "HLN",
        "E" => "XHFPU",
        "RL" => "XUWTO",
        "RC" => "XCRU",
        "CR" | "IR" | "AR" => "XHML",
        _ => return false,
    };
    value.len() == 1 && (choices.contains(value) || (key.starts_with('M') && value == "X"))
}

fn parse_vector(vector: &str) -> Result<BTreeMap<String, String>, String> {
    if vector.trim().is_empty() {
        return Err("empty CVSS vector".into());
    }
    let mut parts = vector.trim().split('/');
    let prefix = parts.next().unwrap_or_default();
    if !matches!(
        prefix.to_ascii_uppercase().as_str(),
        "CVSS:3.0" | "CVSS:3.1"
    ) {
        return Err(format!(
            "vector must start with 'CVSS:3.0/' or 'CVSS:3.1/' (got '{prefix}')"
        ));
    }
    let mut metrics = BTreeMap::new();
    for part in parts {
        let Some((key, value)) = part.split_once(':') else {
            return Err(format!("malformed metric '{part}' (expected KEY:VALUE)"));
        };
        let (key, value) = (key.to_ascii_uppercase(), value.to_ascii_uppercase());
        if metrics.contains_key(&key) {
            return Err(format!("duplicate metric key '{key}'"));
        }
        if !BASE.contains(&key.as_str())
            && !TEMPORAL.contains(&key.as_str())
            && !ENVIRONMENTAL.contains(&key.as_str())
        {
            return Err(format!("unknown metric key '{key}'"));
        }
        if !allowed(&key, &value) {
            return Err(format!("illegal value '{value}' for metric '{key}'"));
        }
        metrics.insert(key, value);
    }
    let missing: Vec<_> = BASE
        .iter()
        .copied()
        .filter(|key| !metrics.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "missing mandatory base metric(s): {}",
            missing.join(", ")
        ));
    }
    Ok(metrics)
}

fn metric<'a>(metrics: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    metrics
        .get(key)
        .map(String::as_str)
        .expect("validated CVSS metric")
}

fn modified<'a>(metrics: &'a BTreeMap<String, String>, key: &str, base: &str) -> &'a str {
    match metrics.get(key).map(String::as_str) {
        None | Some("X") => metric(metrics, base),
        Some(value) => value,
    }
}

fn weight(key: &str, value: &str, scope_changed: bool) -> f64 {
    match (key, value) {
        ("AV", "N") => 0.85,
        ("AV", "A") => 0.62,
        ("AV", "L") => 0.55,
        ("AV", "P") => 0.2,
        ("AC", "L") => 0.77,
        ("AC", "H") => 0.44,
        ("PR", "N") => 0.85,
        ("PR", "L") if scope_changed => 0.68,
        ("PR", "L") => 0.62,
        ("PR", "H") if scope_changed => 0.5,
        ("PR", "H") => 0.27,
        ("UI", "N") => 0.85,
        ("UI", "R") => 0.62,
        ("CIA", "H") => 0.56,
        ("CIA", "L") => 0.22,
        ("CIA", "N") => 0.0,
        ("E", "X" | "H") | ("RL", "X" | "U") | ("RC", "X" | "C") => 1.0,
        ("E", "F") | ("RL", "W") => 0.97,
        ("E", "P") => 0.94,
        ("E", "U") => 0.91,
        ("RL", "T") | ("RC", "R") => 0.96,
        ("RL", "O") => 0.95,
        ("RC", "U") => 0.92,
        ("REQ", "X" | "M") => 1.0,
        ("REQ", "H") => 1.5,
        ("REQ", "L") => 0.5,
        _ => unreachable!("validated CVSS metric: {key}:{value}"),
    }
}

fn optional<'a>(metrics: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    metrics.get(key).map(String::as_str).unwrap_or("X")
}

fn impact_subscore(c: f64, i: f64, a: f64) -> f64 {
    1.0 - (1.0 - c) * (1.0 - i) * (1.0 - a)
}

fn roundup(value: f64) -> f64 {
    let scaled = (value * 100_000.0).round_ties_even() as i64;
    if scaled % 10_000 == 0 {
        scaled as f64 / 100_000.0
    } else {
        ((scaled as f64 / 10_000.0).floor() + 1.0) / 10.0
    }
}

fn base_score(metrics: &BTreeMap<String, String>) -> f64 {
    let changed = metric(metrics, "S") == "C";
    let exploitability = 8.22
        * weight("AV", metric(metrics, "AV"), changed)
        * weight("AC", metric(metrics, "AC"), changed)
        * weight("PR", metric(metrics, "PR"), changed)
        * weight("UI", metric(metrics, "UI"), changed);
    let iss = impact_subscore(
        weight("CIA", metric(metrics, "C"), changed),
        weight("CIA", metric(metrics, "I"), changed),
        weight("CIA", metric(metrics, "A"), changed),
    );
    let impact = if changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powi(15)
    } else {
        6.42 * iss
    };
    if impact <= 0.0 {
        return 0.0;
    }
    roundup(((if changed { 1.08 } else { 1.0 }) * (impact + exploitability)).min(10.0))
}

fn environmental_score(metrics: &BTreeMap<String, String>) -> f64 {
    let changed = modified(metrics, "MS", "S") == "C";
    let (c, i, a) = (
        modified(metrics, "MC", "C"),
        modified(metrics, "MI", "I"),
        modified(metrics, "MA", "A"),
    );
    let miss = (1.0
        - (1.0 - weight("CIA", c, changed) * weight("REQ", optional(metrics, "CR"), changed))
            * (1.0 - weight("CIA", i, changed) * weight("REQ", optional(metrics, "IR"), changed))
            * (1.0 - weight("CIA", a, changed) * weight("REQ", optional(metrics, "AR"), changed)))
    .min(0.915);
    let impact = if changed {
        7.52 * (miss - 0.029) - 3.25 * (miss * 0.9731 - 0.02).powi(13)
    } else {
        6.42 * miss
    };
    if impact <= 0.0 {
        return 0.0;
    }
    let exploitability = 8.22
        * weight("AV", modified(metrics, "MAV", "AV"), changed)
        * weight("AC", modified(metrics, "MAC", "AC"), changed)
        * weight("PR", modified(metrics, "MPR", "PR"), changed)
        * weight("UI", modified(metrics, "MUI", "UI"), changed);
    let raw = (if changed { 1.08 } else { 1.0 }) * (impact + exploitability);
    let temporal = weight("E", optional(metrics, "E"), changed)
        * weight("RL", optional(metrics, "RL"), changed)
        * weight("RC", optional(metrics, "RC"), changed);
    roundup(roundup(raw.min(10.0)) * temporal)
}

pub fn severity_band(score: f64) -> &'static str {
    if score >= 9.0 {
        "Critical"
    } else if score >= 7.0 {
        "High"
    } else if score >= 4.0 {
        "Medium"
    } else if score >= 0.1 {
        "Low"
    } else {
        "None"
    }
}

pub fn score_vector(vector: &str) -> Result<Value, String> {
    let metrics = parse_vector(vector)?;
    let base = base_score(&metrics);
    let has_environmental = TEMPORAL
        .iter()
        .chain(ENVIRONMENTAL.iter())
        .any(|key| metrics.contains_key(*key));
    let environmental = if has_environmental {
        environmental_score(&metrics)
    } else {
        base
    };
    let normalized = BASE
        .iter()
        .chain(TEMPORAL.iter())
        .chain(ENVIRONMENTAL.iter())
        .filter_map(|key| metrics.get(*key).map(|value| format!("{key}:{value}")))
        .collect::<Vec<_>>()
        .join("/");
    Ok(json!({
        "valid":true,
        "normalized_vector":format!("CVSS:3.1/{normalized}"),
        "base_score":base,
        "base_severity":severity_band(base),
        "environmental_score":environmental,
        "environmental_severity":severity_band(environmental),
        "has_environmental":has_environmental,
        "metrics":metrics
    }))
}

pub fn tool() -> ToolRef {
    tool_fn(
        "cvss_score",
        "Compute CVSS 3.1 base and environmental scores from a complete vector; never guess finding severity.",
        json!({"type":"object","properties":{"vector":{"type":"string","description":"Complete CVSS:3.0 or CVSS:3.1 vector"}},"required":["vector"]}),
        |args, _runtime| async move {
            let vector = args.get("vector").and_then(Value::as_str).unwrap_or("");
            Ok::<_, Fail>(match score_vector(vector) {
                Ok(value) => value,
                Err(error) => json!({"valid":false,"error":error}),
            })
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Case {
        vector: String,
        expected: Value,
    }

    #[test]
    fn python_recorded_vectors_match() {
        let cases: Vec<Case> = serde_json::from_str(include_str!("../../fixtures/cvss_cases.json"))
            .expect("Python CVSS cases");
        assert_eq!(cases.len(), 18);
        for case in cases {
            let actual = match score_vector(&case.vector) {
                Ok(value) => value,
                Err(error) => json!({"valid":false,"error":error}),
            };
            assert_eq!(actual, case.expected, "{}", case.vector);
        }
    }
}
