//! Offline retrieval metrics of the Skillogy service over a labelled dataset.

pub mod cli;
mod dataset;

use std::collections::BTreeSet;
use std::future::Future;
use std::time::Instant;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

pub use dataset::{EvaluationCase, EvaluationSuite, validate_dataset_paths};

use super::{Raised, SkillogyClient, bad_request, object};
use crate::python_object::{Py, codec, dict};
use crate::python_tool::{python_error, truthy, type_name};

const HITS: usize = 10;

/// What came back for one case.
#[derive(Clone, Debug, PartialEq)]
pub struct CaseResult {
    pub id: String,
    pub returned_paths: Vec<String>,
    pub predicted_abstention: bool,
    pub forbidden_at_3: bool,
    pub latency_ms: f64,
    pub loaded_skill_bytes: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EvaluationMetrics {
    pub recall_at_1: f64,
    pub recall_at_3: f64,
    pub recall_at_10: f64,
    pub abstention_precision: f64,
    pub abstention_recall: f64,
    pub forbidden_at_3_rate: f64,
    pub p95_latency_ms: f64,
    pub loaded_skill_bytes: usize,
    pub estimated_loaded_tokens: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EvaluationReport {
    pub source_revision: String,
    pub metrics: EvaluationMetrics,
    pub cases: Vec<CaseResult>,
}

/// The retrieval service under test.
pub trait EvaluationBackend: Sync {
    /// The skills found for `query`, best first.
    fn find_skill(
        &self,
        query: &str,
        limit: usize,
        allowed: &[String],
    ) -> impl Future<Output = Result<Vec<Value>, Fail>> + Send;

    /// The properties of the skill at `path`, if there is one.
    fn load_skill(
        &self,
        path: &str,
        allowed: &[String],
    ) -> impl Future<Output = Result<Option<Map<String, Value>>, Fail>> + Send;
}

impl From<Raised> for Fail {
    fn from(Raised(kind, message): Raised) -> Self {
        python_error(kind, message)
    }
}

impl EvaluationBackend for SkillogyClient {
    async fn find_skill(
        &self,
        query: &str,
        limit: usize,
        allowed: &[String],
    ) -> Result<Vec<Value>, Fail> {
        let payload = json!({"limit": limit, "query": query, "allowed_path_prefixes": allowed});
        let hits = self.list("/v1/skills:find", &payload, "hits").await;
        Ok(hits.map_err(bad_request)?)
    }

    async fn load_skill(
        &self,
        path: &str,
        allowed: &[String],
    ) -> Result<Option<Map<String, Value>>, Fail> {
        let payload = json!({"name_or_path": path, "allowed_path_prefixes": allowed});
        let Some(reply) = self.post("/v1/skills:load", &payload).await? else {
            return Ok(None);
        };
        match reply.get("props").filter(|props| truthy(props)) {
            None => Ok(Some(Map::new())),
            Some(Value::Object(props)) => Ok(Some(props.clone())),
            Some(other) => Err(python_error(
                "TypeError",
                format!("'{}' object is not a mapping", type_name(other)),
            )),
        }
    }
}

/// Runs every case, one after the other.
pub async fn evaluate_suite(
    backend: &impl EvaluationBackend,
    suite: &EvaluationSuite,
    source_revision: &str,
) -> Result<EvaluationReport, Fail> {
    let mut results = Vec::with_capacity(suite.cases.len());
    for case in &suite.cases {
        results.push(evaluate_case(backend, case).await?);
    }
    Ok(EvaluationReport {
        source_revision: source_revision.to_owned(),
        metrics: metrics(&suite.cases, &results),
        cases: results,
    })
}

async fn evaluate_case(
    backend: &impl EvaluationBackend,
    case: &EvaluationCase,
) -> Result<CaseResult, Fail> {
    let allowed = &case.allowed_path_prefixes;
    let start = Instant::now();
    let hits = backend.find_skill(&case.query, HITS, allowed).await?;
    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
    let paths = hits.iter().map(hit_path).collect::<Result<Vec<_>, _>>()?;
    let in_scope = |path: &String| !path.is_empty() && case.allows(path);
    if !paths.iter().all(in_scope) {
        let message = format!(
            "case {}: backend returned invalid or out-of-scope path",
            case.id
        );
        return Err(python_error("ValueError", message));
    }
    let first = match paths.first() {
        Some(path) => backend.load_skill(path, allowed).await?,
        None => None,
    };
    let body = first.as_ref().and_then(|skill| skill.get("body")?.as_str());
    let top = &paths[..paths.len().min(3)];
    Ok(CaseResult {
        id: case.id.clone(),
        predicted_abstention: paths.is_empty(),
        forbidden_at_3: top.iter().any(|path| case.forbidden_paths.contains(path)),
        latency_ms,
        loaded_skill_bytes: body.map_or(0, str::len),
        returned_paths: paths,
    })
}

fn hit_path(hit: &Value) -> Result<String, Fail> {
    let path = object(hit)?.get("path").and_then(Value::as_str);
    Ok(path.unwrap_or_default().to_owned())
}

fn metrics(cases: &[EvaluationCase], results: &[CaseResult]) -> EvaluationMetrics {
    let pairs = || cases.iter().zip(results);
    let positives: Vec<_> = pairs().filter(|(case, _)| !case.abstain).collect();
    let share = |matching: usize, all: usize| {
        if all == 0 {
            0.0
        } else {
            matching as f64 / all as f64
        }
    };
    let recall_at = |rank: usize| {
        let found = |(case, result): &&(&EvaluationCase, &CaseResult)| {
            let mut top = result.returned_paths.iter().take(rank);
            top.any(|path| case.expected_paths.contains(path))
        };
        share(positives.iter().filter(found).count(), positives.len())
    };
    let predicted = results.iter().filter(|result| result.predicted_abstention);
    let abstained = pairs().filter(|(case, result)| case.abstain && result.predicted_abstention);
    let abstained = abstained.count();
    let polluted = positives.iter().filter(|(_, result)| result.forbidden_at_3);
    let bytes = results.iter().map(|result| result.loaded_skill_bytes).sum();
    EvaluationMetrics {
        recall_at_1: recall_at(1),
        recall_at_3: recall_at(3),
        recall_at_10: recall_at(10),
        abstention_precision: share(abstained, predicted.count()),
        abstention_recall: share(abstained, cases.len() - positives.len()),
        forbidden_at_3_rate: share(polluted.count(), positives.len()),
        p95_latency_ms: percentile_95(results.iter().map(|result| result.latency_ms).collect()),
        loaded_skill_bytes: bytes,
        estimated_loaded_tokens: bytes.div_ceil(4),
    }
}

fn percentile_95(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let rank = (values.len() as f64 * 0.95).ceil() as usize;
    values[rank - 1]
}

impl EvaluationReport {
    /// The report as indented JSON.
    pub fn to_json(&self) -> String {
        let metrics = &self.metrics;
        let cases = self.cases.iter().map(|case| {
            dict([
                ("id", case.id.as_str().into()),
                ("returned_paths", case.returned_paths.clone().into()),
                ("predicted_abstention", case.predicted_abstention.into()),
                ("forbidden_at_3", case.forbidden_at_3.into()),
                ("latency_ms", case.latency_ms.into()),
                ("loaded_skill_bytes", case.loaded_skill_bytes.into()),
            ])
        });
        codec::pretty(&dict([
            ("dataset_version", 1_usize.into()),
            ("source_revision", self.source_revision.as_str().into()),
            (
                "metrics",
                dict([
                    ("recall_at_1", metrics.recall_at_1.into()),
                    ("recall_at_3", metrics.recall_at_3.into()),
                    ("recall_at_10", metrics.recall_at_10.into()),
                    ("abstention_precision", metrics.abstention_precision.into()),
                    ("abstention_recall", metrics.abstention_recall.into()),
                    ("forbidden_at_3_rate", metrics.forbidden_at_3_rate.into()),
                    ("p95_latency_ms", metrics.p95_latency_ms.into()),
                    ("loaded_skill_bytes", metrics.loaded_skill_bytes.into()),
                    (
                        "estimated_loaded_tokens",
                        metrics.estimated_loaded_tokens.into(),
                    ),
                ]),
            ),
            ("cases", Py::List(cases.collect())),
        ]))
    }
}

/// `items` without repetitions.
fn distinct(items: &[String]) -> BTreeSet<&String> {
    items.iter().collect()
}

#[cfg(test)]
mod tests;
