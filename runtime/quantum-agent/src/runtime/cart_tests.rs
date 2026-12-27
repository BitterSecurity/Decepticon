use std::sync::Mutex;

use super::*;
use crate::python_tool::parity::read_fixture;

fn fixture() -> Value {
    read_fixture(include_str!(
        "../../fixtures/parity-units/runtime_cart.json"
    ))
}

fn cases<'a>(fixture: &'a Value, name: &str) -> &'a [Value] {
    let cases = fixture[name].as_array().unwrap();
    assert!(!cases.is_empty(), "{name}");
    cases
}

fn node_key(key: &SnapshotNodeKey) -> Vec<Value> {
    vec![json!(key.kind), json!(key.label)]
}

fn edge_key((from, to, kind): &SnapshotEdgeKey) -> Vec<Value> {
    [node_key(from), node_key(to), vec![json!(kind)]].concat()
}

fn with_properties(mut key: Vec<Value>, properties: &Map<String, Value>) -> Value {
    key.push(Value::Object(properties.clone()));
    key.into()
}

fn snapshot(fixture: &Value, name: &Value) -> EngagementSnapshot {
    EngagementSnapshot::from_graph(&fixture["graphs"][name.as_str().unwrap()]).unwrap()
}

fn assert_outcome(result: Result<Value, Fail>, expected: &Value, label: &str) {
    match result {
        Ok(value) => assert_eq!(value, expected["result"], "{label}"),
        Err(Fail::Py(kind, message)) => {
            assert_eq!(kind, expected["raises"], "{label}: {message}");
            assert_eq!(message, expected["message"], "{label}");
        }
        Err(other) => panic!("{label}: {other:?}"),
    }
}

#[test]
fn snapshots_match_recorded_python_results() {
    let fixture = fixture();
    for (name, expected) in fixture["snapshots"].as_object().unwrap() {
        let found = EngagementSnapshot::from_graph(&fixture["graphs"][name]).map(|snapshot| {
            let nodes = snapshot.nodes.iter();
            let edges = snapshot.edges.iter();
            json!({
                "id": snapshot.snapshot_id,
                "nodes": nodes
                    .map(|(key, properties)| with_properties(node_key(key), properties))
                    .collect::<Vec<_>>(),
                "edges": edges
                    .map(|(key, properties)| with_properties(edge_key(key), properties))
                    .collect::<Vec<_>>(),
            })
        });
        assert_outcome(found, expected, name);
    }
}

#[test]
fn deltas_match_recorded_python_results() {
    let fixture = fixture();
    for case in cases(&fixture, "diffs") {
        let before = snapshot(&fixture, &case["before"]);
        let after = snapshot(&fixture, &case["after"]);
        let delta = diff_snapshots(&before, &after);
        let nodes = |keys: &[SnapshotNodeKey]| keys.iter().map(node_key).collect::<Vec<_>>();
        let edges = |keys: &[SnapshotEdgeKey]| keys.iter().map(edge_key).collect::<Vec<_>>();
        let found = json!({
            "added_nodes": nodes(&delta.added_nodes),
            "removed_nodes": nodes(&delta.removed_nodes),
            "changed_nodes": nodes(&delta.changed_nodes),
            "added_edges": edges(&delta.added_edges),
            "removed_edges": edges(&delta.removed_edges),
            "affected_techniques": delta.affected_techniques,
            "is_empty": delta.is_empty(),
        });
        assert_eq!(found, case["delta"], "{} {}", case["before"], case["after"]);
        assert_eq!(delta.snapshot_a_id, before.snapshot_id);
        assert_eq!(delta.snapshot_b_id, after.snapshot_id);
    }
}

