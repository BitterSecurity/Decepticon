//! Prepare a claimed run's first Quantum input from the approved interview.

use chrono::Utc;
use quantum_agent_harness::prelude::Input;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{ClaimedWorkRun, Result, WorkStore, WorkStoreError};
use crate::workspace::WORK_GRAPH_WORKSPACE;

impl WorkStore {
    pub async fn prepare_claimed_run_input(&self, claim: &ClaimedWorkRun) -> Result<Input> {
        let work = &claim.intent.work_id;
        if self
            .claimed_run_at(work, &claim.intent.id, &claim.generation, Utc::now())
            .await?
            != *claim
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let candidate = self
            .latest_roe_candidate(work)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let sequence = claim.intent.context_turn_sequence;
        if sequence <= 0
            || candidate.id != claim.intent.candidate_id
            || candidate.sha256 != claim.intent.roe_sha256
            || candidate.policy_sha256 != claim.intent.policy_sha256
            || candidate.context_turn_sequence != Some(sequence)
            || format!("{:x}", Sha256::digest(&candidate.document)) != candidate.sha256
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let turn = self
            .intake_timeline(work, sequence - 1, 1)
            .await?
            .and_then(|mut turns| turns.pop())
            .ok_or(WorkStoreError::NeedsAttention)?;
        if turn.sequence != sequence
            || turn.state != "completed"
            || turn.assistant_content.as_deref().is_none_or(str::is_empty)
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let mut messages = self
            .intake_context(&turn)
            .await?
            .into_iter()
            .map(|(role, content)| json!({"role": role, "content": content}))
            .collect::<Vec<_>>();
        messages.push(json!({
            "role": "user",
            "content": "Begin the approved engagement. Read /workspace/plan/roe.json before target-facing work and stay within that scope."
        }));
        if self
            .claimed_run_at(work, &claim.intent.id, &claim.generation, Utc::now())
            .await?
            != *claim
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(Input::Value(json!({
            "messages": messages,
            "workspace_path": WORK_GRAPH_WORKSPACE
        })))
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use quantum_agent_harness::prelude::Input;
    use serde_json::json;

    use super::*;
    use crate::work_store::ScopeDraft;

    #[tokio::test]
    async fn claimed_input_keeps_approved_chat_and_rejects_wrong_generation() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("first", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "Scope reviewed.")
            .await
            .unwrap();
        let start = Utc::now() - Duration::days(1);
        let end = Utc::now() + Duration::days(1);
        let draft = ScopeDraft {
            client: "Synthetic client".into(),
            authorization_reference: "Synthetic authority".into(),
            start_date: start.format("%Y-%m-%d").to_string(),
            end_date: end.format("%Y-%m-%d").to_string(),
            testing_window: "UTC".into(),
            engagement_type: "external".into(),
            in_scope: vec!["example.test".into()],
            out_of_scope: vec![],
            authorized_windows: vec![[start.to_rfc3339(), end.to_rfc3339()]],
            prohibited_actions: vec![],
            permitted_actions: vec![],
        };
        let candidate = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        store
            .approve_roe(&work.id, &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        let intent = store
            .request_run_intent(&work.id, "start", &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        let claim = store.claim_run_intent(&work.id, &intent.id).await.unwrap();
        let Input::Value(input) = store.prepare_claimed_run_input(&claim).await.unwrap() else {
            panic!("expected a value input");
        };
        assert_eq!(input["workspace_path"], "/workspace");
        assert_eq!(
            input["messages"][0],
            json!({"role":"user","content":"Assess example.test"})
        );
        assert_eq!(
            input["messages"][1],
            json!({"role":"assistant","content":"Scope reviewed."})
        );
        assert!(
            input["messages"][2]["content"]
                .as_str()
                .unwrap()
                .contains("/workspace/plan/roe.json")
        );
        let mut wrong = claim.clone();
        wrong.generation = "different-generation".into();
        assert!(matches!(
            store.prepare_claimed_run_input(&wrong).await,
            Err(WorkStoreError::NeedsAttention)
        ));
    }
}
