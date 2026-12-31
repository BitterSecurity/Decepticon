//! Eligibility checks for a stopped v2 rollback generation.

use super::*;

fn same_decoded<T: Serialize>(left: &T, right: &T) -> io::Result<bool> {
    Ok(serde_json::to_value(left).map_err(io::Error::other)?
        == serde_json::to_value(right).map_err(io::Error::other)?)
}

/// A closed vocabulary for diagnostics. Never format a source key or value.
fn changed_fields(a: &Value, b: &Value, fields: &mut BTreeSet<&'static str>) {
    if a == b {
        return;
    }
    let (Some(left), Some(right)) = (a.as_object(), b.as_object()) else {
        fields.insert("other");
        return;
    };
    for key in left
        .keys()
        .chain(right.keys().filter(|key| !left.contains_key(*key)))
    {
        if left.get(key) == right.get(key) {
            continue;
        }
        let label = match key.as_str() {
            "record" => {
                changed_fields(&a[key], &b[key], fields);
                continue;
            }
            "versions" => {
                if let (Some(old), Some(new)) = (a[key].as_array(), b[key].as_array()) {
                    if old.len() != new.len() {
                        fields.insert("history_length");
                    }
                    for (x, y) in old.iter().zip(new) {
                        changed_fields(x, y, fields);
                    }
                }
                "versions"
            }
            "created_at" => "created_at",
            "updated_at" => "updated_at",
            "source_ordinal" => "ordinal",
            "version" => "version",
            "config"
                if matches!((a[key].as_object(), b[key].as_object()), (Some(x), Some(y))
                if x.keys().chain(y.keys()).all(|k| k == "recursion_limit" || x.get(k) == y.get(k))) =>
            {
                "recursion_limit"
            }
            "config" => "config",
            "context" => "context",
            "metadata" => "metadata",
            "name" => "name",
            "description" => "description",
            "value" => "value",
            "schedule" | "timezone" | "next_run_date" | "end_time" => "schedule",
            _ => "other",
        };
        fields.insert(label);
    }
}

fn collection_change<'a, T: Serialize, K: Ord>(
    old: &'a [T],
    new: &'a [T],
    key: impl Fn(&'a T) -> K,
) -> io::Result<String> {
    let before = old
        .iter()
        .map(|row| (key(row), row))
        .collect::<BTreeMap<_, _>>();
    let after = new
        .iter()
        .map(|row| (key(row), row))
        .collect::<BTreeMap<_, _>>();
    let mut fields = BTreeSet::new();
    if before.len() != old.len() || after.len() != new.len() {
        fields.insert("duplicates");
    }
    if before.keys().ne(after.keys()) {
        fields.insert("membership");
    } else if old.iter().map(&key).ne(new.iter().map(&key)) {
        fields.insert("order");
    }
    let mut changed = 0;
    for (id, row) in before {
        if let Some(other) = after.get(&id) {
            let left = serde_json::to_value(row).map_err(io::Error::other)?;
            let right = serde_json::to_value(other).map_err(io::Error::other)?;
            if left != right {
                changed += 1;
                changed_fields(&left, &right, &mut fields);
            }
        }
    }
    let labels = fields.into_iter().collect::<Vec<_>>().join(",");
    Ok(format!(
        "{}/{}/{}[{}]",
        old.len(),
        new.len(),
        changed,
        labels
    ))
}

