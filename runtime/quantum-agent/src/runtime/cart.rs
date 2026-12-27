//! Continuous red teaming: when the infrastructure changes, compare the attack
//! graph with the last snapshot and plan a replay of the objectives that the
//! change concerns. Nothing here runs an action; a live plan goes to the
//! orchestrator's [`Dispatcher`].

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;

use indexmap::IndexMap;
use quantum_agent_harness::agents::Middleware;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::recording::ReplayMiddleware;
use super::task_spec::{Dispatcher, SubAgentTaskSpec};
use crate::python_object::{Dict, Py, codec, error_text, type_error};
use crate::python_tool::{now_seconds, python_error, truthy};
use crate::python_value::text;

/// One infrastructure change from an external feed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangeEvent {
    pub source: String,
    pub event_type: String,
    pub resource_id: String,
    pub resource_kind: String,
    pub technique_tags: Vec<String>,
    pub raw_payload: Map<String, Value>,
    pub observed_at: f64,
}

/// What identifies a node in two snapshots.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SnapshotNodeKey {
    pub kind: String,
    pub label: String,
}

/// Source, destination and kind.
pub type SnapshotEdgeKey = (SnapshotNodeKey, SnapshotNodeKey, String);

/// The attack graph of an engagement at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct EngagementSnapshot {
    pub snapshot_id: String,
    pub captured_at: f64,
    pub nodes: IndexMap<SnapshotNodeKey, Map<String, Value>>,
    pub edges: IndexMap<SnapshotEdgeKey, Map<String, Value>>,
}

/// Python `str(item.<name> or "")`.
fn attribute(item: &Value, name: &str) -> String {
    item.get(name)
        .filter(|value| truthy(value))
        .map(text)
        .unwrap_or_default()
}

/// Python `dict(item.properties or {})`.
fn properties(item: &Value) -> Result<Map<String, Value>, Fail> {
    match item.get("properties").filter(|value| truthy(value)) {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(other) => Err(type_error(&format!(
            "properties are not a dict: {}",
            text(other)
        ))),
    }
}

/// The items of a list, or the values of an object.
fn members(collection: &Value) -> Result<Vec<&Value>, Fail> {
    match collection {
        Value::Array(items) => Ok(items.iter().collect()),
        Value::Object(map) => Ok(map.values().collect()),
        other => Err(type_error(&format!(
            "'{}' object is not iterable",
            Py::from(other).type_name()
        ))),
    }
}

impl EngagementSnapshot {
    /// Reads a graph of nodes (`id`, `kind`, `label`, `properties`) and edges
    /// (`source`, `target`, `kind`, `properties`), each a list or an object of
    /// them by id. Edges to unknown nodes are left out.
    pub fn from_graph(graph: &Value) -> Result<Self, Fail> {
        let mut nodes = IndexMap::new();
        let mut edges = IndexMap::new();
        if let Some(found) = graph.get("nodes").filter(|nodes| !nodes.is_null()) {
            let mut keys = HashMap::new();
            for node in members(found)? {
                let key = SnapshotNodeKey {
                    kind: attribute(node, "kind").to_lowercase(),
                    label: attribute(node, "label"),
                };
                nodes.insert(key.clone(), properties(node)?);
                if let Some(id) = node.get("id") {
                    keys.insert(Py::from(id).hash_key()?, key);
                }
            }
            let found = graph.get("edges").filter(|edges| truthy(edges));
            for edge in found.map(members).transpose()?.unwrap_or_default() {
                let end = |name: &str| -> Result<Option<SnapshotNodeKey>, Fail> {
                    let id = edge.get(name).map_or(Py::None, Py::from);
                    Ok(keys.get(&id.hash_key()?).cloned())
                };
                if let (Some(source), Some(target)) = (end("source")?, end("target")?) {
                    let kind = attribute(edge, "kind").to_lowercase();
                    edges.insert((source, target, kind), properties(edge)?);
                }
            }
        }
        Ok(Self::new(nodes, edges, now_seconds()))
    }

    pub fn new(
        nodes: IndexMap<SnapshotNodeKey, Map<String, Value>>,
        edges: IndexMap<SnapshotEdgeKey, Map<String, Value>>,
        captured_at: f64,
    ) -> Self {
        Self {
            snapshot_id: snapshot_hash(&nodes, &edges),
            captured_at,
            nodes,
            edges,
        }
    }
}

