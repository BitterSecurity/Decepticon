//! Rules of engagement, concept of operations and deconfliction plan.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::now;
use crate::opplan::ObjectivePhase;
use crate::pydantic::{choices, model};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngagementType {
    External,
    Internal,
    Hybrid,
    AssumedBreach,
    Physical,
}

choices!(EngagementType);

fn prohibited_actions() -> Vec<String> {
    [
        "Denial of Service (DoS/DDoS)",
        "Social engineering of employees (unless authorized)",
        "Physical access attempts (unless authorized)",
        "Data exfiltration of real customer data",
        "Modification or deletion of production data",
    ]
    .map(String::from)
    .to_vec()
}

model! {
    /// One target in or out of scope.
    ScopeEntry {
        target: String,
        r#type: String,
        notes: String = String::new(),
    }

    EscalationContact {
        name: String,
        role: String,
        channel: String,
        available: String = "24/7".into(),
    }

    /// Rules of engagement: the legally binding scope and limits.
    RoE {
        engagement_name: String,
        client: String,
        start_date: String,
        end_date: String,
        engagement_type: EngagementType,
        testing_window: String,
        in_scope: Vec<ScopeEntry> = Vec::new(),
        out_of_scope: Vec<ScopeEntry> = Vec::new(),
        prohibited_actions: Vec<String> = prohibited_actions(),
        permitted_actions: Vec<String> = Vec::new(),
        escalation_contacts: Vec<EscalationContact> = Vec::new(),
        /// Summary for old readers. [`super::AbortPlan`] has the details.
        incident_procedure: String = "Stop immediately, document the incident, \
            notify engagement lead within 15 minutes.".into(),
        authorization_reference: String = String::new(),
        /// Summary for old readers. [`super::DataHandlingPlan`] has the details.
        data_handling: String = String::new(),
        /// Summary for old readers. [`super::CleanupPlan`] has the details.
        cleanup_required: bool = true,
        version: String = "1.0".into(),
        last_updated: String = now(),
    }

    /// The actor to emulate, as the concept of operations tells it.
    ThreatActor {
        name: String,
        sophistication: String,
        motivation: String,
        initial_access: Vec<String> = Vec::new(),
        ttps: Vec<String> = Vec::new(),
    }

    KillChainPhase {
        phase: ObjectivePhase,
        description: String,
        success_criteria: String = String::new(),
        tools: Vec<String> = Vec::new(),
    }

    /// Concept of operations: the overview for operators and stakeholders.
    Conops {
        engagement_name: String,
        executive_summary: String,
        threat_actors: Vec<ThreatActor> = Vec::new(),
        attack_narrative: String = String::new(),
        kill_chain: Vec<KillChainPhase> = Vec::new(),
        methodology: String = "PTES + MITRE ATT&CK framework".into(),
        /// Summary for old readers. [`super::ContactPlan`] has the details.
        communication_plan: String = String::new(),
        /// The dates of each phase, by its name.
        phases_timeline: IndexMap<String, String> = IndexMap::new(),
        success_criteria: Vec<String> = Vec::new(),
    }

    /// Something that identifies red team activity, such as a source address.
    DeconflictionEntry {
        r#type: String,
        value: String,
        description: String = String::new(),
    }

    /// Tells red team activity from real threats.
    DeconflictionPlan {
        engagement_name: String,
        identifiers: Vec<DeconflictionEntry> = Vec::new(),
        notification_procedure: String =
            "Red team lead notifies SOC 30 minutes before active scanning begins.".into(),
        soc_contact: String = String::new(),
        deconfliction_code: String = String::new(),
    }
}
