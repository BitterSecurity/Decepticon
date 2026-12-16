//! Transient snapshot of a desktop work's published approval.
//!
//! Path reconciliation may record a conflict. This does not grant execution
//! or permission to create a sandbox.

use std::path::PathBuf;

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

impl WorkStore {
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
