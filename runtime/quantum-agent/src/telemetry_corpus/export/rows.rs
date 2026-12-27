//! Turns the flat rows of a query into ordered trajectories.

use std::collections::HashSet;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;

use crate::cli::argparse::float;
use crate::python_object::{Dict, Py};
use crate::python_tool::python_error;
use crate::telemetry_corpus::decimal_digit;

/// The columns of the query; the timestamp after them is not used.
const COLUMNS: [&str; 9] = [
    "session_id",
    "step",
    "role",
    "agent",
    "tool",
    "text",
    "args_text",
    "observation",
    "distinct_id",
];
/// Columns that a step only carries when they hold something.
const OPTIONAL: [&str; 5] = ["agent", "tool", "text", "args_text", "observation"];

#[derive(Default)]
pub(super) struct Seen(HashSet<Vec<String>>);

impl Seen {
    pub(super) fn is_new(&mut self, row: &Py) -> Result<bool, Fail> {
        Ok(self.0.insert(row.items()?.iter().map(Py::text).collect()))
    }
}

pub(in crate::telemetry_corpus) struct Trajectory {
    session_id: Py,
    install_id: Py,
    steps: Vec<(f64, Py)>,
}

impl Trajectory {
    pub(in crate::telemetry_corpus) fn len(&self) -> usize {
        self.steps.len()
    }

    pub(in crate::telemetry_corpus) fn to_py(&self) -> Py {
        let steps: Vec<Py> = self.steps.iter().map(|(_, step)| step.clone()).collect();
        crate::python_object::dict([
            ("session_id", self.session_id.clone()),
            ("install_id", self.install_id.clone()),
            ("steps", Py::List(steps)),
            ("n_steps", self.len().into()),
        ])
    }
}

/// One trajectory per install and engagement, sorted by the engagement, each
/// with its steps in order. Rows with an unreadable step sort like step 0.
pub(in crate::telemetry_corpus) fn group_trajectories(
    rows: &[Py],
) -> Result<Vec<Trajectory>, Fail> {
    let mut groups: IndexMap<(String, String), Trajectory> = IndexMap::new();
    for row in rows {
        let record: Dict = COLUMNS
            .iter()
            .map(|name| (*name).to_owned())
            .zip(row.items()?)
            .collect();
        let raw = |name: &str| record.get(name).cloned().unwrap_or(Py::None);
        let key = |name: &str| Some(raw(name)).filter(Py::truthy).map(|id| id.text());
        let group = groups
            .entry((
                key("distinct_id").unwrap_or_default(),
                key("session_id").unwrap_or_default(),
            ))
            .or_insert_with(|| Trajectory {
                session_id: raw("session_id"),
                install_id: raw("distinct_id"),
                steps: Vec::new(),
            });
        group.steps.push(step(&record)?);
    }
    let mut trajectories: Vec<Trajectory> = groups.into_values().collect();
    for trajectory in &mut trajectories {
        trajectory
            .steps
            .sort_by(|(left, _), (right, _)| left.total_cmp(right));
    }
    trajectories.sort_by_cached_key(|trajectory| trajectory.session_id.text());
    Ok(trajectories)
}

fn step(record: &Dict) -> Result<(f64, Py), Fail> {
    let number = whole(record.get("step").unwrap_or(&Py::None))?;
    let mut step = Dict::new();
    let shown = number.map_or(Py::None, |number| Py::Int(format!("{number:.0}")));
    step.insert("step".into(), shown);
    let role = record.get("role").cloned().unwrap_or(Py::None);
    step.insert("role".into(), role);
    for name in OPTIONAL {
        if let Some(value) = record.get(name)
            && *value != Py::None
            && !value.is("")
        {
            step.insert(name.into(), value.clone());
        }
    }
    Ok((number.unwrap_or(0.0), Py::Dict(step)))
}

fn ascii_digits(text: &str) -> String {
    let ascii = |ch| decimal_digit(ch).and_then(|digit| char::from_digit(digit, 10));
    text.chars().map(|ch| ascii(ch).unwrap_or(ch)).collect()
}

/// `int(float(value))`, or `None` where that is a `TypeError` or `ValueError`.
fn whole(value: &Py) -> Result<Option<f64>, Fail> {
    let number = match value {
        Py::Bool(flag) => f64::from(u8::from(*flag)),
        Py::Float(number) => *number,
        Py::Int(digits) => match digits.parse::<f64>() {
            Ok(number) if number.is_finite() => number,
            _ => {
                let message = "int too large to convert to float";
                return Err(python_error("OverflowError", message));
            }
        },
        Py::Str(text) => match float(&ascii_digits(text)) {
            Some(number) => number,
            None => return Ok(None),
        },
        Py::None | Py::List(_) | Py::Dict(_) => return Ok(None),
    };
    if number.is_infinite() {
        let message = "cannot convert float infinity to integer";
        return Err(python_error("OverflowError", message));
    }
    // Adding zero turns -0.0, which is no Python integer, into 0.0.
    Ok(Some(number)
        .filter(|number| !number.is_nan())
        .map(|number| number.trunc() + 0.0))
}
