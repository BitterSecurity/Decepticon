//! The in-memory engagement graph of `decepticon_core/types/kg.py`.
//!
//! Kinds are plain text here; [`super::kinds`] holds the closed lists and the
//! checks that Python makes when it builds a `NodeKind` or an `EdgeKind`.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use super::kinds::severity_score;
use crate::python_tool::{now_seconds, python_error};
use crate::python_value::{equal, text};

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub props: Map<String, Value>,
    pub created_at: f64,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub id: String,
    pub src: String,
    pub dst: String,
    pub kind: String,
    pub weight: f64,
    pub props: Map<String, Value>,
    pub created_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeGraph {
    pub nodes: IndexMap<String, Node>,
    pub edges: IndexMap<String, Edge>,
}

/// Which edges [`KnowledgeGraph::neighbors`] follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Out,
    In,
    Both,
}

impl std::str::FromStr for Direction {
    type Err = Fail;

    fn from_str(name: &str) -> Result<Self, Fail> {
        match name {
            "out" => Ok(Self::Out),
            "in" => Ok(Self::In),
            "both" => Ok(Self::Both),
            _ => Err(python_error("ValueError", "direction must be out/in/both")),
        }
    }
}

impl Node {
    /// A node whose `key` property is always set and that has no time yet.
    pub fn make(kind: &str, label: &str, key: &str, props: Map<String, Value>) -> Self {
        let mut props = props;
        props.insert("key".into(), Value::String(key.to_owned()));
        Self {
            id: node_id(kind, key),
            kind: kind.to_owned(),
            label: label.to_owned(),
            props,
            created_at: 0.0,
            updated_at: 0.0,
        }
    }

    /// Python `Node.make`: the label stands in for a missing `key` property.
    pub fn new(kind: &str, label: &str, props: Map<String, Value>) -> Self {
        let key = props.get("key").map_or_else(|| label.to_owned(), text);
        let now = now_seconds();
        Self {
            id: node_id(kind, &key),
            kind: kind.to_owned(),
            label: label.to_owned(),
            props,
            created_at: now,
            updated_at: now,
        }
    }
}

impl Edge {
    /// An edge that is alone of its kind between its ends, without a time.
    pub fn make(src: &str, dst: &str, kind: &str, weight: f64, props: Map<String, Value>) -> Self {
        Self {
            id: edge_id(src, dst, kind, ""),
            src: src.to_owned(),
            dst: dst.to_owned(),
            kind: kind.to_owned(),
            weight,
            props,
            created_at: 0.0,
        }
    }

    /// Python `Edge.make`: a `key` property lets edges of one kind coexist.
    pub fn new(src: &str, dst: &str, kind: &str, weight: f64, props: Map<String, Value>) -> Self {
        let key = props.get("key").map(text).unwrap_or_default();
        Self {
            id: edge_id(src, dst, kind, &key),
            created_at: now_seconds(),
            ..Self::make(src, dst, kind, weight, props)
        }
    }
}

// ── Changes ─────────────────────────────────────────────────────────────────

impl KnowledgeGraph {
    /// Inserts a node, or merges its properties and label into the stored one.
    pub fn upsert_node(&mut self, node: Node) -> &Node {
        match self.nodes.entry(node.id.clone()) {
            indexmap::map::Entry::Occupied(entry) => {
                let existing = entry.into_mut();
                existing.props.extend(node.props);
                existing.label = node.label;
                existing.updated_at = now_seconds();
                existing
            }
            indexmap::map::Entry::Vacant(entry) => entry.insert(node),
        }
    }

    /// Inserts an edge, or replaces the weight and merges the properties.
    pub fn upsert_edge(&mut self, edge: Edge) -> &Edge {
        match self.edges.entry(edge.id.clone()) {
            indexmap::map::Entry::Occupied(entry) => {
                let existing = entry.into_mut();
                existing.weight = edge.weight;
                existing.props.extend(edge.props);
                existing
            }
            indexmap::map::Entry::Vacant(entry) => entry.insert(edge),
        }
    }

    pub fn bulk_upsert_nodes(&mut self, nodes: impl IntoIterator<Item = Node>) -> usize {
        nodes
            .into_iter()
            .map(|node| {
                self.upsert_node(node);
            })
            .count()
    }

    pub fn bulk_upsert_edges(&mut self, edges: impl IntoIterator<Item = Edge>) -> usize {
        edges
            .into_iter()
            .map(|edge| {
                self.upsert_edge(edge);
            })
            .count()
    }

    /// Removes a node with its edges and gives how many of both went.
    pub fn remove_node(&mut self, node_id: &str) -> usize {
        let before = self.nodes.len() + self.edges.len();
        self.nodes.shift_remove(node_id);
        self.edges
            .retain(|_, edge| edge.src != node_id && edge.dst != node_id);
        before - self.nodes.len() - self.edges.len()
    }

    /// Adds a node by its key and gives its id.
    pub(crate) fn put(&mut self, kind: &str, label: &str, key: &str, props: Value) -> String {
        let Value::Object(mut props) = props else {
            unreachable!("node properties are written as a JSON object");
        };
        props.insert("key".into(), json!(key));
        self.upsert_node(Node::new(kind, label, props)).id.clone()
    }

    pub(crate) fn link(&mut self, src: &str, dst: &str, kind: &str, weight: f64) {
        self.upsert_edge(Edge::new(src, dst, kind, weight, Map::new()));
    }

    /// A link whose `key` lets it exist beside others of the same kind.
    pub(crate) fn link_keyed(&mut self, src: &str, dst: &str, kind: &str, weight: f64, key: &str) {
        let props = Map::from_iter([("key".to_owned(), json!(key))]);
        self.upsert_edge(Edge::new(src, dst, kind, weight, props));
    }
}