/// The hash of all node and edge keys. Properties do not count.
fn snapshot_hash(
    nodes: &IndexMap<SnapshotNodeKey, Map<String, Value>>,
    edges: &IndexMap<SnapshotEdgeKey, Map<String, Value>>,
) -> String {
    let nodes: BTreeSet<_> = nodes.keys().collect();
    let edges: BTreeSet<_> = edges.keys().collect();
    let payload = json!({
        "nodes": nodes
            .into_iter()
            .map(|key| json!([key.kind, key.label]))
            .collect::<Vec<_>>(),
        "edges": edges
            .into_iter()
            .map(|(from, to, kind)| json!([from.kind, from.label, to.kind, to.label, kind]))
            .collect::<Vec<_>>(),
    });
    let text = codec::one_line_sorted(&Py::from(&payload));
    format!("sha256:{:x}", Sha256::digest(text))
}

/// What changed from one snapshot to the next. All lists are sorted.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotDelta {
    pub snapshot_a_id: String,
    pub snapshot_b_id: String,
    pub added_nodes: Vec<SnapshotNodeKey>,
    pub removed_nodes: Vec<SnapshotNodeKey>,
    pub changed_nodes: Vec<SnapshotNodeKey>,
    pub added_edges: Vec<SnapshotEdgeKey>,
    pub removed_edges: Vec<SnapshotEdgeKey>,
    pub affected_techniques: Vec<String>,
}

impl SnapshotDelta {
    pub fn is_empty(&self) -> bool {
        self.added_nodes.is_empty()
            && self.removed_nodes.is_empty()
            && self.changed_nodes.is_empty()
            && self.added_edges.is_empty()
            && self.removed_edges.is_empty()
    }
}

/// The sorted keys of `left` that `right` does not have.
fn missing<K: Clone + Eq + std::hash::Hash + Ord, V>(
    left: &IndexMap<K, V>,
    right: &IndexMap<K, V>,
) -> Vec<K> {
    let mut keys: Vec<_> = left
        .keys()
        .filter(|key| !right.contains_key(*key))
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn same_properties(left: &Map<String, Value>, right: &Map<String, Value>) -> bool {
    let dict = |map: &Map<String, Value>| {
        let entries = map.iter().map(|(key, item)| (key.clone(), Py::from(item)));
        Py::Dict(entries.collect::<Dict>())
    };
    dict(left).equals(&dict(right))
}

/// The ATT&CK tags of a node: `mitre_attack`, or else `technique_id`.
fn techniques(properties: &Map<String, Value>) -> Vec<String> {
    let tag = ["mitre_attack", "technique_id"]
        .into_iter()
        .filter_map(|name| properties.get(name))
        .find(|value| truthy(value));
    match tag {
        Some(Value::String(tag)) => vec![tag.clone()],
        Some(Value::Array(tags)) => tags.iter().filter(|tag| truthy(tag)).map(text).collect(),
        _ => Vec::new(),
    }
}

pub fn diff_snapshots(a: &EngagementSnapshot, b: &EngagementSnapshot) -> SnapshotDelta {
    let added_nodes = missing(&b.nodes, &a.nodes);
    let mut changed_nodes: Vec<_> = a
        .nodes
        .iter()
        .filter(|(key, before)| {
            let after = b.nodes.get(*key);
            after.is_some_and(|after| !same_properties(before, after))
        })
        .map(|(key, _)| key.clone())
        .collect();
    changed_nodes.sort();
    let affected: BTreeSet<_> = added_nodes
        .iter()
        .chain(&changed_nodes)
        .filter_map(|key| b.nodes.get(key))
        .flat_map(techniques)
        .collect();
    SnapshotDelta {
        snapshot_a_id: a.snapshot_id.clone(),
        snapshot_b_id: b.snapshot_id.clone(),
        removed_nodes: missing(&a.nodes, &b.nodes),
        added_edges: missing(&b.edges, &a.edges),
        removed_edges: missing(&a.edges, &b.edges),
        added_nodes,
        changed_nodes,
        affected_techniques: affected.into_iter().collect(),
    }
}

/// What this module expects of a graph store. Poll `revision` and take a
/// `snapshot` when it changes; only equality of revisions has a meaning.
pub trait AttackGraph: Send + Sync {
    fn revision(&self, engagement: &str) -> impl Future<Output = Result<String, Fail>> + Send;

    fn snapshot(
        &self,
        engagement: &str,
    ) -> impl Future<Output = Result<EngagementSnapshot, Fail>> + Send;
}

/// The OPPLAN as this module sees it.
pub trait OpplanAdapter: Send + Sync {
    fn objectives_for_techniques(&self, techniques: &[String]) -> Vec<String>;

    fn all_objectives(&self) -> Vec<String>;
}

/// Reads an OPPLAN with a list of `objectives`.
pub struct LinearOpplanAdapter {
    objectives: Vec<Value>,
}

/// The id of an objective, or its name, or the whole objective as text.
fn objective_id(objective: &Value) -> String {
    ["id", "name"]
        .into_iter()
        .map(|name| attribute(objective, name))
        .find(|text| !text.is_empty())
        .unwrap_or_else(|| text(objective))
}

impl LinearOpplanAdapter {
    pub fn new(opplan: &Value) -> Self {
        let objectives = opplan.get("objectives").and_then(Value::as_array);
        Self {
            objectives: objectives.cloned().unwrap_or_default(),
        }
    }
}

impl OpplanAdapter for LinearOpplanAdapter {
    fn all_objectives(&self) -> Vec<String> {
        self.objectives.iter().map(objective_id).collect()
    }

    /// The objectives whose `mitre` or `technique_id` is one of `techniques`;
    /// all of them if `techniques` is empty.
    fn objectives_for_techniques(&self, techniques: &[String]) -> Vec<String> {
        if techniques.is_empty() {
            return self.all_objectives();
        }
        let wanted = |tag: &String| !tag.is_empty() && techniques.contains(tag);
        let concerned = |objective: &&Value| {
            let tag = ["mitre", "technique_id"]
                .into_iter()
                .filter_map(|name| objective.get(name))
                .find(|value| truthy(value));
            match tag {
                Some(Value::String(tag)) => wanted(tag),
                Some(Value::Array(tags)) => tags.iter().map(text).any(|tag| wanted(&tag)),
                _ => false,
            }
        };
        self.objectives
            .iter()
            .filter(concerned)
            .map(objective_id)
            .collect()
    }
}

/// How many nodes and edges a change touched.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DeltaSummary {
    pub added_nodes: usize,
    pub removed_nodes: usize,
    pub changed_nodes: usize,
    pub added_edges: usize,
    pub removed_edges: usize,
}

