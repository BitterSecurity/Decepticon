//! JSON merge patches of route fields.

use serde_json::Value;

use crate::python_yaml::{Fields, Node};

/// Python `copy.deepcopy`.
fn copy(node: &Node) -> Node {
    match node {
        Node::List(items) => Node::list(items.iter().map(copy).collect()),
        Node::Map(fields) => Node::map(copy_fields(fields)),
        scalar => scalar.clone(),
    }
}

fn copy_fields(fields: &Fields) -> Fields {
    let copies = fields.iter().map(|(name, item)| (name.clone(), copy(item)));
    copies.collect()
}

/// Applies a JSON merge patch, in which null removes a field.
///
/// `base` is copied and the values of `patch` are shared with the result.
pub(super) fn merge(base: &Fields, patch: &Fields) -> Fields {
    let mut result = copy_fields(base);
    for (key, value) in patch {
        if matches!(value, Node::Scalar(Value::Null)) {
            result.shift_remove(key);
            continue;
        }
        let merged = match (value, result.get(key)) {
            (Node::Map(patch), Some(Node::Map(previous))) => Node::map(merge(previous, patch)),
            _ => value.clone(),
        };
        result.insert(key.clone(), merged);
    }
    result
}