// ── Queries ─────────────────────────────────────────────────────────────────

impl KnowledgeGraph {
    /// The nodes of one kind, oldest first.
    pub fn by_kind(&self, kind: &str) -> Vec<&Node> {
        let mut nodes: Vec<_> = self
            .nodes
            .values()
            .filter(|node| node.kind == kind)
            .collect();
        nodes.sort_by(|left, right| left.created_at.total_cmp(&right.created_at));
        nodes
    }

    /// Nodes of `kind` that have every property. An absent one equals `None`.
    pub fn find(&self, kind: Option<&str>, props: &Map<String, Value>) -> Vec<&Node> {
        let holds = |node: &Node| {
            props
                .iter()
                .all(|(key, value)| equal(node.props.get(key).unwrap_or(&Value::Null), value))
        };
        self.nodes
            .values()
            .filter(|node| kind.is_none_or(|kind| node.kind == kind) && holds(node))
            .collect()
    }

    /// The edges at a node, each with the node at its other end.
    pub fn neighbors(
        &self,
        node_id: &str,
        edge_kind: Option<&str>,
        direction: Direction,
    ) -> Vec<(&Edge, &Node)> {
        let mut found = Vec::new();
        let edges = self.edges.values();
        for edge in edges.filter(|edge| edge_kind.is_none_or(|kind| edge.kind == kind)) {
            let ends = [
                (Direction::In, &edge.src, &edge.dst),
                (Direction::Out, &edge.dst, &edge.src),
            ];
            for (skipped, near, far) in ends {
                if direction != skipped && near == node_id {
                    found.extend(self.nodes.get(far).map(|node| (edge, node)));
                }
            }
        }
        found
    }

    /// The out-edges of every node, leaving out edges with a missing end.
    pub fn adjacency(&self) -> IndexMap<&str, Vec<(&str, &Edge)>> {
        let mut adjacency: IndexMap<&str, Vec<(&str, &Edge)>> = self
            .nodes
            .keys()
            .map(|id| (id.as_str(), Vec::new()))
            .collect();
        for edge in self.edges.values() {
            if self.nodes.contains_key(&edge.dst)
                && let Some(out) = adjacency.get_mut(edge.src.as_str())
            {
                out.push((&edge.dst, edge));
            }
        }
        adjacency
    }

    /// [`Self::ordered_stats`] sorted by name.
    pub fn stats(&self) -> BTreeMap<String, i64> {
        self.ordered_stats().into_iter().collect()
    }

    /// Counts in the order Python reports them: kinds as they first appear.
    pub fn ordered_stats(&self) -> IndexMap<String, i64> {
        let mut counts = IndexMap::from([
            ("nodes".to_owned(), self.nodes.len() as i64),
            ("edges".to_owned(), self.edges.len() as i64),
        ]);
        let nodes = self
            .nodes
            .values()
            .map(|node| format!("node.{}", node.kind));
        let edges = self
            .edges
            .values()
            .map(|edge| format!("edge.{}", edge.kind));
        for name in nodes.chain(edges) {
            *counts.entry(name).or_default() += 1;
        }
        counts
    }

    /// Vulnerabilities of at least this severity, worst first.
    pub fn vulnerabilities_by_severity(&self, least: &str) -> Result<Vec<&Node>, Fail> {
        let threshold = severity_score(&json!(least))?;
        let mut scored = Vec::new();
        for node in self.by_kind("Vulnerability") {
            let info = json!("info");
            let score = severity_score(node.props.get("severity").unwrap_or(&info))?;
            if score >= threshold {
                scored.push((score, node));
            }
        }
        scored.sort_by(|left, right| right.0.total_cmp(&left.0));
        Ok(scored.into_iter().map(|(_, node)| node).collect())
    }

    /// Simple paths from `src` to `dst` of at most `max_depth` nodes.
    pub fn iter_paths<'a>(&'a self, src: &'a str, dst: &'a str, max_depth: usize) -> Paths<'a> {
        let known = self.nodes.contains_key(src) && self.nodes.contains_key(dst);
        Paths {
            adjacency: self.adjacency(),
            stack: if known { vec![vec![src]] } else { Vec::new() },
            dst,
            max_depth,
        }
    }
}

/// The paths of [`KnowledgeGraph::iter_paths`], found as they are asked for.
pub struct Paths<'a> {
    adjacency: IndexMap<&'a str, Vec<(&'a str, &'a Edge)>>,
    stack: Vec<Vec<&'a str>>,
    dst: &'a str,
    max_depth: usize,
}

impl Iterator for Paths<'_> {
    type Item = Vec<String>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(path) = self.stack.pop() {
            let current = *path.last()?;
            if path.len() > self.max_depth {
                continue;
            }
            if current == self.dst && path.len() > 1 {
                return Some(path.into_iter().map(str::to_owned).collect());
            }
            for (next, _) in self.adjacency.get(current).into_iter().flatten() {
                if !path.contains(next) {
                    let mut longer = path.clone();
                    longer.push(next);
                    self.stack.push(longer);
                }
            }
        }
        None
    }
}

pub fn node_id(kind: &str, key: &str) -> String {
    sha1_16(&format!("{kind}::{key}"))
}

pub(crate) fn edge_id(src: &str, dst: &str, kind: &str, key: &str) -> String {
    sha1_16(&format!("{src}->{kind}->{dst}::{key}"))
}

fn sha1_16(input: &str) -> String {
    let digest = Sha1::digest(input.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