/// What to replay after a change.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayPlan {
    pub plan_id: String,
    pub triggered_by_event: ChangeEvent,
    pub delta_summary: DeltaSummary,
    pub selected_objectives: Vec<String>,
    pub replay_record_path: Option<String>,
    pub dry_run: bool,
}

type SnapshotProvider = Box<dyn Fn() -> Result<EngagementSnapshot, Fail> + Send + Sync>;

/// Plans replays, and hands live ones to a dispatcher. It starts as a dry run,
/// so that an operator approves the first replay.
pub struct ReplayRunner {
    opplan: Box<dyn OpplanAdapter>,
    snapshot_provider: SnapshotProvider,
    pub record_path: Option<String>,
    pub dry_run: bool,
    pub dispatcher: Option<Dispatcher>,
}

impl ReplayRunner {
    pub fn new(
        opplan: impl OpplanAdapter + 'static,
        snapshot_provider: impl Fn() -> Result<EngagementSnapshot, Fail> + Send + Sync + 'static,
    ) -> Self {
        Self {
            opplan: Box::new(opplan),
            snapshot_provider: Box::new(snapshot_provider),
            record_path: None,
            dry_run: true,
            dispatcher: None,
        }
    }

    pub fn plan(
        &self,
        event: ChangeEvent,
        previous: &EngagementSnapshot,
    ) -> Result<ReplayPlan, Fail> {
        let current = (self.snapshot_provider)()?;
        let delta = diff_snapshots(previous, &current);
        let techniques: BTreeSet<_> = delta
            .affected_techniques
            .iter()
            .chain(&event.technique_tags)
            .cloned()
            .collect();
        let techniques: Vec<_> = techniques.into_iter().collect();
        Ok(ReplayPlan {
            plan_id: format!("replay-{}-{}", now_seconds() as i64, event.resource_id),
            triggered_by_event: event,
            delta_summary: DeltaSummary {
                added_nodes: delta.added_nodes.len(),
                removed_nodes: delta.removed_nodes.len(),
                changed_nodes: delta.changed_nodes.len(),
                added_edges: delta.added_edges.len(),
                removed_edges: delta.removed_edges.len(),
            },
            selected_objectives: self.opplan.objectives_for_techniques(&techniques),
            replay_record_path: self.record_path.clone(),
            dry_run: self.dry_run,
        })
    }

