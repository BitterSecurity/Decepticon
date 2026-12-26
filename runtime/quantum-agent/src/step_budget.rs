//! Per-turn model-call budget from Decepticon's StepBudgetMiddleware.

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::{Fail, messages};
use serde_json::{Value, json};

pub const DEFAULT_STEPS: usize = 2000;
pub const RECURSION_MARGIN: usize = 50;
const PLANNING_STEPS: usize = 200;

/// LangGraph `recursion_limit` for a step budget.
///
/// `hooks` is `(per_model, per_run)` counted from a compiled graph. Without
/// hooks the limit is the wrap-up margin only. With hooks the cap is sized
/// from the supersteps one model call consumes.
pub fn effective_recursion_limit(budget: usize, hooks: Option<(usize, usize)>) -> usize {
    let Some((per_model, per_run)) = hooks else {
        return budget.saturating_add(RECURSION_MARGIN);
    };
    let scaled = budget
        .saturating_mul(per_model.saturating_add(2))
        .div_ceil(2)
        .saturating_add(per_run);
    scaled.saturating_add(RECURSION_MARGIN.max(per_model.saturating_mul(2).saturating_add(1)))
}

/// Count compiled hook nodes. The hook is the suffix after the last `.`.
pub fn hook_node_counts<'a, I>(names: I) -> (usize, usize)
where
    I: IntoIterator<Item = &'a str>,
{
    let mut per_model = 0;
    let mut per_run = 0;
    for name in names {
        match name.rsplit('.').next().unwrap_or(name) {
            "before_model" | "after_model" => per_model += 1,
            "before_agent" | "after_agent" => per_run += 1,
            _ => {}
        }
    }
    (per_model, per_run)
}

/// Step budget compiled into `graph_id`. Intake has no step budget.
pub fn compiled_step_budget(graph_id: &str, coordinator: usize) -> Option<usize> {
    match graph_id {
        "decepticon" => Some(coordinator),
        "soundwave" | "autohunt" => Some(PLANNING_STEPS),
        other => crate::roles::default_step_budget(other),
    }
}

pub fn configured_steps(raw: Option<&str>) -> usize {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return DEFAULT_STEPS;
    };
    match raw.parse::<i64>() {
        Ok(steps) => steps.max(25) as usize,
        Err(_) => DEFAULT_STEPS,
    }
}

#[derive(Clone, Debug)]
pub struct StepBudgetMiddleware {
    total: usize,
    warn_at: f64,
}

impl StepBudgetMiddleware {
    pub fn new(total: usize, warn_at: f64) -> Result<Self, String> {
        if total == 0 {
            return Err("total_steps must be positive".to_owned());
        }
        Ok(Self { total, warn_at })
    }

    fn budget_state(
        &self,
        messages: &[Value],
        graph_position: Option<(i64, i64, i64)>,
    ) -> Option<(String, bool)> {
        let turn_start = messages
            .iter()
            .rposition(|message| messages::msg_type(message) == "human")
            .unwrap_or(0);
        let steps = messages.len() - turn_start;
        if steps >= self.total {
            return Some((
                format!(
                    "[step budget] HARD STOP REACHED — {steps} of {} steps. Do not call any more tools. Return your final answer now with the findings and uncertainty collected so far.",
                    self.total
                ),
                true,
            ));
        }
        if let Some((step, stop, recursion_limit)) = graph_position
            && stop > 0
        {
            let remaining = stop.saturating_sub(step);
            let runway = (recursion_limit / 4).clamp(4, RECURSION_MARGIN as i64);
            if remaining <= runway {
                return Some((
                    format!(
                        "[step budget] Graph recursion limit is {remaining} supersteps away. Do not call any more tools. Return your final answer now with the findings and uncertainty collected so far."
                    ),
                    true,
                ));
            }
            let usable = (recursion_limit - runway).max(1);
            let warn_at = runway as f64 + usable as f64 * (1.0 - self.warn_at);
            if remaining as f64 <= warn_at {
                return Some((
                    format!(
                        "[step budget] {remaining} graph supersteps remain of {recursion_limit} — approaching the hard stop. Conclude the current line of work and move to delivering your result."
                    ),
                    false,
                ));
            }
        }
        if (steps as f64) >= (self.total as f64 * self.warn_at) {
            return Some((
                format!(
                    "[step budget] {steps} of {} steps used — approaching the hard stop. Conclude the current line of work and move to delivering your result.",
                    self.total
                ),
                false,
            ));
        }
        None
    }
}

