//! Ordered middleware slot contract from `decepticon_core.contracts.slots`.

use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
pub struct SlotContract {
    pub source_commit: String,
    pub order: Vec<String>,
    pub safety_critical: Vec<String>,
    pub roles: BTreeMap<String, Vec<String>>,
}

impl SlotContract {
    pub fn for_role(&self, role: &str) -> Option<&[String]> {
        self.roles.get(role).map(Vec::as_slice)
    }
}

pub fn builtin_slot_contract() -> SlotContract {
    serde_json::from_str(include_str!("../slot_contract.json"))
        .expect("built-in slot contract is valid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_slot_order_and_role_applicability_are_preserved() {
        let contract = builtin_slot_contract();
        assert_eq!(contract.order.len(), 20);
        assert_eq!(contract.roles.len(), 27);
        assert_eq!(
            contract.order.first().map(String::as_str),
            Some("engagement-context")
        );
        assert_eq!(
            contract.order.last().map(String::as_str),
            Some("patch-tool-calls")
        );
        assert_eq!(
            contract.source_commit,
            crate::roles::builtin_roster().source_commit
        );
        for slots in contract.roles.values() {
            let ordered: Vec<_> = contract
                .order
                .iter()
                .filter(|slot| slots.contains(slot))
                .collect();
            assert_eq!(ordered, slots.iter().collect::<Vec<_>>());
        }
        assert!(
            contract
                .for_role("decepticon")
                .unwrap()
                .contains(&"subagent".into())
        );
        assert!(
            !contract
                .for_role("blue_cell")
                .unwrap()
                .contains(&"filesystem".into())
        );
        assert_eq!(contract.for_role("autobot").unwrap(), &[] as &[String]);
        assert_ne!(
            contract.for_role("autobot").unwrap(),
            contract.for_role("blue_cell").unwrap()
        );
        assert_eq!(contract.safety_critical.len(), 7);
    }
}
