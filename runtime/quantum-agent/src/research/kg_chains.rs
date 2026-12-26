//! Attack chains from entrypoints to crown jewels, found by Neo4j path queries.

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

use super::kg_graph::{Statement, Store, neo4j_store, resolve_engagement};
use super::kg_record::legacy_id;
use crate::python_call::Args;
use crate::python_tool::{now_seconds, object, parameters_schema, pretty, python_error, type_name};
use crate::python_value::{float, iterate, round, string, text};

/// Relationships that move an attack forward.
const ATTACK_RELATIONS: &str =
    "EXPLOITS|ENABLES|LEAKS|LEADS_TO|PIVOTS_TO|ESCALATES_TO|HAS_VULN|CAN_ACCESS|ADMIN_TO";

struct Limits {
    max_depth: i64,
    max_cost: f64,
    top_k: i64,
}

struct Step {
    node_id: Value,
    node_label: Value,
    node_kind: Value,
    edge_kind: Value,
    hop_cost: f64,
}

struct Chain {
    entrypoint_id: Value,
    entrypoint: Value,
    crown_jewel_id: Value,
    crown_jewel: Value,
    steps: Vec<Step>,
    total_cost: f64,
}

fn required_float(value: &Value) -> Result<f64, Fail> {
    float(value).ok_or_else(|| {
        python_error(
            "TypeError",
            format!(
                "float() argument must be a string or a real number, not '{}'",
                type_name(value)
            ),
        )
    })
}

fn or_default(row: &Map<String, Value>, key: &str, default: Value) -> Value {
    row.get(key).cloned().unwrap_or(default)
}

impl Step {
    fn read(node: &Value, edge: Option<&Value>) -> Result<Self, Fail> {
        let empty = Map::new();
        let node = object(node)?;
        let edge = edge.map_or(Ok(&empty), object)?;
        Ok(Self {
            node_id: or_default(node, "id", json!("")),
            node_label: or_default(node, "label", json!("")),
            node_kind: or_default(node, "kind", json!("")),
            edge_kind: or_default(edge, "kind", json!("")),
            hop_cost: required_float(&or_default(edge, "cost", json!(1.0)))?,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "node_id": self.node_id,
            "node_label": self.node_label,
            "node_kind": self.node_kind,
            "edge_kind": self.edge_kind,
            "hop_cost": round(self.hop_cost, 3),
        })
    }
}

impl Chain {
    fn read(row: &Value) -> Result<Self, Fail> {
        let row = object(row)?;
        let nodes = row.get("path_nodes").map_or(Ok(Vec::new()), iterate)?;
        let edges = row.get("path_edges").map_or(Ok(Vec::new()), iterate)?;
        // The first node is the entrypoint itself.
        let steps = nodes.iter().skip(1).enumerate();
        Ok(Self {
            entrypoint_id: or_default(row, "entry_id", json!("")),
            entrypoint: or_default(row, "entry_label", json!("")),
            crown_jewel_id: or_default(row, "crown_id", json!("")),
            crown_jewel: or_default(row, "crown_label", json!("")),
            steps: steps
                .map(|(index, node)| Step::read(node, edges.get(index)))
                .collect::<Result<_, _>>()?,
            total_cost: required_float(&or_default(row, "total_cost", json!(0.0)))?,
        })
    }

    fn labels(&self) -> Vec<Value> {
        let mut labels = vec![self.entrypoint.clone()];
        labels.extend(self.steps.iter().map(|step| step.node_label.clone()));
        labels
    }

    fn summary(&self) -> Result<String, Fail> {
        let labels = self.labels();
        let mut names = Vec::new();
        for (index, label) in labels.iter().enumerate() {
            names.push(label.as_str().ok_or_else(|| {
                python_error(
                    "TypeError",
                    format!(
                        "sequence item {index}: expected str instance, {} found",
                        type_name(label)
                    ),
                )
            })?);
        }
        let (cost, length) = (self.total_cost, self.steps.len());
        Ok(format!("cost={cost:.2} len={length} {}", names.join(" → ")))
    }

    fn to_json(&self) -> Value {
        json!({
            "entrypoint": self.entrypoint,
            "crown_jewel": self.crown_jewel,
            "total_cost": round(self.total_cost, 3),
            "length": self.steps.len(),
            "steps": self.steps.iter().map(Step::to_json).collect::<Vec<_>>(),
        })
    }
}

// ── Queries ─────────────────────────────────────────────────────────────────