/// Recognize just the first restart of the complete, single-version v2.2.2
/// roster. The in-memory backend removes system rows while iterating, then
/// appends replacements and extra version-1 rows. These are real history.
fn restarted_system_versions(
    old: &[DecodedAssistant],
    new: &[DecodedAssistant],
) -> io::Result<Option<usize>> {
    let n = V2_2_2_DEFAULT_GRAPH_IDS.len();
    if old.len() != n || new.len() != n {
        return Ok(None);
    }
    let mut defaults = V2_2_2_DEFAULT_GRAPH_IDS
        .iter()
        .map(|graph| v2_2_2_default_assistant_id(graph))
        .collect::<BTreeSet<_>>();
    for (i, seed) in old.iter().enumerate() {
        if !defaults.remove(&seed.id)
            || seed.record["metadata"] != json!({"created_by":"system"})
            || seed.record["version"] != 1
            || seed.record["created_at"] != seed.record["updated_at"]
            || seed.versions.len() != 1
            || seed.versions[0].source_ordinal != i as i64
            || !version_matches_current(seed, &seed.versions[0])
        {
            return Ok(None);
        }
    }
    let (kept, appended) = new.split_at(n / 2);
    for (seed, current) in old.iter().skip(1).step_by(2).zip(kept) {
        if !same_decoded(seed, current)? {
            return Ok(None);
        }
    }
    let mut removed = old
        .iter()
        .step_by(2)
        .map(|row| (&row.id, row))
        .collect::<BTreeMap<_, _>>();
    for (offset, current) in appended.iter().enumerate() {
        let Some(seed) = removed.remove(&current.id) else {
            return Ok(None);
        };
        let [first, last] = current.versions.as_slice() else {
            return Ok(None);
        };
        let created = |row: &DecodedAssistant| {
            row.record["created_at"]
                .as_str()
                .and_then(quantum_agent_api::crons::parse_iso)
        };
        if !same_decoded(&seed.versions[0], first)?
            || last.source_ordinal != (n + offset) as i64
            || !version_matches_current(current, last)
            || !matches!((created(current), created(seed)), (Some(a), Some(b)) if a > b)
        {
            return Ok(None);
        }
        let mut expected = seed.record.clone();
        expected["created_at"] = current.record["created_at"].clone();
        expected["updated_at"] = current.record["created_at"].clone();
        if expected != current.record {
            return Ok(None);
        }
    }
    Ok(Some(appended.len()))
}

fn version_matches_current(row: &DecodedAssistant, version: &DecodedAssistantVersion) -> bool {
    let Some(mut record) = row.record.as_object().cloned() else {
        return false;
    };
    record.remove("assistant_id");
    record.remove("updated_at");
    version.version == 1 && version.record == Value::Object(record)
}

// Quantum starts a fresh ordinal sequence for each version number. A new
// version at ordinal zero may sort before the imported v1 row. Never pair
// target rows with source rows by their position in that result.
fn target_history_summary(
    original: &[DecodedAssistant],
    actual: &[DecodedAssistant],
) -> io::Result<String> {
    fn index(rows: &[DecodedAssistant]) -> io::Result<BTreeMap<&str, &DecodedAssistant>> {
        let mut result = BTreeMap::new();
        for row in rows {
            if result.insert(row.id.as_str(), row).is_some() {
                return Err(io::Error::other("duplicate target comparison key"));
            }
        }
        Ok(result)
    }
    let before = index(original)?;
    let after = index(actual)?;
    let mut fields = BTreeSet::new();
    let (mut changed, mut added, mut missing, mut modified) = (0usize, 0usize, 0usize, 0usize);
    for (id, seed) in before {
        let Some(current) = after.get(id) else {
            fields.insert("membership");
            missing += seed.versions.len();
            continue;
        };
        let old = indexed_versions(&seed.versions)?;
        let new = indexed_versions(&current.versions)?;
        let key = |v: &DecodedAssistantVersion| (v.version, v.source_ordinal);
        let reordered = old == new
            && seed
                .versions
                .iter()
                .map(key)
                .ne(current.versions.iter().map(key));
        if reordered {
            fields.insert("order");
        }
        if seed.record != current.record || old != new || reordered {
            changed += 1;
            changed_fields(&seed.record, &current.record, &mut fields);
        }
        if old != new {
            fields.insert("versions");
            if old.len() != new.len() {
                fields.insert("history_length");
            }
            for (key, record) in &old {
                match new.get(key) {
                    None => missing += 1,
                    Some(value) if value != record => modified += 1,
                    _ => {}
                }
            }
            added += new.keys().filter(|key| !old.contains_key(key)).count();
        }
    }
    let labels = fields.into_iter().collect::<Vec<_>>().join(",");
    Ok(format!(
        "{}/{}/{changed}[{labels}] versions added={added} missing={missing} modified={modified}",
        original.len(),
        actual.len()
    ))
}

