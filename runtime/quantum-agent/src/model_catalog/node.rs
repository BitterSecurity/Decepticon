//! JSON values whose lists and maps keep an identity, as Python objects do.
//!
//! PyYAML writes the second use of one object as an alias, so a provider value
//! that two routes share must stay one object here too.

use std::rc::Rc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

#[derive(Clone, Debug)]
pub(super) enum Node {
    Scalar(Value),
    List(Rc<Vec<Node>>),
    Map(Rc<Fields>),
}

pub(super) type Fields = IndexMap<String, Node>;

impl Node {
    pub(super) fn text(value: impl Into<String>) -> Self {
        Self::Scalar(Value::String(value.into()))
    }

    pub(super) fn map(fields: Fields) -> Self {
        Self::Map(Rc::new(fields))
    }

    pub(super) fn list(items: Vec<Self>) -> Self {
        Self::List(Rc::new(items))
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Scalar(Value::String(text)) => Some(text),
            _ => None,
        }
    }

    pub(super) fn to_json(&self) -> Value {
        match self {
            Self::Scalar(value) => value.clone(),
            Self::List(items) => items.iter().map(Self::to_json).collect(),
            Self::Map(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(name, item)| (name.clone(), item.to_json()))
                    .collect::<Map<_, _>>(),
            ),
        }
    }

    /// Python `copy.deepcopy`.
    fn deep_copy(&self) -> Self {
        match self {
            Self::Scalar(value) => Self::Scalar(value.clone()),
            Self::List(items) => Self::list(items.iter().map(Self::deep_copy).collect()),
            Self::Map(fields) => Self::map(deep_copy(fields)),
        }
    }
}

impl From<&Value> for Node {
    fn from(value: &Value) -> Self {
        match value {
            Value::Array(items) => Self::list(items.iter().map(Self::from).collect()),
            Value::Object(map) => Self::map(fields(map)),
            scalar => Self::Scalar(scalar.clone()),
        }
    }
}

pub(super) fn fields(map: &Map<String, Value>) -> Fields {
    map.iter()
        .map(|(name, item)| (name.clone(), Node::from(item)))
        .collect()
}

fn deep_copy(fields: &Fields) -> Fields {
    fields
        .iter()
        .map(|(name, item)| (name.clone(), item.deep_copy()))
        .collect()
}

/// Applies a JSON merge patch, in which null removes a field.
///
/// `base` is copied and the values of `patch` are shared with the result.
pub(super) fn merge(base: &Fields, patch: &Fields) -> Fields {
    let mut result = deep_copy(base);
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
