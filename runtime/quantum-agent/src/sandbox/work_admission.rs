//! Run-owned live proof for a future native OpenShell transport.

use std::sync::Arc;

use chrono::{Duration, Utc};

use super::transport::{AdmissionReader, OpenShellAdmission};
use super::work::{WorkSandboxObservation, WorkSandboxResolver};
use crate::work_store::{ClaimedWorkRun, WorkId, WorkStore};

const OBSERVATION_TTL_SECONDS: i64 = 300;

fn same_proof(expected: &WorkSandboxObservation, current: &WorkSandboxObservation) -> bool {
    expected == current
}

fn expiry(observed: &WorkSandboxObservation) -> Result<f64, String> {
    let now = Utc::now();
    let until = std::cmp::min(
        now + Duration::seconds(OBSERVATION_TTL_SECONDS),
        observed.identity.window.valid_until,
    );
    if until <= now {
        return Err("Work execution window ended".into());
    }
    Ok(until.timestamp_millis() as f64 / 1000.0)
}

pub struct WorkAdmissionSource {
    store: WorkStore,
    resolver: Arc<WorkSandboxResolver>,
    claim: ClaimedWorkRun,
    original: WorkSandboxObservation,
    receipt: tokio::sync::Mutex<OpenShellAdmission>,
}

impl WorkAdmissionSource {
    /// The caller must have claimed the run in the trusted work host.
    pub async fn attach(
        store: WorkStore,
        resolver: Arc<WorkSandboxResolver>,
        claim: ClaimedWorkRun,
    ) -> Result<Arc<Self>, String> {
        let proof = Self::observe(&store, &resolver, &claim).await?;
        let receipt = Self::receipt(&claim, &proof)?;
        Ok(Arc::new(Self {
            store,
            resolver,
            claim,
            original: proof,
            receipt: tokio::sync::Mutex::new(receipt),
        }))
    }

    pub fn work_id(&self) -> &WorkId {
        &self.claim.intent.work_id
    }

    pub(crate) fn original_observation(&self) -> &WorkSandboxObservation {
        &self.original
    }

    pub async fn initial_receipt(&self) -> OpenShellAdmission {
        self.receipt.lock().await.clone()
    }

    fn receipt(
        claim: &ClaimedWorkRun,
        proof: &WorkSandboxObservation,
    ) -> Result<OpenShellAdmission, String> {
        Ok(OpenShellAdmission {
            binding_id: format!("work-run-{}-{}", claim.intent.id, claim.generation),
            sandbox_id: proof.runtime.sandbox_id.clone(),
            workspace: proof.identity.openshell_workspace.clone(),
            runtime_generation: proof.runtime.runtime_generation.clone(),
            approval_hash: proof.identity.window.snapshot.roe_sha256.clone(),
            effective_policy_hash: proof.identity.window.snapshot.policy_sha256.clone(),
            expires_at: expiry(proof)?,
            ready: true,
        })
    }

    async fn observe(
        store: &WorkStore,
        resolver: &WorkSandboxResolver,
        claim: &ClaimedWorkRun,
    ) -> Result<WorkSandboxObservation, String> {
        let id = &claim.intent.work_id;
        let current = store
            .claimed_run_at(id, &claim.intent.id, &claim.generation, Utc::now())
            .await
            .map_err(|_| "Work run claim changed or expired".to_string())?;
        if &current != claim {
            return Err("Work run claim changed".into());
        }
        let proof = resolver.observe_existing(store, id).await?;
        let current = store
            .claimed_run_at(id, &claim.intent.id, &claim.generation, Utc::now())
            .await
            .map_err(|_| "Work run claim changed or expired".to_string())?;
        if &current != claim || Utc::now() >= proof.identity.window.valid_until {
            return Err("Work run claim or time window changed".into());
        }
        Ok(proof)
    }

    async fn current(&self) -> Result<OpenShellAdmission, String> {
        let proof = Self::observe(&self.store, &self.resolver, &self.claim).await?;
        if !same_proof(&self.original, &proof) {
            return Err("Work sandbox execution identity changed".into());
        }
        // The transport owns TTL expiration and calls the renewal reader.
        Ok(self.receipt.lock().await.clone())
    }

    async fn renew(&self) -> Result<OpenShellAdmission, String> {
        let proof = Self::observe(&self.store, &self.resolver, &self.claim).await?;
        if !same_proof(&self.original, &proof) {
            return Err("Work sandbox execution identity changed".into());
        }
        let next = Self::receipt(&self.claim, &proof)?;
        let mut held = self.receipt.lock().await;
        if next.expires_at <= held.expires_at {
            return Err("Work admission cannot be renewed".into());
        }
        *held = next.clone();
        Ok(next)
    }

    pub fn current_reader(self: &Arc<Self>) -> AdmissionReader {
        let source = self.clone();
        Arc::new(move || {
            let source = source.clone();
            Box::pin(async move { source.current().await })
        })
    }

    pub fn renew_reader(self: &Arc<Self>) -> AdmissionReader {
        let source = self.clone();
        Arc::new(move || {
            let source = source.clone();
            Box::pin(async move { source.renew().await })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{expiry, same_proof};
    use crate::sandbox::admission::VerifiedRuntime;
    use crate::sandbox::work::WorkSandboxObservation;
    use crate::work_store::{
        WorkAdmissionSnapshot, WorkId, WorkSandboxIdentity, WorkWindowObservation,
    };
    use chrono::{Duration, Utc};
    use std::{path::PathBuf, str::FromStr};

    fn proof(window: Duration) -> WorkSandboxObservation {
        let id = WorkId::from_str("work-123e4567-e89b-42d3-a456-426614174000").unwrap();
        WorkSandboxObservation {
            identity: WorkSandboxIdentity {
                window: WorkWindowObservation {
                    snapshot: WorkAdmissionSnapshot {
                        work_id: id,
                        canonical_workspace: PathBuf::from("/owned/work"),
                        candidate_id: "candidate".into(),
                        roe_sha256: "roe".into(),
                        policy_sha256: "policy".into(),
                        context_turn_sequence: 1,
                    },
                    valid_until: Utc::now() + window,
                },
                owner_nonce: "owner".into(),
                openshell_workspace: "workspace".into(),
                sandbox_name: "sandbox".into(),
            },
            runtime: VerifiedRuntime {
                sandbox_id: "id".into(),
                runtime_generation: "generation".into(),
                policy_version: 1,
                policy_hash: "policy".into(),
            },
        }
    }

    #[test]
    fn changed_owner_or_runtime_invalidates_the_live_proof() {
        let original = proof(Duration::minutes(10));
        let mut changed = original.clone();
        changed.identity.owner_nonce = "foreign".into();
        assert!(!same_proof(&original, &changed));
        changed = original.clone();
        changed.runtime.runtime_generation = "restarted".into();
        assert!(!same_proof(&original, &changed));
    }

    #[test]
    fn expiry_never_crosses_the_window_end() {
        let observed = proof(Duration::seconds(30));
        let expiry_seconds = expiry(&observed).unwrap();
        let window_seconds =
            observed.identity.window.valid_until.timestamp_millis() as f64 / 1000.0;
        assert!(expiry_seconds <= window_seconds);
        assert!(expiry(&proof(Duration::seconds(-1))).is_err());
    }
}