fn indexed_versions(rows: &[DecodedAssistantVersion]) -> io::Result<BTreeMap<(i32, i64), &Value>> {
    let mut result = BTreeMap::new();
    for row in rows {
        if result
            .insert((row.version, row.source_ordinal), &row.record)
            .is_some()
        {
            return Err(io::Error::other("duplicate target comparison key"));
        }
    }
    Ok(result)
}

// The authenticated journal proves the target state, not the identity of the
// writer. Admit only a single description edit of an original system default.
// Rebuild the entire expected row and version, including nulls and timestamps.
fn description_extension(seed: &DecodedAssistant, target: &DecodedAssistant) -> bool {
    let Ok(row) = serde_json::from_value::<Assistant>(target.record.clone()) else {
        return false;
    };
    let Some(added) = target.versions.iter().find(|v| v.version == 2) else {
        return false;
    };
    let mut expected = seed.record.clone();
    expected["description"] = json!(row.description);
    expected["version"] = json!(2);
    expected["updated_at"] = json!(row.updated_at);
    target.versions.len() == 2
        && added.source_ordinal == 0
        && seed.record["description"] != expected["description"]
        && expected == target.record
        && json!(row.current_version()) == added.record
        && quantum_agent_api::crons::parse_iso(&row.updated_at)
            .zip(quantum_agent_api::crons::parse_iso(&row.created_at))
            .is_some_and(|(updated, created)| updated > created)
}

/// Called only after restarted_system_versions established the complete
/// original roster and the exact v2 restart. Keep both current records and
/// their distinct ordered version lists. No latest-version selection here.
fn separate_histories(
    original: &[DecodedAssistant],
    rollback: &[DecodedAssistant],
    target: &[DecodedAssistant],
) -> io::Result<Option<usize>> {
    if original.len() != target.len() || rollback.len() != original.len() {
        return Ok(None);
    }
    let sources = rollback
        .iter()
        .map(|row| (&row.id, row))
        .collect::<BTreeMap<_, _>>();
    let mut extensions = 0;
    for (seed, live) in original.iter().zip(target) {
        let Some(source) = sources.get(&seed.id) else {
            return Ok(None);
        };
        if seed.id != live.id {
            return Ok(None);
        }
        let base = indexed_versions(&seed.versions)?;
        let left = indexed_versions(&source.versions)?;
        let right = indexed_versions(&live.versions)?;
        if base
            .iter()
            .any(|(key, value)| left.get(key) != Some(value) || right.get(key) != Some(value))
        {
            return Ok(None);
        }
        if !same_decoded(seed, live)? {
            if !description_extension(seed, live) {
                return Ok(None);
            }
            extensions += 1;
        }
        // Both sides must project back exactly, with only baseline keys
        // shared. Equal payloads at a new common key still constitute a fork.
        let mut union = left;
        for (key, record) in right {
            if !base.contains_key(&key) && union.insert(key, record).is_some() {
                return Ok(None);
            }
        }
        for view in [*source, live] {
            if !view
                .versions
                .iter()
                .all(|v| union.get(&(v.version, v.source_ordinal)) == Some(&&v.record))
            {
                return Ok(None);
            }
        }
    }
    Ok(Some(extensions))
}

