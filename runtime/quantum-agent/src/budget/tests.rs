use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

use quantum_agent_harness::agents::{AgentOpts, MiddlewareRef, create_quantum_agent};
use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

struct CapturingModel {
    calls: Arc<AtomicUsize>,
    settings: Arc<Mutex<Vec<Map<String, Value>>>>,
}

struct TestEngagementState;

struct TestSelectionState;

impl Middleware for TestSelectionState {
    fn name(&self) -> String {
        "TestSelectionState".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        ["model_override", "model_overrides", "run_controls"]
            .into_iter()
            .map(|key| (key.into(), Channel::LastValue.into()))
            .collect()
    }
}

impl Middleware for TestEngagementState {
    fn name(&self) -> String {
        "TestEngagementState".into()
    }
    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![("engagement_name".into(), Channel::LastValue.into())]
    }
}

impl ChatModel for CapturingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let calls = self.calls.clone();
        let settings = self.settings.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            settings.lock().await.push(request.bind_kwargs);
            Ok(messages::ai("done", None, &[]))
        })
    }
}

fn test_graph(
    limits: BudgetLimits,
    spend: SpendReader,
    verifier: PricingVerifier,
    calls: Arc<AtomicUsize>,
    settings: Arc<Mutex<Vec<Map<String, Value>>>>,
) -> Arc<Graph> {
    test_graph_with_budget(limits, spend, verifier, calls, settings).0
}

fn test_graph_with_budget(
    limits: BudgetLimits,
    spend: SpendReader,
    verifier: PricingVerifier,
    calls: Arc<AtomicUsize>,
    settings: Arc<Mutex<Vec<Map<String, Value>>>>,
) -> (Arc<Graph>, Arc<BudgetMiddleware>) {
    let budget = Arc::new(BudgetMiddleware::new(
        limits,
        "recon".into(),
        "priced-primary".into(),
        vec![],
        spend,
        verifier,
    ));
    let middleware: MiddlewareRef = budget.clone();
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(CapturingModel { calls, settings }),
            AgentOpts {
                name: Some("recon".into()),
                middleware: vec![Arc::new(TestEngagementState), middleware],
                ..Default::default()
            },
        )
        .expect("budget graph"),
    );
    (graph, budget)
}