fn dijkstra_query(limits: &Limits) -> String {
    let Limits {
        max_depth, top_k, ..
    } = limits;
    format!(
        "
    MATCH (entry:Entrypoint) WHERE entry.engagement = $engagement
    MATCH (crown:CrownJewel) WHERE crown.engagement = $engagement
    CALL apoc.algo.dijkstra(entry, crown, '{ATTACK_RELATIONS}', 'cost')
    YIELD path, weight
    WHERE weight <= $max_cost AND length(path) <= {max_depth}
      AND all(n IN nodes(path) WHERE n.engagement = $engagement)
      AND all(r IN relationships(path) WHERE r.engagement = $engagement)
    RETURN entry.id AS entry_id,
           entry.label AS entry_label,
           crown.id AS crown_id,
           crown.label AS crown_label,
           weight AS total_cost,
           [n IN nodes(path) | {{id: n.id, label: n.label, kind: coalesce(n.kind, '')}}] AS path_nodes,
           [r IN relationships(path) | {{kind: type(r), cost: coalesce(r.cost, 1.0)}}] AS path_edges
    ORDER BY weight ASC
    LIMIT {top_k}
    "
    )
}

/// Unweighted search for servers without APOC.
fn shortest_path_query(limits: &Limits) -> String {
    let Limits {
        max_depth, top_k, ..
    } = limits;
    format!(
        "
    MATCH (entry:Entrypoint) WHERE entry.engagement = $engagement
    MATCH (crown:CrownJewel) WHERE crown.engagement = $engagement
    MATCH path = shortestPath((entry)-[:{ATTACK_RELATIONS}*..{max_depth}]->(crown))
    WITH entry, crown, path,
         reduce(c = 0.0, r IN relationships(path) | c + coalesce(r.cost, 1.0)) AS total_cost
    WHERE total_cost <= $max_cost
      AND all(n IN nodes(path) WHERE n.engagement = $engagement)
      AND all(r IN relationships(path) WHERE r.engagement = $engagement)
    RETURN entry.id AS entry_id,
           entry.label AS entry_label,
           crown.id AS crown_id,
           crown.label AS crown_label,
           total_cost,
           [n IN nodes(path) | {{id: n.id, label: n.label, kind: coalesce(n.kind, '')}}] AS path_nodes,
           [r IN relationships(path) | {{kind: type(r), cost: coalesce(r.cost, 1.0)}}] AS path_edges
    ORDER BY total_cost ASC
    LIMIT {top_k}
    "
    )
}

const PROMOTE_QUERY: &str = "
    MERGE (ap:AttackPath {id: $id, engagement: $engagement})
    SET ap.key = $key,
        ap.label = $label,
        ap.kind = 'AttackPath',
        ap.total_cost = $total_cost,
        ap.length = $length,
        ap.validated = false,
        ap.created_at = coalesce(ap.created_at, $now),
        ap.updated_at = $now

    WITH ap

    MATCH (entry {id: $entry_id, engagement: $engagement})
    MERGE (ap)-[:STARTS_AT {engagement: $engagement}]->(entry)

    WITH ap

    MATCH (crown {id: $crown_id, engagement: $engagement})
    MERGE (ap)-[:REACHES {engagement: $engagement}]->(crown)
    ";

const STEP_QUERY: &str = "
        MATCH (ap:AttackPath {id: $ap_id, engagement: $engagement}),
              (n {id: $node_id, engagement: $engagement})
        MERGE (ap)-[s:STEP {order: $order, engagement: $engagement}]->(n)
        ";

const SEVERITY_QUERY: &str = "
        UNWIND $ids AS nid
        MATCH (v:Vulnerability {id: nid, engagement: $engagement})
        RETURN coalesce(v.severity, 'info') AS severity
        ";

struct Planner<'a> {
    store: &'a Store,
    engagement: String,
}

impl Planner<'_> {
    /// Python `store.query_custom`, which reads even when the query writes.
    async fn query(&self, cypher: &str, mut params: Value) -> Result<Vec<Value>, Fail> {
        params["engagement"] = json!(self.engagement);
        self.store
            .read(Statement::new(cypher.to_owned(), params))
            .await
    }

    /// The cheapest chains. A failing search counts as one without results.
    async fn chains(&self, limits: &Limits) -> Result<Vec<Chain>, Fail> {
        self.store.open().await?;
        let params = json!({"max_cost": limits.max_cost});
        let rows = match self.query(&dijkstra_query(limits), params.clone()).await {
            Ok(rows) => rows,
            Err(_) => self
                .query(&shortest_path_query(limits), params)
                .await
                .unwrap_or_default(),
        };
        rows.iter().map(Chain::read).collect()
    }

    /// Stores a chain as an `AttackPath` node and gives its id.
    async fn promote(&self, chain: &Chain) -> Result<String, Fail> {
        let key = format!(
            "chain::{}::{}",
            text(&chain.entrypoint_id),
            text(&chain.crown_jewel_id)
        );
        let id = legacy_id("AttackPath", &key);
        let params = json!({
            "id": id,
            "key": key,
            "label": chain.summary()?,
            "total_cost": round(chain.total_cost, 3),
            "length": chain.steps.len(),
            "entry_id": chain.entrypoint_id,
            "crown_id": chain.crown_jewel_id,
            "now": now_seconds(),
        });
        self.query(PROMOTE_QUERY, params).await?;
        for (order, step) in chain.steps.iter().enumerate() {
            let params = json!({"ap_id": id, "node_id": step.node_id, "order": order});
            self.query(STEP_QUERY, params).await?;
        }
        Ok(id)
    }

    /// Inverse cost blended with the worst vulnerability on the way.
    async fn score(&self, chain: &Chain) -> Result<f64, Fail> {
        self.store.open().await?;
        let vulns: Vec<_> = chain
            .steps
            .iter()
            .filter(|step| step.node_kind == "Vulnerability")
            .map(|step| step.node_id.clone())
            .collect();
        let mut worst = 0.0;
        if !vulns.is_empty() {
            let found = self.query(SEVERITY_QUERY, json!({"ids": vulns})).await;
            // Python ignores a failing lookup here.
            for row in found.unwrap_or_default() {
                worst = f64::max(worst, severity_score(&row["severity"]));
            }
        }
        let inverse = 1.0 / chain.total_cost.max(0.1);
        Ok(round(0.6 * inverse * 10.0 + 0.4 * worst, 2))
    }
}