/// Read only the original roster. Other assistants may have been added on
/// the target. Never interpolate target values or server errors into reports.
async fn compare_target_roster(
    client: &tokio_postgres::Client,
    original: &[DecodedAssistant],
    rollback: &[DecodedAssistant],
) -> io::Result<usize> {
    let mut actual = Vec::with_capacity(original.len());
    for seed in original {
        let Some(row) = client
            .query_opt(
                "SELECT COALESCE(doc::jsonb, data) FROM lgs_assistant WHERE assistant_id=$1",
                &[&seed.id],
            )
            .await
            .map_err(|_| io::Error::other("cannot read target assistant records"))?
        else {
            continue;
        };
        let record = row
            .try_get(0)
            .map_err(|_| io::Error::other("invalid target assistant record"))?;
        let rows = client.query(
            "SELECT version, ordinal, COALESCE(doc::jsonb, data) FROM lgs_assistant_version WHERE assistant_id=$1 ORDER BY ordinal, version",
            &[&seed.id],
        ).await.map_err(|_| io::Error::other("cannot read target assistant versions"))?;
        let mut versions = Vec::with_capacity(rows.len());
        for row in rows {
            let invalid = |_| io::Error::other("invalid target assistant version");
            versions.push(DecodedAssistantVersion {
                version: row.try_get(0).map_err(invalid)?,
                source_ordinal: row.try_get(1).map_err(invalid)?,
                record: row.try_get(2).map_err(invalid)?,
            });
        }
        actual.push(DecodedAssistant {
            id: seed.id.clone(),
            record,
            versions,
        });
    }
    let Some(extensions) = separate_histories(original, rollback, &actual)? else {
        let summary = target_history_summary(original, &actual)?;
        return Err(io::Error::other(format!(
            "target assistants={summary}; preserve both histories and review changes before re-entry"
        )));
    };
    // Validate the original version order and each selected live version.
    verify_assistants(client, original, extensions == 0)
        .await
        .map_err(|_| io::Error::other("target assistant validation failed"))?;
    Ok(extensions)
}

fn plan_target_histories(
    target: &TargetDb,
    original: &[DecodedAssistant],
    rollback: &[DecodedAssistant],
) -> io::Result<usize> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (mut client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(|_| io::Error::other("cannot connect to target for assistant comparison"))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let snapshot = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(|_| io::Error::other("cannot open target assistant snapshot"))?;
        let result = compare_target_roster(snapshot.client(), original, rollback).await;
        snapshot
            .rollback()
            .await
            .map_err(|_| io::Error::other("cannot close target assistant snapshot"))?;
        result
    })
}

struct ReentryDelta<'a> {
    registered_versions: usize,
    threads: Vec<&'a DecodedThread>,
    runs: Vec<&'a Run>,
}