impl Middleware for StepBudgetMiddleware {
    fn name(&self) -> String {
        "StepBudgetMiddleware".into()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut req: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        let messages = req
            .state
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let info = req.ctx.info();
        // `stop` is absolute after checkpoint resume, so scale the small-run
        // runway from the configured limit rather than from that stop index.
        let graph_position = req.ctx.env().and_then(|env| {
            (info.stop > 0 && env.recursion_limit > 0).then_some((
                info.step,
                info.stop,
                env.recursion_limit,
            ))
        });
        if let Some((note, hard_stop)) = self.budget_state(messages, graph_position) {
            std::sync::Arc::make_mut(&mut req.messages).push(messages::system(&note));
            if hard_stop {
                req.tools.clear();
                req.tool_choice = Some(json!("none"));
            }
        }
        next.run(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{ChatModel, Input, RunOpts, Saver, invoke_v2, tool_fn};
    use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
    use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

    struct CapturedCall {
        tools: usize,
        tool_choice: Option<Value>,
        graph_note: bool,
        remain_warn: bool,
    }

    struct HeadroomModel(Arc<Mutex<Vec<CapturedCall>>>);

    impl ChatModel for HeadroomModel {
        fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
            let mut calls = self.0.lock().expect("calls");
            let sequence = calls.len() + 1;
            let tools = request.tools.len();
            calls.push(CapturedCall {
                tools,
                tool_choice: request.bind_kwargs.get("tool_choice").cloned(),
                graph_note: request.messages.iter().any(|message| {
                    messages::content_text(message).contains("Graph recursion limit")
                }),
                remain_warn: request.messages.iter().any(|message| {
                    messages::content_text(message).contains("graph supersteps remain")
                }),
            });
            Box::pin(async move {
                if tools == 0 {
                    Ok(messages::ai("final answer", None, &[]))
                } else {
                    Ok(messages::ai(
                        "",
                        None,
                        &[messages::ToolCall::new(
                            "ping",
                            json!({}),
                            &format!("ping-{sequence}"),
                        )],
                    ))
                }
            })
        }
    }

    #[test]
    fn mirrors_python_configuration_defaults_and_floor() {
        assert_eq!(configured_steps(None), 2000);
        assert_eq!(configured_steps(Some("bad")), 2000);
        assert_eq!(configured_steps(Some(" 24 ")), 25);
        assert_eq!(configured_steps(Some("-1")), 25);
        assert_eq!(configured_steps(Some(" 80 ")), 80);
        assert_eq!(effective_recursion_limit(80, None), 130);
        assert_eq!(
            hook_node_counts([
                "TimeWindowMiddleware.before_model",
                "SearchCheckpointMiddleware.after_model",
                "WorkflowMiddleware.before_agent",
                "model",
                "tools",
            ]),
            (2, 1)
        );
        // ceil(2000 * 6 / 2) + 5 + max(50, 9) sizes a 2000-step graph with hooks (4, 5).
        assert_eq!(effective_recursion_limit(2000, Some((4, 5))), 6055);
        // ceil(1000 * 4 / 2) + 5 + max(50, 5) sizes a 1000-step graph with hooks (2, 5).
        assert_eq!(effective_recursion_limit(1000, Some((2, 5))), 2055);
        assert_eq!(effective_recursion_limit(2000, Some((0, 0))), 2050);
        assert_eq!(compiled_step_budget("decepticon", 80), Some(80));
        assert_eq!(compiled_step_budget("recon", 2000), Some(1000));
        assert_eq!(compiled_step_budget("soundwave", 2000), Some(200));
        assert_eq!(compiled_step_budget("autohunt", 2000), Some(200));
        assert_eq!(compiled_step_budget("finding_reporter", 2000), Some(150));
        assert_eq!(compiled_step_budget("decepticon_intake", 2000), None);
        assert!(StepBudgetMiddleware::new(0, 0.8).is_err());
    }

    #[test]
    fn resets_at_latest_human_message_and_keeps_interrupt_continuations() {
        let budget = StepBudgetMiddleware::new(4, 0.8).unwrap();
        let old = vec![messages::human("old", None); 10];
        let mut current = old.clone();
        current.push(messages::human("new", None));
        assert!(budget.budget_state(&current, None).is_none());
        current.extend([
            messages::ai("thinking", None, &[]),
            messages::tool("result", "id", None),
        ]);
        assert!(budget.budget_state(&current, None).is_none());
        current.push(messages::ai("continuing", None, &[]));
        let (note, stop) = budget.budget_state(&current, None).unwrap();
        assert!(stop);
        assert!(note.contains("4 of 4 steps"));
    }

    #[test]
    fn warns_before_enforcing_the_final_answer() {
        let budget = StepBudgetMiddleware::new(100, 0.8).unwrap();
        let messages = vec![messages::ai("round", None, &[]); 85];
        let (note, stop) = budget.budget_state(&messages, None).unwrap();
        assert!(!stop);
        assert!(note.contains("85 of 100 steps"));
        let short = vec![messages::ai("round", None, &[]); 10];
        assert!(budget.budget_state(&short, None).is_none());
    }

    #[test]
    fn remaining_supersteps_warn_before_hard_stop() {
        let budget = StepBudgetMiddleware::new(1000, 0.8).unwrap();
        let messages = vec![messages::ai("round", None, &[]); 5];
        assert!(
            budget
                .budget_state(&messages, Some((119, 200, 200)))
                .is_none()
        );
        let (note, stop) = budget
            .budget_state(&messages, Some((121, 200, 200)))
            .unwrap();
        assert!(!stop);
        assert!(note.contains("79 graph supersteps remain of 200"));
        let (note, stop) = budget
            .budget_state(&messages, Some((150, 200, 200)))
            .unwrap();
        assert!(stop);
        assert!(note.contains("50 supersteps"));
    }

    #[test]
    fn graph_headroom_forces_final_answer_before_message_budget() {
        let budget = StepBudgetMiddleware::new(1000, 0.8).unwrap();
        let messages = vec![messages::ai("round", None, &[]); 250];

        assert!(
            budget
                .budget_state(&messages, Some((800, 1051, 1050)))
                .is_none()
        );
        let (warn, stop) = budget
            .budget_state(&messages, Some((1000, 1051, 1050)))
            .unwrap();
        assert!(!stop);
        assert!(warn.contains("51 graph supersteps remain of 1050"));
        let (note, stop) = budget
            .budget_state(&messages, Some((1001, 1051, 1050)))
            .unwrap();
        assert!(stop);
        assert!(note.contains("50 supersteps"));
        let (_, stop) = budget
            .budget_state(&messages, Some((1051, 1051, 1050)))
            .unwrap();
        assert!(stop);
    }

    #[test]
    fn small_recursion_limit_allows_work_before_preserving_final_answer() {
        let budget = StepBudgetMiddleware::new(1000, 0.8).unwrap();
        let messages = vec![messages::human("bounded work", None)];
        assert!(budget.budget_state(&messages, Some((1, 12, 12))).is_none());
        assert!(
            budget
                .budget_state(&messages, Some((101, 113, 12)))
                .is_none()
        );
        let (note, stop) = budget.budget_state(&messages, Some((8, 12, 12))).unwrap();
        assert!(stop);
        assert!(note.contains("4 supersteps"));
    }

    #[test]
    fn message_budget_still_forces_final_answer_with_graph_headroom() {
        let budget = StepBudgetMiddleware::new(4, 0.8).unwrap();
        let messages = vec![messages::ai("round", None, &[]); 4];
        let (note, stop) = budget
            .budget_state(&messages, Some((500, 1000, 1000)))
            .unwrap();
        assert!(stop);
        assert!(note.contains("4 of 4 steps"));
    }

    #[tokio::test]
    async fn harness_graph_reaches_final_answer_before_superstep_limit() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let tool = tool_fn(
            "ping",
            "Return pong.",
            json!({"type":"object"}),
            |_, _| async { Ok::<_, Fail>("pong") },
        )
        .into_ref();
        let graph = Arc::new(
            create_quantum_agent(
                Arc::new(HeadroomModel(calls.clone())),
                AgentOpts {
                    tools: vec![tool],
                    middleware: vec![Arc::new(StepBudgetMiddleware::new(1000, 0.8).unwrap())],
                    ..Default::default()
                },
            )
            .expect("graph"),
        );
        let saver = Saver::memory();
        let output = invoke_v2(
            &graph,
            &saver,
            "graph-headroom",
            Input::Value(json!({"messages":[messages::human("start", None)]})),
            &RunOpts {
                recursion_limit: 60,
                ..Default::default()
            },
        )
        .await
        .expect("graph finishes before recursion limit");

        let prior_calls = {
            let recorded = calls.lock().expect("calls");
            assert!(recorded.iter().any(|call| call.tools > 0));
            assert!(
                recorded
                    .iter()
                    .any(|call| call.remain_warn && call.tools > 0 && !call.graph_note)
            );
            let final_call = recorded.last().expect("final call");
            assert_eq!(final_call.tools, 0);
            assert_eq!(final_call.tool_choice, None);
            assert!(final_call.graph_note);
            recorded.len()
        };
        assert!(output.value.to_string().contains("final answer"));

        // A new turn reuses the saved graph thread. Its absolute stop advances,
        // while the runway must still scale with this invocation's limit.
        let resumed = invoke_v2(
            &graph,
            &saver,
            "graph-headroom",
            Input::Value(json!({"messages":[messages::human("follow up", None)]})),
            &RunOpts {
                recursion_limit: 12,
                ..Default::default()
            },
        )
        .await
        .expect("checkpointed follow-up finishes before recursion limit");
        let recorded = calls.lock().expect("calls");
        let follow_up = &recorded[prior_calls..];
        assert!(follow_up.iter().any(|call| call.tools > 0));
        assert_eq!(follow_up.last().expect("follow-up final call").tools, 0);
        assert!(resumed.value.to_string().contains("final answer"));
    }
}
