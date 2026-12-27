//! Deterministic capability scorecards for held-out evaluations.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value};

use crate::python_file::{path_text, read_text};
use crate::python_json::loads;
use crate::python_text::splitlines;
use crate::python_tool::{python_error, strip};
use crate::python_value::{python_repr, round};
use crate::skill_audit::contracts::CapabilityLane;

const FIELDS: [&str; 6] = [
    "lane",
    "verified",
    "duration_seconds",
    "cost_usd",
    "root_cause_id",
    "visible_to_user",
];
const REQUIRED: [&str; 4] = ["duration_seconds", "lane", "verified", "visible_to_user"];

/// One completed capability evaluation, including rejected hypotheses.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluationRecord {
    pub lane: CapabilityLane,
    pub verified: bool,
    pub duration_seconds: f64,
    pub cost_usd: Option<f64>,
    pub root_cause_id: Option<String>,
    pub visible_to_user: bool,
}

/// Metrics that tell validated capability from the number of findings.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct LaneScorecard {
    pub lane: CapabilityLane,
    pub attempts: usize,
    pub validated: usize,
    pub validated_rate: f64,
    pub visible_validated: usize,
    pub visible_validated_rate: f64,
    pub unique_root_causes: usize,
    pub median_duration_seconds: f64,
    pub total_cost_usd: Option<f64>,
}

/// Python `statistics.median` of at least one number.
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        values[middle]
    } else {
        (values[middle - 1] + values[middle]) / 2.0
    }
}

/// Python `sum` of floats, which carries the rounding error along since 3.12.
fn sum(values: &[f64]) -> f64 {
    let (mut total, mut lost) = (0.0_f64, 0.0_f64);
    for value in values {
        let next = total + value;
        lost += if total.abs() >= value.abs() {
            (total - next) + value
        } else {
            (value - next) + total
        };
        total = next;
    }
    if lost.is_finite() {
        total + lost
    } else {
        total
    }
}

fn scorecard(lane: CapabilityLane, records: &[&EvaluationRecord]) -> LaneScorecard {
    let attempts = records.len();
    let verified = || records.iter().filter(|record| record.verified);
    let visible = verified().filter(|record| record.visible_to_user).count();
    let causes: HashSet<_> = verified()
        .filter_map(|record| record.root_cause_id.as_deref())
        .filter(|cause| !cause.is_empty())
        .collect();
    // A lane with one unknown cost has no known total.
    let costs: Option<Vec<_>> = records.iter().map(|record| record.cost_usd).collect();
    let durations = records.iter().map(|record| record.duration_seconds);
    LaneScorecard {
        lane,
        attempts,
        validated: verified().count(),
        validated_rate: verified().count() as f64 / attempts as f64,
        visible_validated: visible,
        visible_validated_rate: visible as f64 / attempts as f64,
        unique_root_causes: causes.len(),
        median_duration_seconds: median(durations.collect()),
        total_cost_usd: costs.map(|costs| round(sum(&costs), 6)),
    }
}

/// Sums up the records of each lane, in the order of the lane names.
pub fn build_scorecards(records: &[EvaluationRecord]) -> Result<Vec<LaneScorecard>, Fail> {
    let mut lanes: BTreeMap<&str, Vec<&EvaluationRecord>> = BTreeMap::new();
    for record in records {
        if record.duration_seconds < 0.0 {
            return Err(python_error(
                "ValueError",
                "duration_seconds must not be negative",
            ));
        }
        if record.cost_usd.is_some_and(|cost| cost < 0.0) {
            return Err(python_error("ValueError", "cost_usd must not be negative"));
        }
        lanes.entry(record.lane.as_str()).or_default().push(record);
    }
    Ok(lanes
        .into_values()
        .map(|records| scorecard(records[0].lane, &records))
        .collect())
}

fn check_fields(item: &Map<String, Value>) -> Result<(), String> {
    let mut unknown: Vec<_> = item
        .keys()
        .map(String::as_str)
        .filter(|name| !FIELDS.contains(name))
        .collect();
    unknown.sort_unstable();
    let missing: Vec<_> = REQUIRED
        .into_iter()
        .filter(|name| !item.contains_key(*name))
        .collect();
    if unknown.is_empty() && missing.is_empty() {
        return Ok(());
    }
    let (unknown, missing) = (python_repr(&unknown.into()), python_repr(&missing.into()));
    Err(format!(
        "unknown fields {unknown}; missing fields {missing}"
    ))
}

fn read_record(raw: &str) -> Result<EvaluationRecord, String> {
    let item = loads(raw).map_err(|_| "invalid JSON".to_owned())?;
    let item = item.as_object().ok_or("record must be an object")?;
    check_fields(item)?;
    let (Some(verified), Some(visible_to_user)) = (
        item["verified"].as_bool(),
        item["visible_to_user"].as_bool(),
    ) else {
        return Err("verification fields must be booleans".into());
    };
    let duration = item["duration_seconds"].as_f64();
    let duration_seconds = duration.ok_or("duration_seconds must be numeric")?;
    let cost_usd = match item.get("cost_usd") {
        None | Some(Value::Null) => None,
        Some(cost) => Some(cost.as_f64().ok_or("cost_usd must be numeric or null")?),
    };
    let root_cause_id = match item.get("root_cause_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(cause)) => Some(cause.clone()),
        Some(_) => return Err("root_cause_id must be a string or null".into()),
    };
    let lane = item["lane"].as_str().and_then(CapabilityLane::parse);
    Ok(EvaluationRecord {
        lane: lane.ok_or("unknown capability lane")?,
        verified,
        duration_seconds,
        cost_usd,
        root_cause_id,
        visible_to_user,
    })
}

/// Loads held-out evaluation records from JSONL and checks every field.
pub fn load_evaluation_records(path: &Path) -> Result<Vec<EvaluationRecord>, Fail> {
    let text = read_text(path)?;
    let mut records = Vec::new();
    for (index, raw) in splitlines(&text).into_iter().enumerate() {
        if strip(raw).is_empty() {
            continue;
        }
        let record = read_record(raw).map_err(|message| {
            let path = path_text(&path.to_string_lossy());
            python_error("ValueError", format!("{path}:{}: {message}", index + 1))
        })?;
        records.push(record);
    }
    Ok(records)
}