/// Only independent, newly created v2 threads and their terminal runs are
/// candidates for a future re-entry import. This planner never treats changed
/// existing data as an append: both source generations must remain available.
fn reentry_delta<'a>(
    baseline: &DecodedStore,
    current: &'a DecodedStore,
) -> io::Result<ReentryDelta<'a>> {
    let registrations = if same_decoded(&baseline.assistants, &current.assistants)? {
        Some(0)
    } else {
        restarted_system_versions(&baseline.assistants, &current.assistants)?
    };
    if registrations.is_none()
        || !same_decoded(&baseline.items, &current.items)?
        || !same_decoded(&baseline.crons, &current.crons)?
    {
        let assistants = collection_change(&baseline.assistants, &current.assistants, |a| &a.id)?;
        let items = collection_change(&baseline.items, &current.items, |i| (&i.namespace, &i.key))?;
        let crons = collection_change(&baseline.crons, &current.crons, |c| &c.cron_id)?;
        return Err(io::Error::other(format!(
            "SOURCE changed outside independent threads: assistants={assistants} items={items} crons={crons}"
        )));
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
        registered_versions: registrations.expect("validated registration history"),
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

/// v2 can drop retry counters when it reopens a completed chat. For planning
/// only, compare the entire decoded pickle row before borrowing its verified
/// baseline attempt. Never fill a counter for a new run or overwrite a live one.
pub(super) fn compare_missing_counts(
    original: &PreparedSource,
    current: &BTreeMap<HashableValue, PickleValue>,
    counts: &mut BTreeMap<uuid::Uuid, u32>,
) -> io::Result<()> {
    let bytes = fs::read(original.store.dir.join(OPS))?;
    if original.before.get(OPS) != Some(&hex(&Sha256::digest(&bytes))) {
        return Err(io::Error::other(
            "baseline ops changed during re-entry planning",
        ));
    }
    let saved = unpickle(&bytes).map_err(decode_error)?;
    let saved = pickle_dict(&saved).ok_or_else(|| decode_error("invalid baseline ops"))?;
    let Some(PickleValue::List(old)) = dict_get(saved, "runs") else {
        return Err(decode_error("invalid baseline runs"));
    };
    let Some(PickleValue::List(new)) = dict_get(current, "runs") else {
        return Err(decode_error("ops runs is not a list"));
    };
    if old.len() != original.decoded.runs.len() {
        return Err(decode_error("baseline run inventory mismatch"));
    }
    let mut indexed = BTreeMap::new();
    for row in new {
        let id = pickle_dict(row)
            .and_then(|fields| dict_get(fields, "run_id"))
            .ok_or_else(|| decode_error("terminal run ID is missing"))?;
        if indexed.insert(run_uuid(id)?, row).is_some() {
            return Err(decode_error("duplicate terminal run ID"));
        }
    }
    for (row, run) in old.iter().zip(&original.decoded.runs) {
        let id = uuid::Uuid::parse_str(&run.run_id)
            .map_err(|_| decode_error("invalid baseline run ID"))?;
        if let std::collections::btree_map::Entry::Vacant(entry) = counts.entry(id) {
            if indexed.get(&id).copied() != Some(row) {
                return Err(io::Error::other("baseline run changed during rollback"));
            }
            entry.insert(run.attempt);
        }
    }
    Ok(())
}

fn verified_pair(
    baseline: &Path,
    source: &Path,
    target: &TargetDb,
) -> io::Result<(PreparedSource, PreparedSource)> {
    let original = prepare_source(baseline)?;
    require_public_search_path(&target.uri)?;
    require_stopped(&target.uri, "target")?;
    if verify_with_report(baseline, target, false)? != original.store.files {
        return Err(io::Error::other(
            "baseline source differs from verified receipt",
        ));
    }
    let current = prepare_with_baseline(source, Some(&original))?;
    Ok((original, current))
}

/// Recover only a complete counter-file loss. Never overwrite a nonempty
/// counter set or infer attempts for a new run. The two source directories
/// stay read-only. This says nothing about merging histories into the target.
pub(super) fn check_retry_recovery(
    baseline: &Path,
    source: &Path,
    target: &TargetDb,
    output_parent: Option<&Path>,
) -> io::Result<()> {
    const RETRY: &str = ".langgraph_retry_counter.pckl";
    let (original, current) = verified_pair(baseline, source, target)?;
    let count = original.decoded.runs.len();
    // With an empty retry dict, prepare_with_baseline already required an
    // exact match of every full pickle run by ID before borrowing any count.
    let work = if let Some(parent) = output_parent {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let path = std::path::absolute(parent)?;
        let parent = fs::canonicalize(&path)?;
        let metadata = fs::metadata(&parent)?;
        #[cfg(unix)]
        let private = metadata.permissions().mode() & 0o777 == 0o700;
        #[cfg(not(unix))]
        let private = false;
        if path != parent
            || !metadata.is_dir()
            || !private
            || parent.starts_with(fs::canonicalize(baseline)?)
            || parent.starts_with(fs::canonicalize(source)?)
        {
            return Err(io::Error::other(
                "OUTPUT_PARENT must be a private directory outside both inputs; use a fresh mode 0700 directory without symlinks",
            ));
        }
        WorkDir::create_in(&parent)?
    } else {
        WorkDir::create()?
    };
    copy_store(&current.store.dir, &work.source)?;
    if open_source(&work.source)?.files != current.store.files {
        return Err(io::Error::other("rollback copy differs from SOURCE"));
    }
    let retry = work.source.join(RETRY);
    if count == 0
        || current.decoded.runs.len() != count
        || !decode_run_retry_counts(&load_pickle(&retry)?)?.is_empty()
    {
        return Err(io::Error::other(
            "retry recovery requires unchanged runs and an empty counter file; preserve both sources",
        ));
    }
    let bytes = fs::read(original.store.dir.join(RETRY))?;
    if original.before.get(RETRY) != Some(&hex(&Sha256::digest(&bytes))) {
        return Err(io::Error::other(
            "baseline retry file changed during recovery",
        ));
    }
    fs::write(&retry, &bytes)?;
    // Ordinary preparation has no baseline fallback. Compare every decoded
    // collection, including the exact attempt count, to the verified pair.
    let recovered = prepare_source(&work.source)?;
    let mut expected = current.before.clone();
    expected.insert(RETRY.to_owned(), hex(&Sha256::digest(&bytes)));
    if recovered.before != expected || !same_decoded(&recovered.decoded, &current.decoded)? {
        return Err(io::Error::other(
            "recovered copy differs from the verified rollback data",
        ));
    }

    if open_source(baseline)?.files != original.store.files
        || open_source(source)?.files != current.store.files
    {
        return Err(io::Error::other("SOURCE changed during retry recovery"));
    }
    require_stopped(&target.uri, "target")?;
    if output_parent.is_some() {
        // Publish only after both inputs and the stopped target have been rechecked.
        // A process interrupted before this point leaves no named recovery copy.
        if open_source(&work.source)?.files != recovered.store.files {
            return Err(io::Error::other(
                "staged files changed during retry recovery",
            ));
        }
        let root = work._root.path();
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("invalid generated directory name"))?
            .to_owned();
        fs::rename(&work.source, root.join("recovered"))?;
        let _ = work._root.keep();
        println!("{name}/recovered");
        return Ok(());
    }
    work._root.close()?;
    println!(
        "temporary copy passed preflight with {count} baseline counter(s); no source or target writes"
    );
    Ok(())
}

