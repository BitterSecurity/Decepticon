//! `SKILL.md` YAML frontmatter parsing.
//!
//! Parity port of `decepticon.skill_audit.frontmatter`.

use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_yaml::{Mapping, Number, Value};

/// Raised when a `SKILL.md` has no frontmatter or malformed YAML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterParseError(pub String);

impl fmt::Display for FrontmatterParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FrontmatterParseError {}

/// Deserializes YAML values with PyYAML `safe_load` last-key-wins semantics
/// for duplicate mapping keys instead of failing on duplicate entries.
struct PermissiveYamlValue(Value);

impl<'de> Deserialize<'de> for PermissiveYamlValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct YamlVisitor;

        impl<'de> Visitor<'de> for YamlVisitor {
            type Value = PermissiveYamlValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any valid YAML value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::Number(Number::from(v))))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::Number(Number::from(v))))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::Number(Number::from(v))))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::String(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::String(v)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(PermissiveYamlValue(Value::Null))
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                PermissiveYamlValue::deserialize(deserializer)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut out = Vec::new();
                while let Some(elem) = seq.next_element::<PermissiveYamlValue>()? {
                    out.push(elem.0);
                }
                Ok(PermissiveYamlValue(Value::Sequence(out)))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = Mapping::new();
                while let Some((k, v)) =
                    map.next_entry::<PermissiveYamlValue, PermissiveYamlValue>()?
                {
                    out.insert(k.0, v.0);
                }
                Ok(PermissiveYamlValue(Value::Mapping(out)))
            }

            fn visit_enum<A>(self, data: A) -> Result<Self::Value, A::Error>
            where
                A: de::EnumAccess<'de>,
            {
                let (tag, variant) = data.variant::<String>()?;
                let inner: PermissiveYamlValue = de::VariantAccess::newtype_variant(variant)?;
                let _ = tag;
                Ok(inner)
            }
        }

        deserializer.deserialize_any(YamlVisitor)
    }
}

/// Split a `SKILL.md` into `(frontmatter_mapping, body)`.
///
/// The frontmatter mapping preserves nested structures such as `metadata`.
/// The body is the markdown after the closing `---` delimiter with no leading
/// newline.
pub fn parse_frontmatter(text: &str) -> Result<(Mapping, String), FrontmatterParseError> {
    let normalized = text.replace("\r\n", "\n");
    let Some(rest) = strip_opening_fence(&normalized) else {
        return Err(FrontmatterParseError(
            "no YAML frontmatter block found".to_owned(),
        ));
    };

    let Some((raw_yaml, raw_body)) = split_closing_fence(rest) else {
        return Err(FrontmatterParseError(
            "no YAML frontmatter block found".to_owned(),
        ));
    };

    let parsed: PermissiveYamlValue = serde_yaml::from_str(raw_yaml)
        .map_err(|err| FrontmatterParseError(format!("YAML parse failed: {err}")))?;

    match parsed.0 {
        Value::Null => Ok((Mapping::new(), raw_body.to_owned())),
        Value::Mapping(map) => Ok((map, raw_body.to_owned())),
        other => Err(FrontmatterParseError(format!(
            "frontmatter must be a YAML mapping, got {}",
            yaml_type_name(&other)
        ))),
    }
}

fn strip_opening_fence(text: &str) -> Option<&str> {
    let first_newline = text.find('\n')?;
    let first_line = &text[..first_newline];
    if first_line
        .strip_prefix("---")
        .is_some_and(|tail| tail.trim().is_empty())
    {
        Some(&text[first_newline + 1..])
    } else {
        None
    }
}

fn split_closing_fence(rest: &str) -> Option<(&str, &str)> {
    // Handle empty frontmatter immediately followed by a closing fence line.
    if let Some(after) = match_closing_fence_line(rest) {
        return Some(("", after));
    }

    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let next_offset = offset + line.len();
        let remaining = &rest[next_offset..];
        if let Some(body) = match_closing_fence_line(remaining) {
            let yaml_block = rest[..next_offset]
                .strip_suffix('\n')
                .unwrap_or(&rest[..next_offset]);
            return Some((yaml_block, body));
        }
        offset = next_offset;
    }
    None
}

fn match_closing_fence_line(slice: &str) -> Option<&str> {
    let (line, rest) = match slice.find('\n') {
        Some(idx) => (&slice[..idx], &slice[idx + 1..]),
        None => (slice, ""),
    };
    if line
        .strip_prefix("---")
        .is_some_and(|tail| tail.trim().is_empty())
    {
        Some(rest)
    } else {
        None
    }
}

fn yaml_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "str",
        Value::Sequence(_) => "list",
        Value::Mapping(_) => "dict",
        Value::Tagged(_) => "tagged",
    }
}
