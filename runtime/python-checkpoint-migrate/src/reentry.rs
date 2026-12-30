//! Eligibility checks for a stopped v2 rollback generation.

use super::*;

fn same_decoded<T: Serialize>(left: &T, right: &T) -> io::Result<bool> {
    Ok(serde_json::to_value(left).map_err(io::Error::other)?
        == serde_json::to_value(right).map_err(io::Error::other)?)
}

struct ReentryDelta<'a> {
    threads: Vec<&'a DecodedThread>,
    runs: Vec<&'a Run>,
}

// QuantumAgent 5df85b17 has 41 PgMeta migrations, numbered 0 through 40.
// PgMeta::connect applies pending migrations even on verification reads. Refuse
// an older target before calling it, so planning cannot upgrade the schema.
const PINNED_META_MIGRATION_COUNT: i32 = 41;

fn require_meta_schema_current(target: &TargetDb) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let version_count: i64 = client
            .query_one(
                "SELECT count(*) FROM public.lgs_migrations WHERE v >= 0 AND v < $1",
                &[&PINNED_META_MIGRATION_COUNT],
            )
            .await
            .map_err(io::Error::other)?
            .get(0);
        if version_count != i64::from(PINNED_META_MIGRATION_COUNT) {
            return Err(io::Error::other(
                "target schema is older than the pinned verifier; planning cannot upgrade it",
            ));
        }
        Ok(())
    })
}

/// Only independent, newly created v2 threads and their terminal runs are
/// candidates for a future re-entry import. This planner never treats changed
/// existing data as an append: both source generations must remain available.
fn reentry_delta<'a>(
    baseline: &DecodedStore,
    current: &'a DecodedStore,
) -> io::Result<ReentryDelta<'a>> {
    if !same_decoded(&baseline.assistants, &current.assistants)?
        || !same_decoded(&baseline.items, &current.items)?
        || !same_decoded(&baseline.crons, &current.crons)?
    {
        return Err(io::Error::other(
            "SOURCE changed outside independent threads; re-entry is unsupported",
        ));
    }
    let old = baseline
        .threads
        .iter()
        .map(|thread| (thread.thread_id.as_str(), thread))
        .collect::<BTreeMap<_, _>>();
    let new = current
        .threads
        .iter()
        .map(|thread| (thread.thread_id.as_str(), thread))
        .collect::<BTreeMap<_, _>>();
    if old.len() != baseline.threads.len() || new.len() != current.threads.len() {
        return Err(io::Error::other("SOURCE has duplicate thread IDs"));
    }
    for (id, original) in &old {
        let Some(candidate) = new.get(id) else {
            return Err(io::Error::other("baseline thread is missing from SOURCE"));
        };
        if !same_decoded(original, candidate)? {
            return Err(io::Error::other("baseline thread changed during rollback"));
        }
    }
    let mut added = Vec::new();
    let mut added_ids = BTreeSet::new();
    for thread in &current.threads {
        if old.contains_key(thread.thread_id.as_str()) {
            continue;
        }
        if matches!(classify(thread), ThreadDisposition::Unsupported { .. }) {
            return Err(io::Error::other("new SOURCE thread cannot be migrated"));
        }
        added_ids.insert(thread.thread_id.as_str());
        added.push(thread);
    }
    if added.is_empty() {
        return Err(io::Error::other("SOURCE has no independent new threads"));
    }
    let old_runs = baseline
        .runs
        .iter()
        .map(|run| (run.run_id.as_str(), run))
        .collect::<BTreeMap<_, _>>();
    let new_runs = current
        .runs
        .iter()
        .map(|run| (run.run_id.as_str(), run))
        .collect::<BTreeMap<_, _>>();
    if old_runs.len() != baseline.runs.len() || new_runs.len() != current.runs.len() {
        return Err(io::Error::other("SOURCE has duplicate run IDs"));
    }
    for (id, original) in &old_runs {
        let Some(candidate) = new_runs.get(id) else {
            return Err(io::Error::other("baseline run is missing from SOURCE"));
        };
        if !same_decoded(original, candidate)? {
            return Err(io::Error::other("baseline run changed during rollback"));
        }
    }
    let mut runs = Vec::new();
    for run in &current.runs {
        if old_runs.contains_key(run.run_id.as_str()) {
            continue;
        }
        if !added_ids.contains(run.thread_id.as_str()) {
            return Err(io::Error::other(
                "new SOURCE run does not belong to a new thread",
            ));
        }
        runs.push(run);
    }
    Ok(ReentryDelta {
        threads: added,
        runs,
    })
}

fn target_has_thread_data(target: &TargetDb, id: &str) -> io::Result<bool> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let row = client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM lgs_thread WHERE thread_id=$1) \
                 OR EXISTS (SELECT 1 FROM lgs_run WHERE thread_id=$1) \
                 OR EXISTS (SELECT 1 FROM checkpoints WHERE thread_id=$1) \
                 OR EXISTS (SELECT 1 FROM checkpoint_blobs WHERE thread_id=$1) \
                 OR EXISTS (SELECT 1 FROM checkpoint_writes WHERE thread_id=$1)",
                &[&id],
            )
            .await
            .map_err(io::Error::other)?;
        Ok(row.get(0))
    })
}

fn target_has_run_data(target: &TargetDb, id: &str) -> io::Result<bool> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let row = client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM lgs_run WHERE run_id=$1)",
                &[&id],
            )
            .await
            .map_err(io::Error::other)?;
        Ok(row.get(0))
    })
}

