//! RoE execution windows: pause resumable runs, end runs without a checkpointer.

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{Fail, NodeCtx, StateKey, messages};
use serde_json::{Map, Value, json};

use crate::roe::{Decision, RoeFile, Windows, isoformat};

const STOP_KEY: &str = "decepticon_time_window_stop";
const PAUSE_KIND: &str = "decepticon.time_window";

/// The windows to keep to, or `None` when a RoE file exists but cannot be read.
/// Then its restrictions are unknown and no time is allowed. A run without a
/// RoE file or machine block has no windows.
fn load_windows(workspace: Option<&str>) -> Option<Windows> {
    let Some(workspace) = workspace else {
        return Some(Windows::default());
    };
    match RoeFile::read(&Path::new(workspace).join("plan/roe.json")) {
        RoeFile::Absent => Some(Windows::default()),
        RoeFile::Malformed => None,
        RoeFile::Rules(rules) => Some(rules.windows),
    }
}

/// The refusal at `now` and the next time that is allowed, if work must stop.
fn refusal(
    windows: Option<&Windows>,
    now: DateTime<Utc>,
) -> Option<(Decision, Option<DateTime<Utc>>)> {
    let Some(windows) = windows else {
        return Some((Decision::unconfigured(), None));
    };
    let decision = windows.evaluate(now);
    (!decision.allow).then(|| (decision, windows.next_allowed_at(now)))
}

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct TimeWindowMiddleware {
    clock: Clock,
    pause: Option<bool>,
}

impl Default for TimeWindowMiddleware {
    fn default() -> Self {
        Self {
            clock: Arc::new(Utc::now),
            pause: None,
        }
    }
}

impl TimeWindowMiddleware {
    #[cfg(test)]
    fn with_clock(clock: Clock, pause: Option<bool>) -> Self {
        Self { clock, pause }
    }

    fn check(
        &self,
        state: &Map<String, Value>,
        ctx: &NodeCtx,
        phase: &str,
    ) -> Result<HookOut, Fail> {
        let workspace = state.get("workspace_path").and_then(Value::as_str);
        let windows = load_windows(workspace);
        loop {
            let now = (self.clock)();
            let Some((decision, resume_at)) = refusal(windows.as_ref(), now) else {
                return Ok(None);
            };
            let resume_at = resume_at.map(|when| isoformat(&when));
            let details = json!({
                "kind": PAUSE_KIND,
                "phase": phase,
                "code": decision.code,
                "detail": decision.detail,
                "resume_at": resume_at,
                "workspace_path": workspace,
            });
            let pause = self
                .pause
                .unwrap_or_else(|| ctx.env().is_some_and(|env| !env.saver.is_null()));
            if pause && resume_at.is_some() {
                ctx.interrupt(details)?;
                continue;
            }
            let when = if phase == "start" {
                "before it started"
            } else {
                "during execution"
            };
            let resume = resume_at.map_or_else(
                || " No future authorized window is configured.".to_string(),
                |at| format!(" The window next opens at {at}."),
            );
            let text = format!(
                "[TIME_WINDOW] Run stopped {when}: {}. {}.{resume}",
                decision.code, decision.detail
            );
            let mut message = messages::ai(text, None, &[]);
            message["additional_kwargs"] = json!({(STOP_KEY): details});
            return Ok(Some(vec![
                ("jump_to".into(), json!("end")),
                ("messages".into(), json!([message])),
            ]));
        }
    }
}