fn allowed() -> PricingVerifier {
    Arc::new(|_| -> BoxFuture<'static, Result<(), PricingRejection>> { Box::pin(async { Ok(()) }) })
}

fn constant_spend(amount: f64) -> SpendReader {
    Arc::new(move |_| Box::pin(async move { Ok(amount) }))
}

#[test]
fn limits_and_decisions_match_python_threshold_cases() {
    let limits = BudgetLimits::new(10.0, 0.0, 0.7, 5.0);
    assert!(limits.enabled());
    assert!(limits.agent.is_none());
    assert_eq!(
        decide(Usd::new(5.0).unwrap(), limits.engagement.unwrap(), 0.7).threshold,
        Threshold::Under
    );
    assert_eq!(
        decide(Usd::new(7.0).unwrap(), limits.engagement.unwrap(), 0.7).threshold,
        Threshold::Warn
    );
    assert_eq!(
        decide(Usd::new(10.0).unwrap(), limits.engagement.unwrap(), 0.7).threshold,
        Threshold::Exceeded
    );
    assert!(!BudgetLimits::new(0.0, -1.0, 0.7, 5.0).enabled());
    assert!(Usd::new(f64::NAN).is_none());
    assert!(BudgetCap::new(0.0).is_none());
    assert_eq!(
        BudgetLimits::new(1.0, 0.0, 0.7, f64::MAX).poll,
        Duration::from_secs(10_000_000_000)
    );
    assert_eq!(BudgetLimits::new(1.0, 0.0, 0.7, -1.0).poll, Duration::ZERO);
}

#[test]
fn environment_values_are_parsed_with_source_defaults() {
    let limits = BudgetLimits::from_lookup(|name| match name {
        "DECEPTICON_BUDGET__ENGAGEMENT_USD" => Some(" 12.5 ".into()),
        "DECEPTICON_BUDGET__PER_AGENT_USD" => Some("invalid".into()),
        "DECEPTICON_BUDGET__SOFT_WARN_AT_PCT" => Some("  ".into()),
        _ => None,
    });
    assert_eq!(limits.engagement.unwrap().value(), 12.5);
    assert!(limits.agent.is_none());
    assert_eq!(limits.warn_fraction, 0.7);
    assert_eq!(limits.poll, Duration::from_secs(5));
}

#[test]
fn event_values_round_midpoints_like_python() {
    assert_eq!(round_to(0.03125, 4), 0.0312);
    assert_eq!(round_to(50.25, 1), 50.2);
}

#[test]
fn cache_expires_and_evicts_oldest_scope() {
    let mut cache = BudgetState::default();
    let now = Instant::now();
    let first = ScopeTag("engagement:first".into());
    cache.set(first.clone(), Usd::new(1.0).unwrap(), now);
    assert_eq!(
        cache.get(&first, now + Duration::from_secs(4), Duration::from_secs(5)),
        Usd::new(1.0)
    );
    assert!(
        cache
            .get(&first, now + Duration::from_secs(6), Duration::from_secs(5))
            .is_none()
    );
    cache.set(first.clone(), Usd::new(1.0).unwrap(), now);
    for index in 0..MAX_CACHE_ENTRIES {
        cache.set(
            ScopeTag(format!("agent:{index}")),
            Usd::new(index as f64).unwrap(),
            now,
        );
    }
    assert!(cache.get(&first, now, Duration::from_secs(5)).is_none());
    assert_eq!(cache.entries.len(), MAX_CACHE_ENTRIES);
    assert_eq!(cache.order.len(), MAX_CACHE_ENTRIES);
}

#[test]
fn tagging_preserves_existing_settings_and_is_idempotent() {
    let original = json!({"max_tokens":64,"extra_body":{"thinking":{"type":"enabled"},"metadata":{"tags":["custom-tag"],"trace_id":"t-1"}}}).as_object().unwrap().clone();
    let first = tag_settings(&original, "test", "recon").unwrap();
    let second = tag_settings(&first, "test", "recon").unwrap();
    assert_eq!(first, second);
    assert_eq!(first["max_tokens"], 64);
    assert_eq!(first["extra_body"]["thinking"]["type"], "enabled");
    assert_eq!(first["extra_body"]["metadata"]["trace_id"], "t-1");
    assert_eq!(
        first["extra_body"]["metadata"]["tags"],
        json!(["custom-tag", "engagement:test", "agent:test:recon"])
    );
    assert_eq!(
        original["extra_body"]["metadata"]["tags"],
        json!(["custom-tag"])
    );
}

#[tokio::test]
async fn disabled_budget_passes_without_price_or_spend_calls() {
    let calls = Arc::new(AtomicUsize::new(0));
    let settings = Arc::new(Mutex::new(Vec::new()));
    let spend_calls = Arc::new(AtomicUsize::new(0));
    let count = spend_calls.clone();
    let spend: SpendReader = Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(10_000.0) })
    });
    let verifier: PricingVerifier =
        Arc::new(|_| -> BoxFuture<'static, Result<(), PricingRejection>> {
            Box::pin(async { Err(PricingRejection::InventoryUnavailable) })
        });
    let graph = test_graph(
        BudgetLimits::new(0.0, 0.0, 0.7, 5.0),
        spend,
        verifier,
        calls.clone(),
        settings.clone(),
    );
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect("disabled budget permits call");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(spend_calls.load(Ordering::SeqCst), 0);
    assert!(settings.lock().await[0].get("extra_body").is_none());
}

