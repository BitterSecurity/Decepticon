//! The five documents that frame an engagement run by agents.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use super::{FindingConfidence, now};
use crate::pydantic::{choices, model};

/// From an opportunistic attacker (1) over crime (2) and states (3) to insiders (4).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum ThreatTier {
    #[serde(rename = "tier-1")]
    Tier1,
    #[serde(rename = "tier-2")]
    Tier2,
    #[serde(rename = "tier-3")]
    Tier3,
    #[serde(rename = "tier-4")]
    Tier4,
}

/// What an agent does on a trigger: log, pause, halt the objective or halt all.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriggerSeverity {
    Info,
    Warning,
    Critical,
    Emergency,
}

choices!(ThreatTier, TriggerSeverity);

fn halt_triggers() -> Vec<AbortTrigger> {
    use TriggerSeverity::{Critical, Emergency};
    [
        (
            "Real-incident alert from blue team / SOC",
            Emergency,
            "Halt all agents; preserve evidence; notify operator immediately",
        ),
        (
            "Production data observed in collected evidence",
            Critical,
            "Halt active objective; quarantine evidence; await operator",
        ),
        (
            "Scope boundary violation detected",
            Critical,
            "Halt active objective; document the violation; await operator",
        ),
    ]
    .map(|(condition, severity, response_action)| AbortTrigger {
        condition: condition.into(),
        severity,
        response_action: response_action.into(),
        auto_halt: true,
    })
    .to_vec()
}

/// How many unverified claims in a row are too many.
fn hallucination_threshold() -> NonZeroU64 {
    const { NonZeroU64::new(3).unwrap() }
}

fn data_classes() -> Vec<DataClass> {
    [
        (
            "credentials",
            "restricted",
            30,
            "Hash before logging; never quote cleartext in findings.",
        ),
        (
            "pii",
            "restricted",
            14,
            "Redact PII fields in findings; aggregate before reporting.",
        ),
        (
            "source-code",
            "internal",
            90,
            "OK to quote relevant snippets in findings under fair use.",
        ),
        (
            "business-data",
            "restricted",
            14,
            "Do not export beyond the engagement workspace; summarize only.",
        ),
    ]
    .map(|(name, classification, retention_days, notes)| DataClass {
        name: name.into(),
        classification: classification.into(),
        retention_days,
        encryption_at_rest: true,
        encryption_in_transit: true,
        handling_notes: notes.into(),
    })
    .to_vec()
}

model! {
    /// The actor to emulate, for choosing techniques and tools.
    ThreatProfile {
        engagement_name: String,
        actor_name: String,
        actor_aliases: Vec<String> = Vec::new(),
        group_id: String = String::new(),
        tier: ThreatTier,
        sophistication: String,
        motivation: String,
        initial_access: Vec<String> = Vec::new(),
        key_ttps: Vec<String> = Vec::new(),
        tools: Vec<String> = Vec::new(),
        infrastructure: Vec<String> = Vec::new(),
        recent_cti_delta: String = String::new(),
        confidence: FindingConfidence = FindingConfidence::Probable,
        version: String = "1.0".into(),
        last_updated: String = now(),
    }

    /// Something an agent left on a target, and how to remove it.
    CleanupArtifact {
        artifact_type: String,
        host: String,
        path: String,
        sha256: String = String::new(),
        persistence_mech: String = String::new(),
        removal_command: String,
        /// Its zero exit confirms the removal.
        verifier_command: String = String::new(),
        created_by_objective: String = String::new(),
        removed: bool = false,
        removed_at: String = String::new(),
    }

    /// Everything to remove after the engagement.
    CleanupPlan {
        engagement_name: String,
        completion_criteria: String = "All listed artifacts have removed=True OR a \
            documented cancellation_reason (e.g. operator decided to leave a honeyfile \
            for blue team training).".into(),
        artifacts: Vec<CleanupArtifact> = Vec::new(),
        pre_engagement_baseline: String = String::new(),
        version: String = "1.0".into(),
        last_updated: String = now(),
    }

    /// A condition that stops the agent.
    AbortTrigger {
        condition: String,
        severity: TriggerSeverity,
        response_action: String,
        /// Whether the agent halts by itself or waits for the operator.
        auto_halt: bool = true,
    }

    /// When to halt, and the gates against failures of the model itself.
    AbortPlan {
        engagement_name: String,
        halt_triggers: Vec<AbortTrigger> = halt_triggers(),
        abort_signal_channel: String = String::new(),
        recovery_procedure: String = "After abort: snapshot workspace; export evidence \
            with chain-of-custody; run cleanup.json removal commands; require operator \
            approval before resume.".into(),
        /// Unverified claims of success in a row before evidence is demanded.
        hallucination_threshold: NonZeroU64 = hallucination_threshold(),
        destructive_action_gate: bool = true,
        output_validation: String = "verify-evidence-hash".into(),
        version: String = "1.0".into(),
        last_updated: String = now(),
    }

    Contact {
        name: String,
        role: String,
        /// Such as `email:soc@client.example`.
        channel: String,
        availability: String = "24/7".into(),
    }

    /// Whom the agent can reach, and when it must not run.
    ContactPlan {
        engagement_name: String,
        primary_operator: Contact,
        escalation_chain: Vec<Contact> = Vec::new(),
        abort_signal_recipient: Option<Contact> = None,
        external_soc_endpoint: String = String::new(),
        blackout_windows: Vec<String> = Vec::new(),
        version: String = "1.0".into(),
        last_updated: String = now(),
    }

    /// A kind of data that an agent may collect.
    DataClass {
        name: String,
        classification: String,
        retention_days: u64,
        encryption_at_rest: bool = true,
        encryption_in_transit: bool = true,
        handling_notes: String = String::new(),
    }

    /// How evidence is stored, kept and purged.
    DataHandlingPlan {
        engagement_name: String,
        data_classes: Vec<DataClass> = data_classes(),
        evidence_storage_path: String = "/workspace/<engagement>/evidence/".into(),
        chain_of_custody: bool = true,
        /// The limit for all evidence, whatever its class allows.
        purge_after_days: u64 = 90,
        compliance_frameworks: Vec<String> = Vec::new(),
        version: String = "1.0".into(),
        last_updated: String = now(),
    }
}
