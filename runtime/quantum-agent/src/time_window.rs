//! RoE execution windows: pause resumable runs, end runs without a checkpointer.

use std::path::Path;
use std::sync::Arc;

use crate::work_store::Sha256Digest;
use chrono::{DateTime, Utc};
use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{Fail, NodeCtx, StateKey, messages};
use serde_json::{Map, Value, json};

use crate::trusted_state;

const STOP_KEY: &str = "decepticon_time_window_stop";
const PAUSE_KIND: &str = "decepticon.time_window";
type Window = (DateTime<Utc>, DateTime<Utc>);

#[derive(Clone, Debug, Default)]
struct Windows {
    authorized: Vec<Window>,
    blackout: Vec<Window>,
}

#[derive(Clone, Debug)]
struct Decision {
    code: &'static str,
    detail: String,
}

fn parse_window(item: &Value) -> Option<Window> {
    let (start, end) = if let Some(pair) = item.as_array().filter(|pair| pair.len() == 2) {
        (pair.first(), pair.get(1))
    } else {
        (item.get("start"), item.get("end"))
    };
    let start = DateTime::parse_from_rfc3339(start?.as_str()?)
        .ok()?
        .with_timezone(&Utc);
    let end = DateTime::parse_from_rfc3339(end?.as_str()?)
        .ok()?
        .with_timezone(&Utc);
    (end > start).then_some((start, end))
}

fn parse_windows(value: Option<&Value>, required: bool) -> Result<Vec<Window>, ()> {
    let Some(value) = value else {
        return if required { Err(()) } else { Ok(vec![]) };
    };
    let items = value.as_array().ok_or(())?;
    if required && items.is_empty() {
        return Err(());
    }
    items
        .iter()
        .map(|item| parse_window(item).ok_or(()))
        .collect()
}

fn read_machine(workspace: Option<&str>) -> Result<Map<String, Value>, ()> {
    let workspace = workspace.filter(|path| !path.is_empty()).ok_or(())?;
    let raw = trusted_state::roe_bytes(Path::new(workspace)).map_err(|_| ())?;
    let roe = serde_json::from_slice::<Value>(&raw).map_err(|_| ())?;
    roe.get("machine_enforcement")
        .and_then(Value::as_object)
        .cloned()
        .ok_or(())
}

fn strict_windows(machine: &Map<String, Value>) -> Result<Windows, ()> {
    Ok(Windows {
        authorized: parse_windows(machine.get("authorized_windows"), true)?,
        blackout: parse_windows(machine.get("blackout_windows"), false)?,
    })
}

#[cfg(test)]
fn load_windows(workspace: Option<&str>) -> Result<Windows, ()> {
    strict_windows(&read_machine(workspace)?)
}

#[derive(Debug, Eq, PartialEq)]
enum ApprovedPolicyError {
    MissingOrInvalid,
    DigestMismatch,
}

type PolicyReader = Arc<dyn Fn(&Path) -> std::io::Result<Vec<u8>> + Send + Sync>;

fn load_approved_windows(
    workspace: Option<&str>,
    approved_digest: &Sha256Digest,
    read: &PolicyReader,
) -> Result<Windows, ApprovedPolicyError> {
    if workspace != Some("/workspace") {
        return Err(ApprovedPolicyError::MissingOrInvalid);
    }
    let raw = trusted_state::roe_bytes_with(Path::new("/workspace"), read.as_ref())
        .map_err(|_| ApprovedPolicyError::MissingOrInvalid)?;
    if Sha256Digest::of_bytes(&raw) != *approved_digest {
        return Err(ApprovedPolicyError::DigestMismatch);
    }
    let roe =
        serde_json::from_slice::<Value>(&raw).map_err(|_| ApprovedPolicyError::MissingOrInvalid)?;
    let machine = roe
        .get("machine_enforcement")
        .and_then(Value::as_object)
        .ok_or(ApprovedPolicyError::MissingOrInvalid)?;
    strict_windows(machine).map_err(|_| ApprovedPolicyError::MissingOrInvalid)
}

fn load_optional_windows(workspace: Option<&str>) -> Result<Windows, ()> {
    let machine = match read_machine(workspace) {
        Ok(machine) => machine,
        Err(()) if trusted_state::enabled() => return Err(()),
        Err(()) => return Ok(Windows::default()),
    };
    if trusted_state::enabled() {
        return strict_windows(&machine);
    }
    let parsed = |key| {
        machine
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(parse_window)
            .collect()
    };
    Ok(Windows {
        authorized: parsed("authorized_windows"),
        blackout: parsed("blackout_windows"),
    })
}

