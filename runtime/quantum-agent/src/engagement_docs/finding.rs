//! Findings, their evidence and the attack paths that connect them.

use serde::{Deserialize, Serialize};

use crate::opplan::ObjectivePhase;
use crate::pydantic::{choices, model};

/// The CVSS-aligned severity of a finding.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingSeverity {
    Critical,
    High,
    Medium,
    Low,
    Informational,
}

/// How sure a finding is. Critical and high ones need `Verified`: two methods.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingConfidence {
    Verified,
    Probable,
    Unverified,
}

/// Within a week, within 30 days, or 90 days and more.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemediationPriority {
    Immediate,
    ShortTerm,
    LongTerm,
}

choices!(FindingSeverity, FindingConfidence, RemediationPriority);

model! {
    /// A file in the workspace that supports a finding.
    Evidence {
        r#type: String,
        path: String,
        description: String = String::new(),
        sha256: String = String::new(),
        collected_at: String = String::new(),
    }

    /// One vulnerability or security finding.
    Finding {
        id: String,
        title: String,
        severity: FindingSeverity,
        cvss_score: Option<f64> = None,
        cvss_vector: String = String::new(),
        cvss_version: String = "4.0".into(),
        cwe: Vec<String> = Vec::new(),
        mitre: Vec<String> = Vec::new(),
        affected_target: String,
        affected_component: String = String::new(),
        description: String,
        steps_to_reproduce: Vec<String> = Vec::new(),
        impact: String = String::new(),
        evidence: Vec<Evidence> = Vec::new(),
        /// Whether the blue team noticed.
        detected: Option<bool> = None,
        detection_notes: String = String::new(),
        remediation: String = String::new(),
        remediation_priority: Option<RemediationPriority> = None,
        objective_id: String = String::new(),
        phase: Option<ObjectivePhase> = None,
        agent: String = String::new(),
        iteration: i64 = 0,
        confidence: FindingConfidence = FindingConfidence::Verified,
        discovered_at: String = String::new(),
        verified_methods: Vec<String> = Vec::new(),
    }

    /// One hop of an attack path.
    AttackPathStep {
        order: i64,
        phase: ObjectivePhase,
        technique: String,
        mitre: String,
        source: String,
        target: String,
        tool: String = String::new(),
        detected: Option<bool> = None,
        finding_id: String = String::new(),
    }

    /// The chain from initial access to the objective.
    AttackPath {
        id: String,
        name: String,
        description: String = String::new(),
        steps: Vec<AttackPathStep> = Vec::new(),
        /// May be worse than each finding on its own.
        combined_severity: FindingSeverity = FindingSeverity::Critical,
        finding_ids: Vec<String> = Vec::new(),
    }
}