fn texts(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn objectives_match_recorded_python_results() {
    for case in cases(&fixture(), "opplans") {
        let adapter = LinearOpplanAdapter::new(&case["opplan"]);
        assert_eq!(json!(adapter.all_objectives()), case["all"]);
        for selected in case["selected"].as_array().unwrap() {
            let found = adapter.objectives_for_techniques(&texts(&selected[0]));
            assert_eq!(json!(found), selected[1], "{}", selected[0]);
        }
    }
}

fn event(tags: Vec<String>) -> ChangeEvent {
    ChangeEvent {
        source: "cloudtrail".into(),
        event_type: "EC2 RunInstances".into(),
        resource_id: "i-abc".into(),
        resource_kind: "ec2_instance".into(),
        technique_tags: tags,
        ..ChangeEvent::default()
    }
}

/// A runner for a recorded case, and the specs it dispatches.
fn runner(fixture: &Value, case: &Value) -> (ReplayRunner, Arc<Mutex<Vec<Value>>>) {
    let opplan = LinearOpplanAdapter::new(&fixture["opplans"][2]["opplan"]);
    let after = snapshot(fixture, &case["after"]);
    let mut runner = ReplayRunner::new(opplan, move || Ok(after.clone()));
    assert!(runner.dry_run);
    runner.dry_run = case["dry_run"].as_bool().unwrap();
    runner.record_path = case["record_path"].as_str().map(str::to_owned);
    let specs = Arc::new(Mutex::new(Vec::new()));
    if case["dispatcher"] == true {
        let seen = specs.clone();
        runner.dispatcher = Some(Arc::new(move |spec| {
            seen.lock().unwrap().push(spec.to_json());
            Box::pin(async move { Ok(json!({"ran": spec.objective_ids})) })
        }));
    }
    (runner, specs)
}

/// Replaces the time in a plan id by the recorded one.
fn with_recorded_time(plan_id: &str) -> String {
    let rest = plan_id.strip_prefix("replay-").unwrap();
    let (time, resource) = rest.split_once('-').unwrap();
    assert!(time.parse::<u64>().unwrap() > 1_700_000_000);
    format!("replay-1700000000-{resource}")
}

#[tokio::test]
async fn replays_match_recorded_python_results() {
    let fixture = fixture();
    for case in cases(&fixture, "replays") {
        let (runner, specs) = runner(&fixture, case);
        let before = snapshot(&fixture, &case["before"]);
        let mut plan = runner.plan(event(texts(&case["tags"])), &before).unwrap();
        plan.plan_id = with_recorded_time(&plan.plan_id);
        let expected = &case["expected"];
        let delta = plan.delta_summary;
        assert_eq!(plan.plan_id, expected["plan_id"]);
        assert_eq!(
            json!({
                "added_nodes": delta.added_nodes,
                "removed_nodes": delta.removed_nodes,
                "changed_nodes": delta.changed_nodes,
                "added_edges": delta.added_edges,
                "removed_edges": delta.removed_edges,
            }),
            expected["delta_summary"]
        );
        assert_eq!(
            json!(plan.selected_objectives),
            expected["selected_objectives"]
        );
        let executed = runner.execute(&plan).await;
        assert_outcome(executed, &expected["executed"], &plan.plan_id);
        assert_eq!(json!(*specs.lock().unwrap()), expected["specs"]);
    }
}

#[test]
fn task_specs_match_recorded_python_results() {
    for case in cases(&fixture(), "specs") {
        let found = SubAgentTaskSpec::from_json(&case["input"]);
        if let Ok(spec) = &found {
            assert_eq!(SubAgentTaskSpec::from_json(&spec.to_json()).unwrap(), *spec);
        }
        let label = case["input"].to_string();
        assert_outcome(found.map(|spec| spec.to_json()), case, &label);
    }
    let spec = SubAgentTaskSpec::new("recon", "scan");
    assert_eq!(spec.to_json(), fixture()["specs"][0]["result"]);
}

#[tokio::test]
async fn the_replay_dispatcher_installs_a_lenient_replay() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("rec.jsonl");
    std::fs::write(&path, "").unwrap();
    let dispatcher = make_replay_dispatcher(|name, prompt, middleware| async move {
        let names: Vec<_> = middleware.iter().map(|item| item.name()).collect();
        Ok(json!([name, prompt, names]))
    });
    let mut spec = SubAgentTaskSpec::new("decepticon", "replay");
    let live = dispatcher(spec.clone()).await.unwrap();
    assert_eq!(live, json!(["decepticon", "replay", []]));
    spec.replay_record_path = Some(path.to_str().unwrap().into());
    let replayed = dispatcher(spec.clone()).await.unwrap();
    assert_eq!(
        replayed,
        json!(["decepticon", "replay", ["ReplayMiddleware"]])
    );
    spec.replay_record_path = Some("/nowhere/rec.jsonl".into());
    assert!(dispatcher(spec).await.is_err());
}

#[test]
fn a_failing_subscriber_does_not_stop_the_others() {
    let fixture = fixture();
    let case = &fixture["replays"][0];
    let (runner, specs) = runner(&fixture, case);
    let mut watcher = Watcher::new(runner, snapshot(&fixture, &case["before"]));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let plans = seen.clone();
    watcher.subscribe(|_| Err(python_error("RuntimeError", "oops")));
    watcher.subscribe(move |plan| {
        plans.lock().unwrap().push(plan.clone());
        Ok(())
    });
    let plan = watcher.handle_event(event(vec!["T1190".into()])).unwrap();
    assert_eq!(*seen.lock().unwrap(), [plan]);
    assert!(specs.lock().unwrap().is_empty());
}