fn evaluate(now: DateTime<Utc>, windows: &Windows) -> Option<Decision> {
    for (start, end) in &windows.blackout {
        if *start <= now && now < *end {
            return Some(Decision {
                code: "BLACKOUT_WINDOW",
                detail: format!(
                    "{} falls inside blackout window {}..{}",
                    now.to_rfc3339(),
                    start.to_rfc3339(),
                    end.to_rfc3339()
                ),
            });
        }
    }
    if !windows.authorized.is_empty()
        && !windows
            .authorized
            .iter()
            .any(|(start, end)| *start <= now && now < *end)
    {
        return Some(Decision {
            code: "OUTSIDE_TESTING_WINDOW",
            detail: format!(
                "{} is outside all authorized testing windows",
                now.to_rfc3339()
            ),
        });
    }
    None
}

fn next_allowed_at(now: DateTime<Utc>, windows: &Windows) -> Option<DateTime<Utc>> {
    let mut candidates = vec![now];
    candidates.extend(
        windows
            .authorized
            .iter()
            .map(|(start, _)| *start)
            .filter(|start| *start > now),
    );
    candidates.extend(
        windows
            .blackout
            .iter()
            .map(|(_, end)| *end)
            .filter(|end| *end > now),
    );
    candidates.sort_unstable();
    candidates.dedup();
    candidates
        .into_iter()
        .find(|candidate| evaluate(*candidate, windows).is_none())
}

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct TimeWindowMiddleware {
    clock: Clock,
    pause: Option<bool>,
    approved_roe_sha256: Option<Sha256Digest>,
    policy_reader: PolicyReader,
}

impl Default for TimeWindowMiddleware {
    fn default() -> Self {
        Self {
            clock: Arc::new(Utc::now),
            pause: None,
            approved_roe_sha256: None,
            policy_reader: Arc::new(trusted_state::read_regular),
        }
    }
}

impl TimeWindowMiddleware {
    pub(crate) fn requiring_approved_policy(digest: Sha256Digest) -> Self {
        Self {
            approved_roe_sha256: Some(digest),
            ..Self::default()
        }
    }

    #[cfg(test)]
    fn with_clock(clock: Clock, pause: Option<bool>) -> Self {
        Self {
            clock,
            pause,
            ..Self::default()
        }
    }