impl Middleware for TimeWindowMiddleware {
    fn name(&self) -> String {
        "TimeWindowMiddleware".into()
    }
    fn channels(&self) -> Vec<(String, StateKey)> {
        crate::engagement::EngagementContextMiddleware.channels()
    }
    fn has_before_agent(&self) -> bool {
        true
    }
    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { self.check(state, ctx, "start") })
    }
    fn has_before_model(&self) -> bool {
        true
    }
    fn before_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { self.check(state, ctx, "running") })
    }
    fn can_jump_to(&self, hook: &str) -> Vec<&'static str> {
        if hook == "before_agent" || hook == "before_model" {
            vec!["end"]
        } else {
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{GenericFakeChatModel, Input, RunOpts, Saver, invoke_v2};
    use std::sync::Mutex;

    #[test]
    fn blackout_wins_and_next_allowed_uses_end_boundary() {
        let now = Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .single()
            .unwrap();
        let windows = Windows {
            authorized: vec![(
                now - chrono::Duration::hours(1),
                now + chrono::Duration::hours(2),
            )],
            blackout: vec![(
                now - chrono::Duration::minutes(5),
                now + chrono::Duration::minutes(5),
            )],
        };
        let (decision, resume_at) = refusal(Some(&windows), now).unwrap();
        assert_eq!(decision.code, "BLACKOUT_WINDOW");
        assert_eq!(resume_at, Some(now + chrono::Duration::minutes(5)));
    }

    #[test]
    fn reads_authorized_windows_from_roe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("plan")).unwrap();
        std::fs::write(dir.path().join("plan/roe.json"), r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00+00:00","2026-11-12T14:00:00+00:00"]]}}"#).unwrap();
        let windows = load_windows(dir.path().to_str());
        let now = Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .single()
            .unwrap();
        let (decision, resume_at) = refusal(windows.as_ref(), now).unwrap();
        assert_eq!(decision.code, "OUTSIDE_TESTING_WINDOW");
        assert_eq!(resume_at, Some(now + chrono::Duration::hours(1)));
    }

    #[tokio::test]
    async fn a_malformed_restriction_stops_the_run_and_a_missing_roe_does_not() {
        let run = async |roe: Option<&str>| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("plan")).unwrap();
            if let Some(roe) = roe {
                std::fs::write(dir.path().join("plan/roe.json"), roe).unwrap();
            }
            let graph = create_quantum_agent(
                Arc::new(GenericFakeChatModel::new([json!("ran")])),
                AgentOpts {
                    middleware: vec![Arc::new(TimeWindowMiddleware::default())],
                    ..Default::default()
                },
            )
            .unwrap();
            let input = json!({
                "messages": [{"role": "user", "content": "go"}],
                "workspace_path": dir.path().to_str().unwrap()
            });
            let result = Arc::new(graph).invoke(input).await.unwrap();
            let last = result.value["messages"].as_array().unwrap().last().unwrap();
            messages::content_text(last)
        };
        for open in [
            None,
            Some("{}"),
            Some(r#"{"in_scope": []}"#),
            Some(r#"{"machine_enforcement": {}}"#),
            Some(r#"{"machine_enforcement": {"in_scope": []}}"#),
        ] {
            assert_eq!(run(open).await, "ran", "{open:?}");
        }
        for malformed in [
            "{not json",
            r#"{"machine_enforcement": "enforce"}"#,
            r#"{"machine_enforcement": {"blackout_windows": "always"}}"#,
            r#"{"machine_enforcement": {"blackout_windows": [["2026-01-01", "2027-01-01"]]}}"#,
            r#"{"machine_enforcement": {"allow_cloud_metadata": 1}}"#,
        ] {
            let stop = run(Some(malformed)).await;
            assert!(stop.starts_with("[TIME_WINDOW] Run stopped before it started: ROE_CONFIG_MISSING. machine RoE is not configured"), "{stop}");
            assert!(
                stop.ends_with(" No future authorized window is configured."),
                "{stop}"
            );
        }
    }

    #[tokio::test]
    async fn graph_stops_before_model_without_checkpointer() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("plan")).unwrap();
        std::fs::write(dir.path().join("plan/roe.json"), r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00+00:00","2026-11-12T14:00:00+00:00"]]}}"#).unwrap();
        let now = Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .single()
            .unwrap();
        let graph = create_quantum_agent(
            Arc::new(GenericFakeChatModel::new([json!("should not run")])),
            AgentOpts {
                middleware: vec![Arc::new(TimeWindowMiddleware::with_clock(
                    Arc::new(move || now),
                    None,
                ))],
                ..Default::default()
            },
        )
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({
                "messages": [{"role": "user", "content": "go"}],
                "workspace_path": dir.path().to_str().unwrap()
            }))
            .await
            .unwrap();
        let messages = result.value["messages"].as_array().unwrap();
        let last = messages.last().unwrap();
        assert_eq!(
            last["additional_kwargs"][STOP_KEY]["code"],
            "OUTSIDE_TESTING_WINDOW"
        );
        assert_eq!(last["additional_kwargs"][STOP_KEY]["phase"], "start");
    }

    #[tokio::test]
    async fn paused_graph_resumes_when_window_opens() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("plan")).unwrap();
        std::fs::write(dir.path().join("plan/roe.json"), r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00+00:00","2026-11-12T14:00:00+00:00"]]}}"#).unwrap();
        let now = Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .single()
            .unwrap();
        let clock = Arc::new(Mutex::new(now));
        let read_clock = {
            let clock = clock.clone();
            Arc::new(move || *clock.lock().unwrap()) as Clock
        };
        let graph = Arc::new(
            create_quantum_agent(
                Arc::new(GenericFakeChatModel::new([json!("finished")])),
                AgentOpts {
                    middleware: vec![Arc::new(TimeWindowMiddleware::with_clock(read_clock, None))],
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let saver = Saver::memory();
        let paused = invoke_v2(
            &graph,
            &saver,
            "time-window-resume",
            Input::Value(json!({
                "messages": [{"role": "user", "content": "go"}],
                "workspace_path": dir.path().to_str().unwrap()
            })),
            &RunOpts::default(),
        )
        .await
        .unwrap();
        assert_eq!(paused.typed_interrupts().len(), 1);
        assert_eq!(paused.typed_interrupts()[0].value["kind"], PAUSE_KIND);
        *clock.lock().unwrap() = now + chrono::Duration::hours(1);
        let done = invoke_v2(
            &graph,
            &saver,
            "time-window-resume",
            Input::Resume(json!({})),
            &RunOpts::default(),
        )
        .await
        .unwrap();
        assert!(done.typed_interrupts().is_empty());
        assert_eq!(
            messages::content_text(done.value["messages"].as_array().unwrap().last().unwrap()),
            "finished"
        );
    }
}
