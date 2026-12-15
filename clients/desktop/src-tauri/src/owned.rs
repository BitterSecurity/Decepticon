use chrono::DateTime;
use data_encoding::HEXLOWER;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::quantum::Session;

const MAX_PAGE_BYTES: usize = 65_536;
type HmacSha256 = Hmac<Sha256>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnedSessionRow {
    thread_id: String,
    assistant_id: String,
    updated_at: String,
    status: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnedSessionPage {
    schema_version: u32,
    nonce: String,
    generation: String,
    engagement: String,
    workspace_path: String,
    offset: usize,
    rows: Vec<OwnedSessionRow>,
    next_offset: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedSessionPage {
    page: OwnedSessionPage,
    mac: String,
}

#[derive(Clone, Copy)]
pub(crate) struct ExpectedPage<'a> {
    pub nonce: &'a str,
    pub generation: &'a str,
    pub engagement: &'a str,
    pub workspace_path: &'a str,
    pub offset: usize,
}

pub(crate) fn verify_page(
    body: &[u8],
    page_key: &[u8; 32],
    expected: &ExpectedPage<'_>,
) -> Result<Vec<Session>, String> {
    if body.len() > MAX_PAGE_BYTES {
        return Err("The owned session page is too large.".into());
    }
    let signed: SignedSessionPage = serde_json::from_slice(body)
        .map_err(|_| "The owned session page is malformed.".to_string())?;
    let page = signed.page;
    if page.schema_version != 1
        || Uuid::parse_str(&page.nonce).is_err()
        || Uuid::parse_str(&page.generation).is_err()
        || page.nonce != expected.nonce
        || page.generation != expected.generation
        || page.engagement != expected.engagement
        || page.workspace_path != expected.workspace_path
        || page.offset != expected.offset
        || page.offset > 10_000
        || page.rows.len() > 20
        || page
            .next_offset
            .is_some_and(|next| next != page.offset + page.rows.len() || next > 10_020)
    {
        return Err("The owned session page does not match this request.".into());
    }
    let mac_bytes = HEXLOWER
        .decode(signed.mac.as_bytes())
        .map_err(|_| "The owned session page has an invalid MAC.".to_string())?;
    if mac_bytes.len() != 32 {
        return Err("The owned session page has an invalid MAC.".into());
    }
    let canonical = serde_json::to_vec(&page)
        .map_err(|_| "The owned session page could not be verified.".to_string())?;
    let mut mac = HmacSha256::new_from_slice(page_key)
        .map_err(|_| "The owned session page could not be verified.".to_string())?;
    mac.update(&canonical);
    let actual = mac.finalize().into_bytes();
    if !bool::from(actual.as_slice().ct_eq(mac_bytes.as_slice())) {
        return Err("The owned session page has an invalid MAC.".into());
    }
    let mut seen = std::collections::HashSet::new();
    page.rows
        .into_iter()
        .map(|row| {
            if Uuid::parse_str(&row.thread_id).is_err()
                || !seen.insert(row.thread_id.clone())
                || DateTime::parse_from_rfc3339(&row.updated_at).is_err()
                || !matches!(
                    row.assistant_id.as_str(),
                    "decepticon" | "soundwave" | "autohunt" | "autobot"
                )
                || !matches!(
                    row.status.as_str(),
                    "idle" | "busy" | "interrupted" | "error" | "unknown"
                )
            {
                return Err("The owned session page has an invalid row.".into());
            }
            Ok(Session {
                thread_id: row.thread_id,
                assistant_id: row.assistant_id,
                updated_at: row.updated_at,
                status: row.status,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_page() -> (Vec<u8>, [u8; 32], String, String) {
        let key = [7; 32];
        let nonce = Uuid::new_v4().to_string();
        let generation = Uuid::new_v4().to_string();
        let page = OwnedSessionPage {
            schema_version: 1,
            nonce: nonce.clone(),
            generation: generation.clone(),
            engagement: "review".into(),
            workspace_path: "/workspace".into(),
            offset: 0,
            rows: vec![OwnedSessionRow {
                thread_id: Uuid::new_v4().to_string(),
                assistant_id: "decepticon".into(),
                updated_at: "2026-12-15T00:00:00Z".into(),
                status: "idle".into(),
            }],
            next_offset: None,
        };
        let mut mac = HmacSha256::new_from_slice(&key).unwrap();
        mac.update(&serde_json::to_vec(&page).unwrap());
        let envelope = serde_json::json!({
            "page": page,
            "mac": HEXLOWER.encode(&mac.finalize().into_bytes())
        });
        (
            serde_json::to_vec(&envelope).unwrap(),
            key,
            nonce,
            generation,
        )
    }

    #[test]
    fn verifies_a_matching_page_and_rejects_replay_or_tampering() {
        let (body, key, nonce, generation) = signed_page();
        let expected = ExpectedPage {
            nonce: &nonce,
            generation: &generation,
            engagement: "review",
            workspace_path: "/workspace",
            offset: 0,
        };
        assert_eq!(verify_page(&body, &key, &expected).unwrap().len(), 1);
        assert!(verify_page(&body, &[8; 32], &expected).is_err());
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    nonce: &Uuid::new_v4().to_string(),
                    ..expected
                }
            )
            .is_err()
        );
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    generation: &Uuid::new_v4().to_string(),
                    ..expected
                }
            )
            .is_err()
        );
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    engagement: "other",
                    ..expected
                }
            )
            .is_err()
        );
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    workspace_path: "/workspace/review",
                    ..expected
                }
            )
            .is_err()
        );
        let mut changed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        changed["page"]["rows"][0]["status"] = "busy".into();
        assert!(verify_page(&serde_json::to_vec(&changed).unwrap(), &key, &expected).is_err());
        assert!(verify_page(&body[..body.len() - 1], &key, &expected).is_err());
        assert!(verify_page(&vec![b' '; MAX_PAGE_BYTES + 1], &key, &expected).is_err());
    }
}
