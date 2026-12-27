//! Graph records that the builder writes as Cypher.

use serde_json::{Map, Value};

/// A node with its natural key, for example `Skill` by `name`.
pub(super) struct Node {
    pub label: &'static str,
    pub key_field: &'static str,
    pub properties: Map<String, Value>,
}

impl Node {
    /// `properties` must be a JSON object that has `key_field`.
    pub fn new(label: &'static str, key_field: &'static str, properties: Value) -> Self {
        let properties = match properties {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        debug_assert!(properties.contains_key(key_field));
        Self {
            label,
            key_field,
            properties,
        }
    }

    pub fn key(&self) -> &str {
        self.properties
            .get(self.key_field)
            .and_then(Value::as_str)
            .unwrap_or("")
    }
}

/// One end of an edge: label, key field and key value.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct End {
    pub label: &'static str,
    pub key: String,
    pub key_field: &'static str,
}

impl End {
    pub fn new(label: &'static str, key_field: &'static str, key: &str) -> Self {
        Self {
            label,
            key: key.into(),
            key_field,
        }
    }

    pub fn named(label: &'static str, key: &str) -> Self {
        Self::new(label, "name", key)
    }
}

/// A typed edge. The field order is the sort order of the dump.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Edge {
    pub from: End,
    pub edge_type: &'static str,
    pub to: End,
}

#[derive(Default)]
pub(super) struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn connect(&mut self, from: End, edge_type: &'static str, to: End) {
        self.edges.push(Edge {
            from,
            edge_type,
            to,
        });
    }
}
