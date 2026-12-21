use std::{collections::HashSet, str::FromStr};

use decepticon_quantum_runtime::{
    sandbox::work_runtime::WorkRuntimeKey,
    work_store::WorkId,
};

#[test]
fn registry_key_includes_the_exact_runtime_generation() {
    let work_id = WorkId::from_str("work-00000000-0000-4000-8000-000000000081").unwrap();
    let first = WorkRuntimeKey {
        work_id: work_id.clone(),
        intent_id: "intent-00000000-0000-4000-8000-000000000082".into(),
        binding_digest: "a".repeat(52),
        runtime_generation: "generation-a".into(),
    };
    let mut changed = first.clone();
    changed.runtime_generation = "generation-b".into();
    let keys = HashSet::from([first, changed]);
    assert_eq!(keys.len(), 2);
}