#[tokio::test]
async fn pricing_failure_blocks_before_spend_and_model() {
    let calls = Arc::new(AtomicUsize::new(0));
    let settings = Arc::new(Mutex::new(Vec::new()));
    let spend_calls = Arc::new(AtomicUsize::new(0));
    let count = spend_calls.clone();
    let spend: SpendReader = Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(0.0) })
    });
    let verifier: PricingVerifier =
        Arc::new(|_| -> BoxFuture<'static, Result<(), PricingRejection>> {
            Box::pin(async { Err(PricingRejection::InventoryUnavailable) })
        });
    let graph = test_graph(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        spend,
        verifier,
        calls.clone(),
        settings,
    );
    let error = graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect_err("pricing unavailable blocks model");
    assert!(format!("{error}").contains("Cannot verify the active credential chain"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(spend_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unpriced_default_fallback_blocks_before_spend_and_model() {
    let calls = Arc::new(AtomicUsize::new(0));
    let spend_calls = Arc::new(AtomicUsize::new(0));
    let counted = spend_calls.clone();
    let spend: SpendReader = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(0.0) })
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = seen.clone();
    let verifier: PricingVerifier = Arc::new(
        move |routes| -> BoxFuture<'static, Result<(), PricingRejection>> {
            let captured = captured.clone();
            Box::pin(async move {
                *captured.lock().await = routes.clone();
                Err(PricingRejection::Untracked(vec![
                    "unpriced/fallback".into(),
                ]))
            })
        },
    );
    let budget = Arc::new(BudgetMiddleware::new(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        "recon".into(),
        "priced/primary".into(),
        vec!["unpriced/fallback".into()],
        spend,
        verifier,
    ));
    let graph = create_quantum_agent(
        Arc::new(CapturingModel {
            calls: calls.clone(),
            settings: Arc::new(Mutex::new(Vec::new())),
        }),
        AgentOpts {
            name: Some("recon".into()),
            middleware: vec![Arc::new(TestEngagementState), budget],
            ..Default::default()
        },
    )
    .expect("budget graph");
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect_err("unpriced fallback must block");
    assert_eq!(
        *seen.lock().await,
        vec!["priced/primary".to_owned(), "unpriced/fallback".to_owned()]
    );
    assert_eq!(spend_calls.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn route_chain_uses_context_override_and_explicit_fallbacks() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = seen.clone();
    let verifier: PricingVerifier = Arc::new(
        move |routes| -> BoxFuture<'static, Result<(), PricingRejection>> {
            let captured = captured.clone();
            Box::pin(async move {
                *captured.lock().await = routes;
                Err(PricingRejection::Untracked(vec!["context/backup".into()]))
            })
        },
    );
    let budget = Arc::new(BudgetMiddleware::new(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        "recon".into(),
        "default/primary".into(),
        vec!["default/backup".into()],
        constant_spend(0.0),
        verifier,
    ));
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(CapturingModel {
                calls: Arc::new(AtomicUsize::new(0)),
                settings: Arc::new(Mutex::new(Vec::new())),
            }),
            AgentOpts {
                name: Some("recon".into()),
                middleware: vec![Arc::new(TestSelectionState), budget],
                ..Default::default()
            },
        )
        .expect("budget graph"),
    );
    invoke(
        &graph,
        &Saver::memory(),
        "route-chain",
        Input::Value(json!({
            "messages":[{"role":"user","content":"continue"}],
            "model_override":"state/selected",
            "run_controls":{"fallback_models":["state/backup"]}
        })),
        &RunOpts {
            context: Some(json!({
                "model_override":"context/selected",
                "run_controls":{"fallback_models":["context/backup"]}
            })),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await
    .expect_err("unpriced context fallback must block");
    assert_eq!(
        *seen.lock().await,
        vec!["context/selected".to_owned(), "context/backup".to_owned()]
    );
}

#[tokio::test]
async fn untracked_pricing_emits_one_graph_event_with_methods() {
    let calls = Arc::new(AtomicUsize::new(0));
    let spend_calls = Arc::new(AtomicUsize::new(0));
    let count = spend_calls.clone();
    let spend: SpendReader = Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(0.0) })
    });
    let verifier: PricingVerifier =
        Arc::new(|_| -> BoxFuture<'static, Result<(), PricingRejection>> {
            Box::pin(async {
                Err(PricingRejection::Untracked(vec![
                    "kimi_api".into(),
                    "cheaper_inference_api".into(),
                    "kimi_api".into(),
                ]))
            })
        });
    let graph = test_graph(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        spend,
        verifier,
        calls.clone(),
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut events = Vec::new();
    let saver = Saver::memory();
    for thread in ["untracked-first", "untracked-second"] {
        invoke(
            &graph,
            &saver,
            thread,
            Input::Value(json!({"messages":[{"role":"user","content":"continue"}]})),
            &RunOpts {
                stream: StreamCfg::new(&[StreamMode::Custom]),
                ..Default::default()
            },
            &mut |event| events.push(event),
        )
        .await
        .expect_err("unpriced route blocks model");
    }
    let disclosed: Vec<&Value> = events
        .iter()
        .filter_map(|event| match event {
            Event::Custom(value) if value["type"] == "budget_spend_untracked" => {
                Some(value.as_ref())
            }
            _ => None,
        })
        .collect();
    assert_eq!(disclosed.len(), 1);
    assert_eq!(
        disclosed[0]["methods"],
        json!(["cheaper_inference_api", "kimi_api"])
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(spend_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn over_cap_blocks_model_and_provider_failure_skips_this_turn() {
    let calls = Arc::new(AtomicUsize::new(0));
    let settings = Arc::new(Mutex::new(Vec::new()));
    let graph = test_graph(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        constant_spend(15.0),
        allowed(),
        calls.clone(),
        settings.clone(),
    );
    let error = graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}],"engagement_name":"test"}))
        .await
        .expect_err("over cap blocks model");
    assert!(format!("{error}").contains("Budget exceeded (engagement)"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let failed: SpendReader =
        Arc::new(|_| Box::pin(async { Err(Fail::Py("RuntimeError", "proxy down".into())) }));
    let graph = test_graph(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        failed,
        allowed(),
        calls.clone(),
        settings.clone(),
    );
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}],"engagement_name":"test"}))
        .await
        .expect("provider exception skips one turn");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        settings.lock().await[0]["extra_body"]["metadata"]["tags"],
        json!(["engagement:test", "agent:test:recon"])
    );
}

