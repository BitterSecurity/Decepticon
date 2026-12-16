//! Transient snapshot of a desktop work's published approval.
//!
//! Path reconciliation may record a conflict. This does not grant execution
//! or permission to create a sandbox.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;

use super::{Result, WorkId, WorkState, WorkStore, WorkStoreError};
use crate::operator_api::roe_preflight::preflight_reviewed;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkAdmissionSnapshot {
    pub work_id: WorkId,
    pub canonical_workspace: PathBuf,
    pub candidate_id: String,
    pub roe_sha256: String,
    pub policy_sha256: String,
    pub context_turn_sequence: i64,
}

/// Time-limited observation, not a run or sandbox capability.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkWindowObservation {
    pub snapshot: WorkAdmissionSnapshot,
    pub valid_until: DateTime<Utc>,
}

/// Protected identity for a work-owned OpenShell workspace. This is an
/// observation, not an execution grant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSandboxIdentity {
    pub window: WorkWindowObservation,
    pub owner_nonce: String,
    pub openshell_workspace: String,
    pub sandbox_name: String,
}

fn strict_windows(
    value: Option<&Value>,
    required: bool,
) -> Result<Vec<(DateTime<Utc>, DateTime<Utc>)>> {
    let Some(value) = value else {
        return if required {
            Err(WorkStoreError::NeedsAttention)
        } else {
            Ok(Vec::new())
        };
    };
    let items = value.as_array().ok_or(WorkStoreError::NeedsAttention)?;
    if required && items.is_empty() {
        return Err(WorkStoreError::NeedsAttention);
    }
    items
        .iter()
        .map(|item| {
            let (start_value, end_value) =
                if let Some(pair) = item.as_array().filter(|pair| pair.len() == 2) {
                    (&pair[0], &pair[1])
                } else if let Some(object) = item.as_object() {
                    (
                        object.get("start").ok_or(WorkStoreError::NeedsAttention)?,
                        object.get("end").ok_or(WorkStoreError::NeedsAttention)?,
                    )
                } else {
                    return Err(WorkStoreError::NeedsAttention);
                };
            let parse = |value: &Value| -> Result<DateTime<Utc>> {
                let raw = value.as_str().ok_or(WorkStoreError::NeedsAttention)?;
                DateTime::parse_from_rfc3339(raw)
                    .map(|value| value.with_timezone(&Utc))
                    .map_err(|_| WorkStoreError::NeedsAttention)
            };
            let start = parse(start_value)?;
            let end = parse(end_value)?;
            if end <= start {
                return Err(WorkStoreError::NeedsAttention);
            }
            Ok((start, end))
        })
        .collect()
}

fn window_end(document: &[u8], now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let roe: Value =
        serde_json::from_slice(document).map_err(|_| WorkStoreError::NeedsAttention)?;
    let machine = roe
        .get("machine_enforcement")
        .and_then(Value::as_object)
        .ok_or(WorkStoreError::NeedsAttention)?;
    let authorized = strict_windows(machine.get("authorized_windows"), true)?;
    let blackouts = strict_windows(machine.get("blackout_windows"), false)?;
    if blackouts
        .iter()
        .any(|(start, end)| *start <= now && now < *end)
    {
        return Err(WorkStoreError::NeedsAttention);
    }
    let mut end = authorized
        .iter()
        .filter(|(start, end)| *start <= now && now < *end)
        .map(|(_, end)| *end)
        .min()
        .ok_or(WorkStoreError::NeedsAttention)?;
    for (start, _) in blackouts {
        if now < start && start < end {
            end = start;
        }
    }
    Ok(end)
}

impl WorkStore {
    pub async fn sandbox_identity_at(
        &self,
        id: &WorkId,
        now: DateTime<Utc>,
    ) -> Result<WorkSandboxIdentity> {
        let window = self.admission_window_at(id, now).await?;
        let owner_nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let parsed =
            uuid::Uuid::parse_str(&owner_nonce).map_err(|_| WorkStoreError::NeedsAttention)?;
        if parsed.to_string() != owner_nonce || self.admission_window_at(id, now).await? != window {
            return Err(WorkStoreError::NeedsAttention);
        }
        let suffix = id
            .as_str()
            .strip_prefix("work-")
            .ok_or(WorkStoreError::NeedsAttention)?;
        Ok(WorkSandboxIdentity {
            window,
            owner_nonce,
            openshell_workspace: format!("dcptw-{suffix}"),
            sandbox_name: format!("dcpt-{suffix}"),
        })
    }