fn severity_score(severity: &Value) -> f64 {
    match severity.as_str() {
        Some("low") => 3.0,
        Some("medium") => 5.5,
        Some("high") => 7.5,
        Some("critical") => 9.5,
        _ => 0.0,
    }
}

// ── Tools ───────────────────────────────────────────────────────────────────

async fn plan(planner: Planner<'_>, limits: Limits, promote: bool) -> Result<Value, Fail> {
    let chains = planner.chains(&limits).await?;
    let mut promoted = Vec::new();
    if promote {
        for chain in &chains {
            promoted.push(planner.promote(chain).await?);
        }
    }
    Ok(json!({
        "count": chains.len(),
        "promoted": promoted,
        "chains": chains.iter().map(Chain::to_json).collect::<Vec<_>>(),
    }))
}

fn phase(chain: &Chain) -> Result<&'static str, Fail> {
    let holds_secret = |step: &Step| step.node_kind == "Credential" || step.node_kind == "Secret";
    if chain.steps.iter().any(holds_secret) {
        return Ok("post-exploit");
    }
    let goal = string(&chain.crown_jewel, "lower")?.to_lowercase();
    if goal.contains("admin") || goal.contains("domain") {
        return Ok("post-exploit");
    }
    Ok("initial-access")
}

fn objective(priority: usize, chain: &Chain, score: f64) -> Result<Value, Fail> {
    let phase = phase(chain)?;
    let (entry, goal) = (text(&chain.entrypoint), text(&chain.crown_jewel));
    Ok(json!({
        "priority": priority,
        "phase": phase,
        "title": format!("Exploit chain {priority}: {entry} -> {goal}"),
        "description": chain.summary()?,
        "acceptance_criteria": [
            format!("Demonstrate path from {entry} to {goal}."),
            "Capture evidence for each hop (commands, outputs, and impacted asset IDs).",
            "Validate the highest-risk step with PoC evidence or explain why blocked.",
        ],
        "mitre": [],
        "opsec": "standard",
        "notes": {
            "chain_total_cost": chain.total_cost,
            "chain_score": score,
            "path": chain.labels(),
        },
    }))
}

/// Python `items[:top_k]`, where a negative count drops from the end.
fn slice_end(length: usize, top_k: i64) -> usize {
    let count = usize::try_from(top_k.unsigned_abs()).unwrap_or(usize::MAX);
    if top_k < 0 {
        length.saturating_sub(count)
    } else {
        length.min(count)
    }
}

async fn suggest(planner: Planner<'_>, mut limits: Limits) -> Result<Value, Fail> {
    let top_k = limits.top_k;
    limits.top_k = top_k.max(1);
    let chains = planner.chains(&limits).await?;
    if chains.is_empty() {
        return Ok(json!({"count": 0, "objectives": []}));
    }
    let mut ranked = Vec::new();
    for chain in chains {
        ranked.push((planner.score(&chain).await?, chain));
    }
    ranked.sort_by(|left, right| right.0.total_cmp(&left.0));
    ranked.truncate(slice_end(ranked.len(), top_k));
    let mut objectives = Vec::new();
    for (index, (_, chain)) in ranked.iter().enumerate() {
        let score = planner.score(chain).await?;
        objectives.push(objective(index + 1, chain, score)?);
    }
    Ok(json!({"count": objectives.len(), "objectives": objectives}))
}