/// Eligibility check without import. Applying a delta needs its own durable intent,
/// target snapshot, collision recheck, import, and generation-linked receipt.
pub(super) fn plan_reentry(baseline: &Path, source: &Path, target: &TargetDb) -> io::Result<()> {
    let original = prepare_source(baseline)?;
    let current = prepare_source(source)?;
    if original.store.files == current.store.files {
        return Err(io::Error::other("SOURCE has not changed since migration"));
    }
    require_public_search_path(&target.uri)?;
    require_stopped(&target.uri, "target")?;
    require_meta_schema_current(target)?;
    verify(baseline, target)?;
    let added = reentry_delta(&original.decoded, &current.decoded)?;
    for thread in &added.threads {
        if target_has_thread_data(target, &thread.thread_id)? {
            return Err(io::Error::other(
                "new SOURCE thread collides with target data",
            ));
        }
    }
    for run in &added.runs {
        if target_has_run_data(target, &run.run_id)? {
            return Err(io::Error::other("new SOURCE run collides with target data"));
        }
    }
    if open_source(baseline)?.files != original.store.files
        || open_source(source)?.files != current.store.files
    {
        return Err(io::Error::other("SOURCE changed during re-entry planning"));
    }
    require_stopped(&target.uri, "target")?;
    println!(
        "re-entry plan: {} independent new thread(s), {} terminal run(s); no re-entry writes",
        added.threads.len(),
        added.runs.len()
    );
    Ok(())
}

#[cfg(test)]
mod reentry_tests {
    use super::*;

    fn store(threads: Vec<DecodedThread>) -> DecodedStore {
        DecodedStore {
            threads,
            assistants: Vec::new(),
            items: Vec::new(),
            crons: Vec::new(),
            runs: Vec::new(),
        }
    }

    fn empty_thread(id: &str) -> DecodedThread {
        DecodedThread {
            thread_id: id.into(),
            status: "idle".into(),
            created_at: "2026-12-30T00:00:00Z".into(),
            updated_at: "2026-12-30T00:00:00Z".into(),
            state_updated_at: "2026-12-30T00:00:00Z".into(),
            metadata: Map::new(),
            config: Value::Null,
            values: None,
            interrupts: None,
            error: None,
            checkpoints: Vec::new(),
            pending_leaf_writes: false,
            messages_readable: false,
        }
    }

    fn terminal_run(id: &str, thread_id: &str) -> Run {
        Run {
            run_id: id.into(),
            thread_id: thread_id.into(),
            assistant_id: "assistant".into(),
            metadata: Map::new(),
            status: RunStatus::Success,
            kwargs: json!({}),
            multitask_strategy: "reject".into(),
            created_at: "2026-12-30T00:00:00Z".into(),
            updated_at: "2026-12-30T00:00:00Z".into(),
            cancel_reason: None,
            cancel_action: None,
            attempt: 1,
            drains: 0,
            resume: false,
        }
    }

    #[test]
    fn plans_only_independent_new_threads() {
        let baseline = store(vec![empty_thread("original")]);
        let mut current = store(vec![empty_thread("original"), empty_thread("new")]);
        current.runs.push(terminal_run("new-run", "new"));
        let added = reentry_delta(&baseline, &current).expect("disjoint addition");
        assert_eq!(added.threads.len(), 1);
        assert_eq!(added.threads[0].thread_id, "new");
        assert_eq!(added.runs.len(), 1);
        assert_eq!(added.runs[0].run_id, "new-run");
    }

    #[test]
    fn refuses_changed_baseline_even_with_disjoint_addition() {
        let baseline = store(vec![empty_thread("original")]);
        let mut changed = empty_thread("original");
        changed.metadata.insert("marker".into(), json!("changed"));
        let current = store(vec![changed, empty_thread("new")]);
        assert!(
            reentry_delta(&baseline, &current)
                .err()
                .expect("changed baseline must fail")
                .to_string()
                .contains("baseline thread changed")
        );
    }

    #[test]
    fn refuses_non_thread_mutation_and_duplicate_ids() {
        let baseline = store(vec![empty_thread("original")]);
        let mut current = store(vec![empty_thread("original"), empty_thread("new")]);
        current.items.push(DecodedItem {
            namespace: vec!["new".into()],
            key: "entry".into(),
            value: Map::new(),
            created_at: "2026-12-30T00:00:00Z".into(),
            updated_at: "2026-12-30T00:00:00Z".into(),
        });
        assert!(
            reentry_delta(&baseline, &current)
                .err()
                .expect("non-thread mutation must fail")
                .to_string()
                .contains("outside independent threads")
        );
        current.items.clear();
        current.threads.push(empty_thread("new"));
        assert!(
            reentry_delta(&baseline, &current)
                .err()
                .expect("duplicate IDs must fail")
                .to_string()
                .contains("duplicate thread IDs")
        );
    }

    #[test]
    fn refuses_new_run_on_existing_thread() {
        let baseline = store(vec![empty_thread("original")]);
        let mut current = store(vec![empty_thread("original"), empty_thread("new")]);
        current.runs.push(terminal_run("new-run", "original"));
        assert!(
            reentry_delta(&baseline, &current)
                .err()
                .expect("new run on original thread must fail")
                .to_string()
                .contains("does not belong to a new thread")
        );
    }
}