/// Eligibility check without import. Applying a delta needs its own durable intent,
/// target snapshot, collision recheck, import, and generation-linked receipt.
pub(super) fn plan_reentry(baseline: &Path, source: &Path, target: &TargetDb) -> io::Result<()> {
    let (original, current) = verified_pair(baseline, source, target)?;
    if original.store.files == current.store.files {
        return Err(io::Error::other("SOURCE has not changed since migration"));
    }
    let added = reentry_delta(&original.decoded, &current.decoded)?;
    let extensions = if added.registered_versions > 0 {
        plan_target_histories(
            target,
            &original.decoded.assistants,
            &current.decoded.assistants,
        )?
    } else {
        0
    };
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
    if extensions > 0 {
        verify_assistant_import_anchor(target, &source_manifest_sha256(&original.store.files)?)?;
    }
    require_stopped(&target.uri, "target")?;
    if extensions > 0 {
        println!(
            "keep {extensions} target description version(s) separately; no shared current selection"
        );
    }
    if added.registered_versions > 0 {
        println!(
            "preserve {} re-registered system version(s) separately",
            added.registered_versions
        );
    }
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

    #[test]
    fn refuses_changed_original_run_even_with_new_thread() {
        let mut baseline = store(vec![empty_thread("original")]);
        baseline.runs.push(terminal_run("original-run", "original"));
        let mut current = store(vec![empty_thread("original"), empty_thread("new")]);
        let mut changed = terminal_run("original-run", "original");
        changed.attempt = 2;
        current.runs.push(changed);
        assert!(
            reentry_delta(&baseline, &current)
                .err()
                .expect("original run mutation must fail")
                .to_string()
                .contains("baseline run changed")
        );
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn separated_history_requires_an_intact_base_and_exact_description_version() {
        let mut row = Assistant {
            assistant_id: "fixture".into(),
            graph_id: "fixture".into(),
            config: json!({}),
            context: json!({}),
            metadata: Map::new(),
            name: "fixture".into(),
            description: None,
            created_at: "2026-12-30T00:00:00Z".into(),
            updated_at: "2026-12-30T00:00:00Z".into(),
            version: 1,
        };
        let version = |a: &Assistant, ordinal| DecodedAssistantVersion {
            version: a.version as i32,
            source_ordinal: ordinal,
            record: json!(a.current_version()),
        };
        let seed = || DecodedAssistant {
            id: row.assistant_id.clone(),
            record: json!(row),
            versions: vec![version(&row, 7)],
        };
        let base = [seed()];
        let mut rollback = [seed()];
        let mut live = [seed()];
        row.updated_at = "2026-12-31T00:00:00Z".into();
        row.created_at = row.updated_at.clone();
        rollback[0].record = json!(row);
        rollback[0].versions.push(version(&row, 21));
        row.created_at = "2026-12-30T00:00:00Z".into();
        row.description = Some("changed".into());
        row.version = 2;
        live[0].record = json!(row);
        live[0].versions.insert(0, version(&row, 0));
        let check = |live: &[DecodedAssistant]| separate_histories(&base, &rollback, live).unwrap();
        assert_eq!(check(&live), Some(1));
        assert_eq!(check(&[]), None);
        let original = json!(live);
        for pointer in [
            "/0/record/config",
            "/0/record/context",
            "/0/record/name",
            "/0/versions/0/record/description",
            "/0/versions/0/record/created_at",
            "/0/versions/1/record/name",
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("other");
            assert_eq!(
                check(&serde_json::from_value::<Vec<DecodedAssistant>>(changed).unwrap()),
                None
            );
        }
        live[0].versions[0].source_ordinal = 1;
        assert_eq!(check(&live), None);
        live[0].versions[0].source_ordinal = 0;
        live[0].versions.pop();
        assert_eq!(check(&live), None);
    }

    #[test]
    fn target_history_uses_version_and_ordinal_within_each_assistant() {
        let version = |version, source_ordinal, marker: &str| DecodedAssistantVersion {
            version,
            source_ordinal,
            record: json!({"created_at":marker}),
        };
        let row = |id: &str, versions| DecodedAssistant {
            id: id.to_owned(),
            record: json!({}),
            versions,
        };
        let old = [
            row("a", vec![version(1, 7, "old")]),
            row("b", vec![version(1, 7, "other")]),
        ];
        let mut new = [
            row("a", vec![version(2, 0, "secret"), version(1, 7, "old")]),
            row("b", vec![version(1, 7, "other")]),
        ];
        assert_eq!(
            target_history_summary(&old, &new).unwrap(),
            "2/2/1[history_length,versions] versions added=1 missing=0 modified=0"
        );
        new[1].versions[0].record = json!({"private":"secret"});
        new[0].versions[1].source_ordinal = 8;
        assert_eq!(
            target_history_summary(&old, &new).unwrap(),
            "2/2/2[history_length,versions] versions added=2 missing=1 modified=1"
        );
        new[0].versions.push(version(1, 8, "duplicate"));
        assert!(target_history_summary(&old, &new).is_err());
        assert_eq!(
            target_history_summary(&old, &new[1..]).unwrap(),
            "2/1/1[membership,versions] versions added=0 missing=1 modified=1"
        );
    }

    #[test]
    fn aggregates_changes_without_source_fields_or_values() {
        let row = |id: &str, time: &str| DecodedAssistant {
            id: id.to_owned(),
            record: json!({"updated_at":time, "metadata":{"private-key":time}}),
            versions: vec![DecodedAssistantVersion {
                version: 1,
                source_ordinal: 0,
                record: json!({"created_at":time,"private-field":time}),
            }],
        };
        let old = [row("private-id", "old"), row("removed", "old")];
        let new = [row("private-id", "secret"), row("added", "new")];
        let summary = collection_change(&old, &new, |a| &a.id).unwrap();
        assert_eq!(
            summary,
            "2/2/1[created_at,membership,metadata,other,updated_at,versions]"
        );
        let reversed = [row("removed", "old"), row("private-id", "old")];
        assert_eq!(
            collection_change(&old, &reversed, |a| &a.id).unwrap(),
            "2/2/0[order]"
        );
    }
}