fn chain_tool(
    store: &Store,
    name: &'static str,
    description: &str,
    parameters: &[(&str, Value)],
    suggests: bool,
) -> ToolRef {
    let store = store.clone();
    let parameters: Vec<_> = parameters
        .iter()
        .map(|(name, default)| (*name, Some(default.clone())))
        .collect();
    let top_k = if suggests { 5 } else { 10 };
    tool_fn(
        name,
        description,
        parameters_schema(&parameters),
        move |values, runtime: ToolRuntime| {
            let store = store.clone();
            async move {
                let args = Args::new(name, &values);
                let limits = Limits {
                    max_depth: args.integer("max_depth", 8)?,
                    max_cost: args.float("max_cost", 20.0)?,
                    top_k: args.integer("top_k", top_k)?,
                };
                let promote = !suggests && args.boolean("promote", false)?;
                let planner = Planner {
                    store: &store,
                    engagement: resolve_engagement(&runtime.state)?,
                };
                let reply = if suggests {
                    suggest(planner, limits).await?
                } else {
                    plan(planner, limits, promote).await?
                };
                Ok::<_, Fail>(Value::String(pretty(&reply)))
            }
        },
    )
    .into_ref()
}

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![
        chain_tool(
            store,
            "plan_attack_chains",
            r"Enumerate multi-hop exploit chains from entrypoints to crown jewels.

WHEN TO USE: After you've added ENTRYPOINT nodes (exposed public
surfaces) and CROWN_JEWEL nodes (bounty-worthy targets) and connected
vulns between them with ``enables``/``leaks``/``grants`` edges. The
planner walks the graph with Dijkstra and returns the cheapest
complete paths.

COST MODEL: lower is better. Critical vulns shrink cost (0.4x),
validated PoCs shrink further (0.5x), high edge weight grows it.

Args:
    max_depth: Max hops per chain (default 8).
    max_cost: Discard paths exceeding this total cost (default 20).
    top_k: Return the top-K cheapest chains (default 10).
    promote: If true, persist each computed chain as a ``chain`` node
        in the graph so future queries can reference it.

Returns:
    JSON list of chains with entrypoint, crown jewel, hop sequence,
    and total cost.",
            &[
                ("max_depth", json!(8)),
                ("max_cost", json!(20.0)),
                ("top_k", json!(10)),
                ("promote", json!(false)),
            ],
            false,
        ),
        chain_tool(
            store,
            "suggest_objectives_from_chains",
            r"Convert top-ranked attack chains into OPPLAN-ready objective drafts.

This does not mutate OPPLAN; it returns draft payloads for the
orchestrator's `commit_opplan` tool.",
            &[
                ("top_k", json!(5)),
                ("max_depth", json!(8)),
                ("max_cost", json!(20.0)),
            ],
            true,
        ),
    ]
}

/// Attack chain planning on the engagement graph. No role registers it.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn chain_planning_matches_recorded_python_calls() {
        assert_replays("kg_chains", tools_with_store).await;
        assert_runs_in_graph("kg_chains", tools_with_store).await;
    }

    /// Needs `DECEPTICON_NEO4J_*` for a disposable server with APOC.
    #[tokio::test]
    #[ignore = "needs a live Neo4j"]
    async fn live_plan_needs_costs_on_the_edges() {
        let store = neo4j_store();
        let engagement = format!("chains-{}", (now_seconds() * 1000.0) as u64);
        let state = json!({"engagement_name": engagement});
        let change = |graph: &mut crate::reporting::kg::KnowledgeGraph| {
            let entry = graph.put("Entrypoint", "Login", "e", json!({}));
            let vuln = graph.put(
                "Vulnerability",
                "SQLi",
                "v",
                json!({"severity": "critical"}),
            );
            let goal = graph.put("CrownJewel", "Billing DB", "c", json!({}));
            graph.link(&entry, &vuln, "HAS_VULN", 0.4);
            graph.link(&vuln, &goal, "ENABLES", 0.4);
            Ok(Value::Null)
        };
        super::super::kg_graph::transact(store.as_ref(), &state, Box::new(change))
            .await
            .unwrap();
        let limits = Limits {
            max_depth: 8,
            max_cost: 20.0,
            top_k: 10,
        };
        let planner = || Planner {
            store: &store,
            engagement: engagement.clone(),
        };
        // The ingesters never set `cost`, so Python finds nothing here either.
        assert!(planner().chains(&limits).await.unwrap().is_empty());
        let cost = "MATCH ()-[r]->() WHERE r.engagement = $engagement SET r.cost = 0.75";
        let params = json!({"engagement": engagement});
        let statement = Statement::new(cost.into(), params);
        store.write(vec![statement]).await.unwrap();
        let reply = plan(planner(), limits, false).await.unwrap();
        assert_eq!(reply["chains"][0]["total_cost"], 1.5);
        assert_eq!(reply["chains"][0]["steps"][0]["node_label"], "SQLi");
        assert_eq!(reply["chains"][0]["steps"][0]["node_id"], Value::Null);
    }
}