    /// Check the exact approved RoE at an injected clock instant. The caller
    /// must repeat this check with a fresh clock immediately before each
    /// target-facing operation and compare that clock with `valid_until`.
    pub async fn admission_window_at(
        &self,
        id: &WorkId,
        now: DateTime<Utc>,
    ) -> Result<WorkWindowObservation> {
        let snapshot = self.admission_snapshot(id).await?;
        let document: Vec<u8> = sqlx::query_scalar(
            "SELECT document FROM roe_approvals WHERE work_id = ? AND candidate_id = ? AND publication_state = 'approved'",
        ).bind(id.as_str()).bind(&snapshot.candidate_id).fetch_optional(&self.pool).await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        if format!("{:x}", Sha256::digest(&document)) != snapshot.roe_sha256 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let valid_until = window_end(&document, now)?;
        if self.admission_snapshot(id).await? != snapshot {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(WorkWindowObservation {
            snapshot,
            valid_until,
        })
    }

    /// Check the protected receipt, owned paths, and exact published bytes.
    /// Path reconciliation may create a missing workspace parent or record a
    /// conflict, but this method never grants execution or creates a sandbox.
    /// A caller must recheck this snapshot after any asynchronous provisioning
    /// and still verify the live sandbox, time window and capability grants.
    pub async fn admission_snapshot(&self, id: &WorkId) -> Result<WorkAdmissionSnapshot> {
        let row = sqlx::query(
            "SELECT a.candidate_id, a.document, a.sha256, a.policy_sha256, a.publication_state, \
             c.document AS candidate_document, c.sha256 AS candidate_sha256, \
             c.policy_sha256 AS candidate_policy_sha256, c.context_turn_sequence, \
             w.state AS work_state \
             FROM roe_approvals a \
             JOIN roe_candidates c ON c.id = a.candidate_id AND c.work_id = a.work_id \
             JOIN works w ON w.id = a.work_id WHERE a.work_id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(WorkStoreError::NeedsAttention)?;
        let publication_state: String = row.try_get("publication_state")?;
        let work_state: String = row.try_get("work_state")?;
        if publication_state != "approved" || work_state != WorkState::Interviewing.as_str() {
            return Err(WorkStoreError::NeedsAttention);
        }
        let candidate_id: String = row.try_get("candidate_id")?;
        let document: Vec<u8> = row.try_get("document")?;
        let candidate_document: Vec<u8> = row.try_get("candidate_document")?;
        let roe_sha256: String = row.try_get("sha256")?;
        let candidate_sha256: String = row.try_get("candidate_sha256")?;
        let policy_sha256: String = row.try_get("policy_sha256")?;
        let candidate_policy_sha256: String = row.try_get("candidate_policy_sha256")?;
        let context_turn_sequence: Option<i64> = row.try_get("context_turn_sequence")?;
        if document != candidate_document
            || roe_sha256 != candidate_sha256
            || policy_sha256 != candidate_policy_sha256
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let latest_turn: Option<(i64, String)> = sqlx::query_as(
            "SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1",
        )
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        let Some(context_turn_sequence) = context_turn_sequence else {
            return Err(WorkStoreError::NeedsAttention);
        };
        if !matches!(latest_turn, Some((latest, state)) if latest == context_turn_sequence && state == "completed")
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let checked = preflight_reviewed(&document, id.as_str())
            .await
            .map_err(WorkStoreError::InvalidProposal)?;
        if checked.sha256 != roe_sha256 || checked.policy_sha256 != policy_sha256 {
            return Err(WorkStoreError::NeedsAttention);
        }
        // Revalidate both registered paths and their owner markers without
        // creating missing paths. A conflict is recorded as needs-attention.
        self.provision(id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let paths = self.paths_for(id);
        let canonical_workspace = paths.workspace.canonicalize()?;
        if canonical_workspace != paths.workspace {
            return Err(WorkStoreError::NeedsAttention);
        }
        self.verify_approved_roe(id, &document).await?;
        let final_row = sqlx::query(
            "SELECT a.candidate_id, a.document, a.sha256, a.policy_sha256, a.publication_state, \
             c.document AS candidate_document, c.sha256 AS candidate_sha256, \
             c.policy_sha256 AS candidate_policy_sha256, c.context_turn_sequence, \
             w.state AS work_state \
             FROM roe_approvals a \
             JOIN roe_candidates c ON c.id = a.candidate_id AND c.work_id = a.work_id \
             JOIN works w ON w.id = a.work_id WHERE a.work_id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(WorkStoreError::NeedsAttention)?;
        if final_row.try_get::<String, _>("publication_state")? != "approved"
            || final_row.try_get::<String, _>("work_state")? != WorkState::Interviewing.as_str()
            || final_row.try_get::<String, _>("candidate_id")? != candidate_id
            || final_row.try_get::<Vec<u8>, _>("document")? != document
            || final_row.try_get::<Vec<u8>, _>("candidate_document")? != document
            || final_row.try_get::<String, _>("sha256")? != roe_sha256
            || final_row.try_get::<String, _>("candidate_sha256")? != roe_sha256
            || final_row.try_get::<String, _>("policy_sha256")? != policy_sha256
            || final_row.try_get::<String, _>("candidate_policy_sha256")? != policy_sha256
            || final_row.try_get::<Option<i64>, _>("context_turn_sequence")?
                != Some(context_turn_sequence)
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let final_turn: Option<(i64, String)> = sqlx::query_as(
            "SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1",
        ).bind(id.as_str()).fetch_optional(&self.pool).await?;
        if !matches!(final_turn, Some((sequence, state)) if sequence == context_turn_sequence && state == "completed")
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(WorkAdmissionSnapshot {
            work_id: id.clone(),
            canonical_workspace,
            candidate_id,
            roe_sha256,
            policy_sha256,
            context_turn_sequence,
        })
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn strict_window_rejects_empty_bad_and_exact_end() {
        let now = DateTime::parse_from_rfc3339("2026-12-15T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let document = serde_json::json!({"machine_enforcement": {"authorized_windows": [["2026-12-15T09:00:00-08:00", "2026-12-15T17:00:00-08:00"]]}});
        let bytes = serde_json::to_vec(&document).unwrap();
        assert_eq!(
            window_end(&bytes, now).unwrap().to_rfc3339(),
            "2026-12-16T01:00:00+00:00"
        );
        assert!(window_end(br#"{"machine_enforcement":{}}"#, now).is_err());
        let end = DateTime::parse_from_rfc3339("2026-12-16T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(window_end(&bytes, end).is_err());
        for windows in [
            serde_json::json!([]),
            serde_json::json!(["bad"]),
            serde_json::json!([
                ["2026-12-15T09:00:00-08:00", "2026-12-15T17:00:00-08:00"],
                ["bad", "2026-12-15T17:00:00-08:00"]
            ]),
            serde_json::json!([["2026-12-15T17:00:00-08:00", "2026-12-15T09:00:00-08:00"]]),
        ] {
            let invalid =
                serde_json::json!({"machine_enforcement": {"authorized_windows": windows}});
            assert!(window_end(&serde_json::to_vec(&invalid).unwrap(), now).is_err());
        }
        let blackout = serde_json::json!({"machine_enforcement": {"authorized_windows": [["2026-12-15T09:00:00-08:00", "2026-12-15T17:00:00-08:00"]], "blackout_windows": [["2026-12-15T09:30:00-08:00", "2026-12-15T10:30:00-08:00"]]}});
        assert!(window_end(&serde_json::to_vec(&blackout).unwrap(), now).is_err());
        let objects = serde_json::json!({"machine_enforcement": {"authorized_windows": [{"start": "2026-12-15T09:00:00-08:00", "end": "2026-12-15T17:00:00-08:00"}], "blackout_windows": [{"start": "2026-12-15T11:00:00-08:00", "end": "2026-12-15T12:00:00-08:00"}]}});
        assert_eq!(
            window_end(&serde_json::to_vec(&objects).unwrap(), now)
                .unwrap()
                .to_rfc3339(),
            "2026-12-15T19:00:00+00:00"
        );
        let invalid_blackout = serde_json::json!({"machine_enforcement": {"authorized_windows": [["2026-12-15T09:00:00-08:00", "2026-12-15T17:00:00-08:00"]], "blackout_windows": [{"start": "bad", "end": "2026-12-15T12:00:00-08:00"}]}});
        assert!(window_end(&serde_json::to_vec(&invalid_blackout).unwrap(), now).is_err());
    }
}