    fn check(
        &self,
        state: &Map<String, Value>,
        ctx: &NodeCtx,
        phase: &str,
    ) -> Result<HookOut, Fail> {
        let workspace = state.get("workspace_path").and_then(Value::as_str);
        let optional_windows = (self.approved_roe_sha256.is_none() && !trusted_state::enabled())
            .then(|| load_optional_windows(workspace))
            .transpose()
            .map_err(|()| {
                Fail::Py(
                    "ValueError",
                    "ROE_CONFIG_MISSING: trusted time-window policy is missing or invalid".into(),
                )
            })?;
        loop {
            let windows = if let Some(digest) = &self.approved_roe_sha256 {
                load_approved_windows(workspace, digest, &self.policy_reader).map_err(|error| {
                let message = match error {
                    ApprovedPolicyError::MissingOrInvalid =>
                        "ROE_CONFIG_MISSING: approved time-window policy is missing or invalid",
                    ApprovedPolicyError::DigestMismatch =>
                        "ROE_DIGEST_MISMATCH: time-window policy differs from approved RoE bytes",
                };
                Fail::Py("ValueError", message.into())
            })?
            } else if trusted_state::enabled() {
                load_optional_windows(workspace).map_err(|()| {
                    Fail::Py(
                        "ValueError",
                        "ROE_CONFIG_MISSING: trusted time-window policy is missing or invalid"
                            .into(),
                    )
                })?
            } else {
                optional_windows.clone().unwrap_or_default()
            };
            let now = (self.clock)();
            let Some(decision) = evaluate(now, &windows) else {
                return Ok(None);
            };
            let resume_at = next_allowed_at(now, &windows).map(|when| when.to_rfc3339());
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
    use quantum_agent_harness::prelude::{
        ChatModel, GenericFakeChatModel, Input, RunOpts, Saver, invoke_v2,
    };
    use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
    use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct CountingModel(Arc<AtomicUsize>);

    impl ChatModel for CountingModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(messages::ai("benign response", None, &[])) })
        }
    }

    fn valid_policy() -> Vec<u8> {
        let now = Utc::now();
        json!({"machine_enforcement": {
            "authorized_windows": [[
                (now - chrono::Duration::days(1)).to_rfc3339(),
                (now + chrono::Duration::days(1)).to_rfc3339()
            ]],
            "blackout_windows": []
        }})
        .to_string()
        .into_bytes()
    }

    async fn invoke_approved(
        workspace: &str,
        expected: &Sha256Digest,
        reader: PolicyReader,
    ) -> (bool, String, usize) {
        let calls = Arc::new(AtomicUsize::new(0));
        let middleware = TimeWindowMiddleware {
            policy_reader: reader,
            ..TimeWindowMiddleware::requiring_approved_policy(expected.clone())
        };
        let graph = create_quantum_agent(
            Arc::new(CountingModel(calls.clone())),
            AgentOpts {
                middleware: vec![Arc::new(middleware)],
                ..Default::default()
            },
        )
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({
                "messages": [{"role": "user", "content": "benign request"}],
                "workspace_path": workspace
            }))
            .await;
        let (passed, detail) = match result {
            Ok(_) => (true, String::new()),
            Err(error) => (false, format!("{error:?}")),
        };
        (passed, detail, calls.load(Ordering::SeqCst))
    }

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
        assert_eq!(evaluate(now, &windows).unwrap().code, "BLACKOUT_WINDOW");
        assert_eq!(
            next_allowed_at(now, &windows),
            Some(now + chrono::Duration::minutes(5))
        );
    }

    #[test]
    fn reads_authorized_windows_from_roe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("plan")).unwrap();
        std::fs::write(dir.path().join("plan/roe.json"), r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00+00:00","2026-11-12T14:00:00+00:00"]]}}"#).unwrap();
        let windows = load_windows(dir.path().to_str()).unwrap();
        let now = Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .single()
            .unwrap();
        assert_eq!(
            evaluate(now, &windows).unwrap().code,
            "OUTSIDE_TESTING_WINDOW"
        );
        assert_eq!(
            next_allowed_at(now, &windows),
            Some(now + chrono::Duration::hours(1))
        );
    }

    #[test]
    fn optional_graph_keeps_valid_window_when_another_entry_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("plan")).unwrap();
        std::fs::write(
            dir.path().join("plan/roe.json"),
            r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00Z","2026-11-12T14:00:00Z"],["bad","bad"]]}}"#,
        )
        .unwrap();
        assert_eq!(
            load_optional_windows(dir.path().to_str())
                .unwrap()
                .authorized
                .len(),
            1
        );
        assert!(load_windows(dir.path().to_str()).is_err());
    }

    #[test]
    fn missing_or_malformed_approved_windows_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str();
        assert!(load_windows(None).is_err());
        assert!(load_windows(path).is_err());
        std::fs::create_dir(dir.path().join("plan")).unwrap();
        for roe in [
            "not json",
            r#"{}"#,
            r#"{"machine_enforcement":{}}"#,
            r#"{"machine_enforcement":{"authorized_windows":[]}}"#,
            r#"{"machine_enforcement":{"authorized_windows":"all"}}"#,
            r#"{"machine_enforcement":{"authorized_windows":[["bad","2026-11-12T14:00:00Z"]]}}"#,
            r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T14:00:00Z","2026-11-12T13:00:00Z"]]}}"#,
            r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00Z","2026-11-12T14:00:00Z"], ["bad","bad"]]}}"#,
            r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00Z","2026-11-12T14:00:00Z"]],"blackout_windows":[["bad","bad"]]}}"#,
        ] {
            std::fs::write(dir.path().join("plan/roe.json"), roe).unwrap();
            assert!(load_windows(path).is_err(), "{roe}");
        }
        std::fs::write(dir.path().join("plan/roe.json"), r#"{"machine_enforcement":{"authorized_windows":[["2026-11-12T13:00:00Z","2026-11-12T14:00:00Z"]],"blackout_windows":[]}}"#).unwrap();
        assert_eq!(load_windows(path).unwrap().authorized.len(), 1);
    }

    #[tokio::test]
    async fn generic_graph_without_policy_still_reaches_model() {
        let calls = Arc::new(AtomicUsize::new(0));
        let graph = create_quantum_agent(
            Arc::new(CountingModel(calls.clone())),
            AgentOpts {
                middleware: vec![Arc::new(TimeWindowMiddleware::default())],
                ..Default::default()
            },
        )
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({"messages": [{"role": "user", "content": "benign request"}]}))
            .await;
        assert!(result.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn work_policy_digest_is_checked_before_every_model_request() {
        let approved_bytes = valid_policy();
        let digest = Sha256Digest::of_bytes(&approved_bytes);
        let approved = Arc::new(approved_bytes.clone());
        let same = Arc::new(move |path: &Path| {
            assert_eq!(path, Path::new("/workspace/plan/roe.json"));
            Ok(approved.as_ref().clone())
        }) as PolicyReader;
        let (passed, result, calls) = invoke_approved("/workspace", &digest, same).await;
        assert!(passed, "{result}");
        assert_eq!(calls, 1);

        let changed = json!({"machine_enforcement": {
            "authorized_windows": [["2000-01-01T00:00:00Z", "2999-01-01T00:00:00Z"]]
        }})
        .to_string()
        .into_bytes();
        let cases: Vec<(&str, Vec<u8>, &str)> = vec![
            ("valid changed policy", changed, "ROE_DIGEST_MISMATCH"),
            (
                "malformed approved policy",
                b"not json".to_vec(),
                "ROE_CONFIG_MISSING",
            ),
        ];
        for (label, bytes, code) in cases {
            let expected = if label == "malformed approved policy" {
                Sha256Digest::of_bytes(&bytes)
            } else {
                digest.clone()
            };
            let reader = Arc::new(move |_: &Path| Ok(bytes.clone())) as PolicyReader;
            let (_, result, calls) = invoke_approved("/workspace", &expected, reader).await;
            assert!(result.contains(code), "{label}: {result}");
            assert_eq!(calls, 0, "{label}");
        }

        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::PermissionDenied,
        ] {
            let reader = Arc::new(move |_: &Path| Err(std::io::Error::from(kind))) as PolicyReader;
            let (_, result, calls) = invoke_approved("/workspace", &digest, reader).await;
            assert!(result.contains("ROE_CONFIG_MISSING"));
            assert_eq!(calls, 0);
        }

        let reader = Arc::new(|_: &Path| -> std::io::Result<Vec<u8>> {
            panic!("wrong workspace must not read policy")
        }) as PolicyReader;
        let (_, result, calls) = invoke_approved("/other", &digest, reader).await;
        assert!(result.contains("ROE_CONFIG_MISSING"));
        assert_eq!(calls, 0);
    }

    #[tokio::test]
    async fn work_policy_change_between_hooks_stops_before_model() {
        let bytes = valid_policy();
        let digest = Sha256Digest::of_bytes(&bytes);
        let reads = Arc::new(AtomicUsize::new(0));
        let reader = {
            let reads = reads.clone();
            Arc::new(move |_: &Path| {
                if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(bytes.clone())
                } else {
                    Ok(b"{}".to_vec())
                }
            }) as PolicyReader
        };
        let (_, result, calls) = invoke_approved("/workspace", &digest, reader).await;
        assert!(result.contains("ROE_DIGEST_MISMATCH"));
        assert_eq!(calls, 0);
        assert!(reads.load(Ordering::SeqCst) >= 2);
    }

    #[tokio::test]
    async fn work_policy_change_while_paused_stops_on_resume() {
        let now = Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .single()
            .unwrap();
        let approved = json!({"machine_enforcement": {
            "authorized_windows": [["2026-11-12T13:00:00Z", "2026-11-12T14:00:00Z"]]
        }})
        .to_string()
        .into_bytes();
        let digest = Sha256Digest::of_bytes(&approved);
        let current = Arc::new(Mutex::new(approved));
        let reader = {
            let current = current.clone();
            Arc::new(move |_: &Path| Ok(current.lock().unwrap().clone())) as PolicyReader
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let middleware = TimeWindowMiddleware {
            clock: Arc::new(move || now),
            policy_reader: reader,
            ..TimeWindowMiddleware::requiring_approved_policy(digest)
        };
        let graph = Arc::new(
            create_quantum_agent(
                Arc::new(CountingModel(calls.clone())),
                AgentOpts {
                    middleware: vec![Arc::new(middleware)],
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let saver = Saver::memory();
        let paused = invoke_v2(
            &graph,
            &saver,
            "approved-policy-resume",
            Input::Value(json!({
                "messages": [{"role": "user", "content": "benign request"}],
                "workspace_path": "/workspace"
            })),
            &RunOpts::default(),
        )
        .await
        .unwrap();
        assert_eq!(paused.typed_interrupts().len(), 1);
        *current.lock().unwrap() = json!({"machine_enforcement": {
            "authorized_windows": [["2026-11-12T13:00:00Z", "2026-11-12T15:00:00Z"]]
        }})
        .to_string()
        .into_bytes();
        let resumed = invoke_v2(
            &graph,
            &saver,
            "approved-policy-resume",
            Input::Resume(json!({})),
            &RunOpts::default(),
        )
        .await;
        let error = match resumed {
            Ok(_) => panic!("changed policy resumed a Work graph"),
            Err(error) => error,
        };
        assert!(format!("{error:?}").contains("ROE_DIGEST_MISMATCH"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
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