    /// Describes a dry-run plan, or dispatches a live one, one objective after
    /// the other.
    pub async fn execute(&self, plan: &ReplayPlan) -> Result<Value, Fail> {
        if plan.dry_run {
            return Ok(json!({
                "status": "dry_run",
                "plan_id": plan.plan_id,
                "objectives": plan.selected_objectives,
            }));
        }
        let dispatcher = self.dispatcher.as_ref().ok_or_else(|| {
            python_error(
                "ValueError",
                "ReplayRunner.execute live mode requires a dispatcher; pass dispatcher= to __init__ or use make_replay_dispatcher(...)",
            )
        })?;
        let mut results = Vec::new();
        for spec in task_specs(plan) {
            results.push(dispatcher(spec).await?);
        }
        Ok(json!({
            "status": "completed",
            "plan_id": plan.plan_id,
            "objectives": plan.selected_objectives,
            "results": results,
        }))
    }
}

/// One dispatch for each objective, or one for the whole recorded chain.
fn task_specs(plan: &ReplayPlan) -> Vec<SubAgentTaskSpec> {
    let event = &plan.triggered_by_event;
    let spec = |what: String, objective_ids: Vec<String>| SubAgentTaskSpec {
        agent_name: "decepticon".into(),
        prompt: format!(
            "CART replay: re-execute {what} after change {}",
            event.resource_id
        ),
        objective_ids,
        technique_tags: event.technique_tags.clone(),
        replay_record_path: plan.replay_record_path.clone(),
        dry_run: false,
    };
    if plan.selected_objectives.is_empty() {
        return vec![spec("recorded chain".into(), Vec::new())];
    }
    plan.selected_objectives
        .iter()
        .map(|id| spec(format!("objective {id}"), vec![id.clone()]))
        .collect()
}

/// Builds a [`Dispatcher`] on `invoke_agent(agent_name, prompt, middleware)`,
/// which runs one sub-agent. A spec with a recording gets a middleware that
/// replays it; calls that were not recorded run live.
pub fn make_replay_dispatcher<F, R>(invoke_agent: F) -> Dispatcher
where
    F: Fn(String, String, Vec<Arc<dyn Middleware>>) -> R + Send + Sync + 'static,
    R: Future<Output = Result<Value, Fail>> + Send + 'static,
{
    let invoke_agent = Arc::new(invoke_agent);
    Arc::new(move |spec: SubAgentTaskSpec| {
        let invoke_agent = invoke_agent.clone();
        Box::pin(async move {
            let mut middleware: Vec<Arc<dyn Middleware>> = Vec::new();
            let path = spec.replay_record_path.as_deref();
            if let Some(path) = path.filter(|path| !path.is_empty()) {
                middleware.push(Arc::new(ReplayMiddleware::new(Some(path), false)?));
            }
            invoke_agent(spec.agent_name, spec.prompt, middleware).await
        })
    })
}

type Subscriber = Box<dyn Fn(&ReplayPlan) -> Result<(), Fail> + Send + Sync>;

/// Turns change events into plans and shows them to its subscribers. It never
/// executes one.
pub struct Watcher {
    runner: ReplayRunner,
    previous: EngagementSnapshot,
    subscribers: Vec<Subscriber>,
}

impl Watcher {
    pub fn new(runner: ReplayRunner, previous: EngagementSnapshot) -> Self {
        Self {
            runner,
            previous,
            subscribers: Vec::new(),
        }
    }

    pub fn subscribe(
        &mut self,
        callback: impl Fn(&ReplayPlan) -> Result<(), Fail> + Send + Sync + 'static,
    ) {
        self.subscribers.push(Box::new(callback));
    }

    /// A failing subscriber does not stop the others.
    pub fn handle_event(&self, event: ChangeEvent) -> Result<ReplayPlan, Fail> {
        let plan = self.runner.plan(event, &self.previous)?;
        for subscriber in &self.subscribers {
            if let Err(error) = subscriber(&plan) {
                eprintln!(
                    "subscriber raised on plan {}: {}",
                    plan.plan_id,
                    error_text(&error)
                );
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
#[path = "cart_tests.rs"]
mod tests;
