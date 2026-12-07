use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::model::{Artifact, ArtifactDraft, ArtifactError, ArtifactLink, ArtifactRegistry};

pub fn sha256_hex(content: &[u8]) -> String {
    format!("{:x}", Sha256::digest(content))
}

pub fn canonical_content(draft: &ArtifactDraft) -> Result<Vec<u8>, ArtifactError> {
    draft.validate()?;
    let value = serde_json::to_value(draft).map_err(|error| ArtifactError(error.to_string()))?;
    let mut content = String::new();
    canonical_json(&value, &mut content);
    Ok(content.into_bytes())
}

fn canonical_json(value: &Value, output: &mut String) {
    match value {
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                canonical_json(item, output);
            }
            output.push(']');
        }
        Value::Object(items) => {
            output.push('{');
            let mut keys: Vec<_> = items.keys().collect();
            keys.sort();
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push_str(&serde_json::to_string(key).expect("JSON object keys serialize"));
                output.push(':');
                canonical_json(&items[*key], output);
            }
            output.push('}');
        }
        Value::Number(number) => output.push_str(&python_number(number)),
        _ => output.push_str(&serde_json::to_string(value).expect("JSON values serialize")),
    }
}

fn python_number(number: &serde_json::Number) -> String {
    if !number.is_f64() {
        return number.to_string();
    }
    let source =
        serde_json::to_string(&number.as_f64().expect("finite JSON floating-point number"))
            .expect("finite JSON floating-point number serializes");
    let (negative, unsigned) = source
        .strip_prefix('-')
        .map_or((false, source.as_str()), |rest| (true, rest));
    let (mantissa, power) = unsigned
        .split_once('e')
        .or_else(|| unsigned.split_once('E'))
        .map_or((unsigned, 0), |(part, exponent)| {
            (part, exponent.parse::<i32>().expect("valid JSON exponent"))
        });
    let before_dot = mantissa.find('.').unwrap_or(mantissa.len());
    let digits: String = mantissa
        .chars()
        .filter(|character| *character != '.')
        .collect();
    let first_digit = digits.find(|character: char| character != '0');
    let prefix = if negative { "-" } else { "" };
    let Some(first_digit) = first_digit else {
        return format!("{prefix}0.0");
    };
    let exponent = power + before_dot as i32 - first_digit as i32 - 1;
    let significant = digits[first_digit..].trim_end_matches('0');
    let significant = if significant.is_empty() {
        "0"
    } else {
        significant
    };
    if (-4..16).contains(&exponent) {
        let decimal_position = exponent + 1;
        let body = if decimal_position <= 0 {
            format!(
                "0.{}{}",
                "0".repeat((-decimal_position) as usize),
                significant
            )
        } else if decimal_position as usize >= significant.len() {
            format!(
                "{}{}.0",
                significant,
                "0".repeat(decimal_position as usize - significant.len())
            )
        } else {
            let (integer, fraction) = significant.split_at(decimal_position as usize);
            format!("{integer}.{fraction}")
        };
        format!("{prefix}{body}")
    } else {
        let (first, rest) = significant.split_at(1);
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        format!("{prefix}{first}{fraction}e{exponent:+03}")
    }
}

fn python_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_json).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(items) => format!(
            "{{{}}}",
            items
                .iter()
                .map(|(key, value)| format!("{}: {}", json!(key), python_json(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Number(number) => python_number(number),
        _ => serde_json::to_string(value).expect("JSON values serialize"),
    }
}

fn ascii_key(key: &str) -> String {
    let encoded = serde_json::to_string(key).expect("strings serialize");
    let mut ascii = String::new();
    for character in encoded.chars() {
        if character.is_ascii() {
            ascii.push(character);
        } else {
            let code = character as u32;
            if code <= 0xffff {
                ascii.push_str(&format!("\\u{code:04x}"));
            } else {
                let point = code - 0x10000;
                let high = 0xd800 + (point >> 10);
                let low = 0xdc00 + (point & 0x3ff);
                ascii.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
            }
        }
    }
    ascii
}

fn link_json(link: &ArtifactLink) -> String {
    let relation = serde_json::to_string(&link.relation).expect("relation serializes");
    let id = serde_json::to_string(&link.document_uuid).expect("UUID serializes");
    let revision = python_json(&json!(link.revision));
    let hash = python_json(&json!(link.content_hash));
    format!(
        "{{\"relation\": {relation}, \"document_uuid\": {id}, \"revision\": {revision}, \"content_hash\": {hash}}}"
    )
}

pub fn render_artifact(
    artifact: &Artifact,
    revision: u64,
    content_hash: &str,
) -> Result<String, ArtifactError> {
    artifact.draft.validate()?;
    let mut metadata = artifact.draft.metadata.clone();
    let fixed = [
        ("schema_version", json!(2)),
        ("document_type", json!(artifact.draft.kind)),
        ("document_uuid", json!(artifact.document_uuid)),
        ("id", json!(artifact.label)),
        ("revision", json!(revision)),
        ("content_hash", json!(content_hash)),
        ("title", json!(artifact.draft.title)),
        ("slug", json!(artifact.draft.slug)),
        ("links", json!(artifact.draft.links)),
    ];
    for (key, value) in fixed {
        metadata.insert(key.into(), value);
    }
    if let Some(severity) = artifact.draft.severity {
        metadata.insert("severity".into(), json!(severity));
    }
    let frontmatter = metadata
        .iter()
        .map(|(key, value)| {
            let value = if key == "links" {
                format!(
                    "[{}]",
                    artifact
                        .draft
                        .links
                        .iter()
                        .map(link_json)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                python_json(value)
            };
            format!("{}: {value}", ascii_key(key))
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!(
        "---\n{frontmatter}\n---\n\n{}\n",
        artifact.draft.body.trim_end()
    ))
}

pub fn render_info_log(registry: &ArtifactRegistry) -> String {
    let mut entries: Vec<&Artifact> = registry
        .artifacts
        .values()
        .filter(|artifact| {
            artifact.draft.kind == super::model::ArtifactKind::InfoEntry
                && !artifact.revisions.is_empty()
        })
        .collect();
    entries.sort_by_key(|artifact| artifact.number);
    let revision: u64 = entries.iter().map(|artifact| artifact.revision()).sum();
    let sections = entries
        .iter()
        .map(|artifact| {
            let revision = artifact.revisions.last().expect("filtered revision");
            format!(
                "## {} — {}\n\n{}",
                artifact.label, revision.draft.title, revision.markdown
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "---\nschema_version: 2\ndocument_type: information_log\ndocument_uuid: {}\nrevision: {revision}\n---\n\n{sections}",
        registry.information_log_uuid
    )
}
