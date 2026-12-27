//! A spending limit that warns on the way up and can pause a run instead of
//! stopping it. As in Python, no agent installs this; the live limit is
//! `BudgetMiddleware`.

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::python_value::round;

const WARNINGS: [f64; 3] = [0.70, 0.85, 0.95];
/// Sub-agents stop here, which leaves the rest for the root agent.
const SUBAGENT_CUTOFF: f64 = 0.90;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetPolicy {
    Stop,
    Pause,
}

impl BudgetPolicy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Pause => "pause",
        }
    }
}

/// What changed after some money was spent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpendReport {
    pub spent: f64,
    pub remaining: f64,
    /// The highest warning reached for the first time, and its share.
    pub warning: Option<(String, f64)>,
    /// `paused` or `stopped`, and the message for it.
    pub action: Option<(&'static str, &'static str)>,
    pub subagent_cutoff: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Admission {
    Proceed {
        utilization: f64,
    },
    Paused {
        policy: BudgetPolicy,
    },
    Refused {
        reason: &'static str,
        utilization: f64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    pub new_max: f64,
    pub spent: f64,
    pub remaining: f64,
    pub resumed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BudgetStatus {
    pub max_budget: f64,
    pub spent: f64,
    pub remaining: f64,
    pub utilization: f64,
    pub policy: BudgetPolicy,
    pub paused: bool,
    pub warnings_sent: Vec<f64>,
}

#[derive(Debug, Default)]
struct Ledger {
    max_budget: f64,
    spent: f64,
    paused: bool,
    warned: [bool; WARNINGS.len()],
}

impl Ledger {
    fn remaining(&self) -> f64 {
        if self.max_budget > 0.0 {
            (self.max_budget - self.spent).max(0.0)
        } else {
            f64::INFINITY
        }
    }

    fn utilization(&self) -> f64 {
        if self.max_budget > 0.0 {
            self.spent / self.max_budget
        } else {
            0.0
        }
    }

    fn warn(&mut self, used: f64) -> Option<(String, f64)> {
        let mut warning = None;
        for (threshold, warned) in WARNINGS.into_iter().zip(&mut self.warned) {
            if used >= threshold && !*warned {
                *warned = true;
                warning = Some((
                    format!(
                        "Budget {}% used ({:.2}/{:.2})",
                        (threshold * 100.0) as u32,
                        self.spent,
                        self.max_budget
                    ),
                    threshold,
                ));
            }
        }
        warning
    }
}

/// The spending of one run. A limit of zero or less means no limit.
#[derive(Debug)]
pub struct BudgetPauseManager {
    policy: BudgetPolicy,
    ledger: Mutex<Ledger>,
}

impl BudgetPauseManager {
    pub fn new(max_budget: f64, policy: BudgetPolicy) -> Self {
        Self {
            policy,
            ledger: Mutex::new(Ledger {
                max_budget,
                ..Ledger::default()
            }),
        }
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn record_spend(&self, amount: f64) -> SpendReport {
        let mut ledger = self.ledger();
        ledger.spent += amount;
        let mut report = SpendReport {
            spent: ledger.spent,
            remaining: ledger.remaining(),
            ..SpendReport::default()
        };
        if ledger.max_budget <= 0.0 {
            return report;
        }
        let used = ledger.utilization();
        report.warning = ledger.warn(used);
        if used >= 1.0 {
            report.action = Some(match self.policy {
                BudgetPolicy::Pause => {
                    ledger.paused = true;
                    (
                        "paused",
                        "Budget limit reached. Execution paused. Use extend_budget() to resume.",
                    )
                }
                BudgetPolicy::Stop => ("stopped", "Budget limit reached. Execution stopped."),
            });
        }
        if used >= SUBAGENT_CUTOFF {
            report.subagent_cutoff =
                Some("Sub-agents should stop. Reserve remaining budget for root wind-down.");
        }
        report
    }

    /// Whether an agent may make its next model call.
    pub fn check_can_proceed(&self, is_root: bool) -> Admission {
        let ledger = self.ledger();
        let utilization = ledger.utilization();
        if ledger.paused {
            Admission::Paused {
                policy: self.policy,
            }
        } else if !is_root && utilization >= SUBAGENT_CUTOFF {
            Admission::Refused {
                reason: "subagent_budget_cutoff",
                utilization,
            }
        } else if utilization >= 1.0 {
            Admission::Refused {
                reason: "budget_exceeded",
                utilization,
            }
        } else {
            Admission::Proceed { utilization }
        }
    }

    /// Raises the limit and resumes a paused run.
    pub fn extend_budget(&self, additional: f64) -> Extension {
        let mut ledger = self.ledger();
        ledger.max_budget += additional;
        let resumed = std::mem::take(&mut ledger.paused);
        Extension {
            new_max: ledger.max_budget,
            spent: ledger.spent,
            remaining: ledger.remaining(),
            resumed,
        }
    }

    pub fn pause(&self) {
        self.ledger().paused = true;
    }

    pub fn resume(&self) {
        self.ledger().paused = false;
    }

    pub fn status(&self) -> BudgetStatus {
        let ledger = self.ledger();
        let warned = WARNINGS.into_iter().zip(ledger.warned);
        BudgetStatus {
            max_budget: ledger.max_budget,
            spent: ledger.spent,
            remaining: ledger.remaining(),
            utilization: round(ledger.utilization(), 4),
            policy: self.policy,
            paused: ledger.paused,
            warnings_sent: warned
                .filter(|(_, sent)| *sent)
                .map(|(share, _)| share)
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::research::recon_replay::each_unit;

    fn money(amount: f64) -> Value {
        if amount.is_infinite() {
            json!("inf")
        } else {
            json!(amount)
        }
    }

    fn spend(report: SpendReport) -> Value {
        let mut reply = json!({"spent": report.spent, "remaining": money(report.remaining)});
        if let Some((text, level)) = report.warning {
            reply["warning"] = json!(text);
            reply["warning_level"] = json!(level);
        }
        if let Some((action, message)) = report.action {
            reply["action"] = json!(action);
            reply["message"] = json!(message);
        }
        if let Some(message) = report.subagent_cutoff {
            reply["subagent_cutoff"] = json!(true);
            reply["subagent_message"] = json!(message);
        }
        reply
    }

    fn admission(admission: Admission) -> Value {
        match admission {
            Admission::Proceed { utilization } => {
                json!({"can_proceed": true, "utilization": utilization})
            }
            Admission::Paused { policy } => {
                json!({"can_proceed": false, "reason": "budget_paused", "policy": policy.name()})
            }
            Admission::Refused {
                reason,
                utilization,
            } => json!({"can_proceed": false, "reason": reason, "utilization": utilization}),
        }
    }

    fn step(budget: &BudgetPauseManager, step: &Value) -> Value {
        match step[0].as_str().unwrap() {
            "spend" => spend(budget.record_spend(step[1].as_f64().unwrap())),
            "check" => admission(budget.check_can_proceed(step[1].as_bool().unwrap())),
            "extend" => {
                let done = budget.extend_budget(step[1].as_f64().unwrap());
                json!({
                    "extended": true, "new_max": done.new_max, "spent": done.spent,
                    "remaining": money(done.remaining), "resumed": done.resumed,
                })
            }
            "pause" => {
                budget.pause();
                Value::Null
            }
            "resume" => {
                budget.resume();
                Value::Null
            }
            "status" => {
                let status = budget.status();
                json!({
                    "max_budget": status.max_budget, "spent": status.spent,
                    "remaining": money(status.remaining), "utilization": status.utilization,
                    "policy": status.policy.name(), "paused": status.paused,
                    "warnings_sent": status.warnings_sent,
                })
            }
            other => panic!("{other}"),
        }
    }

    #[test]
    fn budgets_match_recorded_python_calls() {
        let units = include_str!("../../fixtures/parity-units/internals_middleware.json");
        each_unit(units, "budget_pause", |args, expected| {
            let policy = match args[1].as_str().unwrap() {
                "pause" => BudgetPolicy::Pause,
                _ => BudgetPolicy::Stop,
            };
            let budget = BudgetPauseManager::new(args[0].as_f64().unwrap(), policy);
            let steps = args[2].as_array().unwrap();
            let actual: Value = steps.iter().map(|call| step(&budget, call)).collect();
            assert_eq!(actual, *expected, "{args:?}");
        });
    }
}
