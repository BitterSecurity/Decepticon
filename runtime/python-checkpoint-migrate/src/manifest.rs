//! File names for the legacy seven-file checkpoint format. No filesystem access.
use std::collections::BTreeSet;

pub(super) const OPS: &str = ".langgraph_ops.pckl";
pub(super) const SHARDS: [&str; 3] = [
    ".langgraph_checkpoint.1.pckl",
    ".langgraph_checkpoint.2.pckl",
    ".langgraph_checkpoint.3.pckl",
];
pub(super) const RETRY: &str = ".langgraph_retry_counter.pckl";
pub(super) const ITEMS: &str = "store.pckl";
pub(super) const VECTORS: &str = "store.vectors.pckl";
pub(super) const AUXILIARY: [&str; 3] = [RETRY, ITEMS, VECTORS];

/// Inspection can report an incomplete store. Catalogs and imports require every name once.
pub(super) fn complete<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    let mut missing: BTreeSet<_> = SHARDS.into_iter().chain([OPS]).chain(AUXILIARY).collect();
    names.into_iter().all(|name| missing.remove(name)) && missing.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_the_inventory_independent_of_listing_order() {
        let mut names = [ITEMS, SHARDS[1], OPS, VECTORS, SHARDS[2], RETRY, SHARDS[0]];
        for _ in 0..names.len() {
            names.rotate_left(1);
            assert!(complete(names));
            assert!(!complete(names.iter().copied().skip(1)));
            assert!(!complete(names.into_iter().chain([names[0]])));
            assert!(!complete(names.into_iter().chain(["unexpected"])));
            let mut replaced = names;
            replaced[0] = names[1];
            assert!(!complete(replaced));
        }
    }
}
