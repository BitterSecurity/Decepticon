//! Evidence chain hash primitives ported from `tools/evidence/_chain.py`.

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

fn write_canonical(value: &Value, output: &mut String) -> Result<(), serde_json::Error> {
    match value {
        Value::Object(map) => {
            output.push('{');
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort_unstable();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push_str(&serde_json::to_string(key)?);
                output.push(':');
                write_canonical(&map[key], output)?;
            }
            output.push('}');
        }
        Value::Array(values) => {
            output.push('[');
            for (index, item) in values.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_canonical(item, output)?;
            }
            output.push(']');
        }
        scalar => output.push_str(&serde_json::to_string(scalar)?),
    }
    Ok(())
}

pub fn canonical_json(value: &Value) -> Result<String, serde_json::Error> {
    let mut output = String::new();
    write_canonical(value, &mut output)?;
    Ok(output)
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut result, "{byte:02x}").expect("writing to String cannot fail");
    }
    result
}

pub fn record_hash(record: &Value, prev_hash: &str) -> Result<String, String> {
    let mut payload = record
        .as_object()
        .cloned()
        .ok_or_else(|| "evidence record must be a JSON object".to_owned())?;
    payload.insert("prev_hash".into(), Value::String(prev_hash.into()));
    let canonical = canonical_json(&Value::Object(payload)).map_err(|e| e.to_string())?;
    Ok(hex(&Sha256::digest(canonical.as_bytes())))
}

pub fn record_hmac(this_hash: &str, key: Option<&[u8]>) -> String {
    let Some(key) = key.filter(|key| !key.is_empty()) else {
        return String::new();
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(this_hash.as_bytes());
    hex(&mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_recorded_python_evidence_chain_cases() {
        let cases = [
            (
                json!({"path":"recordings/session.cast","sha256":"abc","size":42,"sealed_at":"2026-12-02T00:00:00+00:00"}),
                GENESIS_PREV_HASH,
                "787857b3c4e71018400c88117a6cdee8abde88f53ffbf15528a13ea3d9dd860d",
                "2f35d1ee8c15b6ea85d04fc5d2a00438aafd3d93474a9a2098c4cb0b8296f366",
            ),
            (
                json!({"path":"증거/로그.cast","sha256":"ff","size":0,"sealed_at":"2026-12-02T00:00:00+00:00","meta":{"z":1,"a":"한글"}}),
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "9f31d16dfa7ac0e6f0f04a82c80ae9af69e8d47f4573fad3dfb809c929ce0ceb",
                "8876a7bac2d4b2732eb42da582c7213114eb11aa0627ff6de5dd5bc6f55f3996",
            ),
        ];
        for (record, prev_hash, expected_hash, expected_hmac) in cases {
            let actual = record_hash(&record, prev_hash).expect("record hash");
            assert_eq!(actual, expected_hash);
            assert_eq!(record_hmac(&actual, Some(b"secret")), expected_hmac);
        }
        assert_eq!(record_hmac("hash", None), "");
        assert_eq!(record_hmac("hash", Some(b"")), "");
    }
}