#[tokio::test]
async fn per_agent_cap_uses_agent_scope() {
    let calls = Arc::new(AtomicUsize::new(0));
    let looked_up = Arc::new(Mutex::new(Vec::new()));
    let captured = looked_up.clone();
    let spend: SpendReader = Arc::new(move |tag| {
        let captured = captured.clone();
        Box::pin(async move {
            captured.lock().await.push(tag);
            Ok(3.0)
        })
    });
    let graph = test_graph(
        BudgetLimits::new(0.0, 3.0, 0.7, 5.0),
        spend,
        allowed(),
        calls.clone(),
        Arc::new(Mutex::new(Vec::new())),
    );
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}],"engagement_name":"test"}))
        .await
        .expect_err("per-agent cap blocks model");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(*looked_up.lock().await, vec!["agent:test:recon".to_owned()]);
}

#[tokio::test]
async fn warning_and_usage_are_custom_graph_events() {
    let graph = test_graph(
        BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
        constant_spend(8.0),
        allowed(),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut events = Vec::new();
    invoke(
        &graph,
        &Saver::memory(),
        "budget-warning",
        Input::Value(
            json!({"messages":[{"role":"user","content":"continue"}],"engagement_name":"test"}),
        ),
        &RunOpts {
            stream: StreamCfg::new(&[StreamMode::Custom]),
            ..Default::default()
        },
        &mut |event| events.push(event),
    )
    .await
    .expect("warning permits model call");
    let custom: Vec<&Value> = events
        .iter()
        .filter_map(|event| match event {
            Event::Custom(value) => Some(value.as_ref()),
            _ => None,
        })
        .collect();
    assert!(custom.iter().any(|value| value["type"] == "budget_usage"));
    assert!(custom.iter().any(|value| *value
        == &json!({
            "type":"budget_warning",
            "scope":"engagement",
            "spent_usd":8.0,
            "cap_usd":10.0,
            "used_pct":80.0
        })));
}

#[tokio::test]
async fn concurrent_cold_calls_share_one_fetch_and_one_warning() {
    let calls = Arc::new(AtomicUsize::new(0));
    let settings = Arc::new(Mutex::new(Vec::new()));
    let fetched = Arc::new(AtomicUsize::new(0));
    let count = fetched.clone();
    let spend: SpendReader = Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            Ok(8.0)
        })
    });
    let (graph, budget) = test_graph_with_budget(
        BudgetLimits::new(10.0, 0.0, 0.7, 60.0),
        spend,
        allowed(),
        calls.clone(),
        settings,
    );
    let runs = (0..6).map(|_| {
        graph.invoke(
            json!({"messages":[{"role":"user","content":"continue"}],"engagement_name":"test"}),
        )
    });
    let results = futures::future::join_all(runs).await;
    assert!(results.iter().all(Result::is_ok));
    assert_eq!(fetched.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    assert_eq!(budget.state.lock().await.warned.len(), 1);
}
