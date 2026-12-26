//! User checkpointers (`BaseCheckpointSaver` subclasses upstream): implement
//! [`BaseCheckpointSaver`] and run graphs on `Saver::from_base(Arc::new(my_saver))`.
//!
//! The trait is the public checkpointer contract (`get_tuple`, `list`, `put`, `put_writes`, and
//! the optional `delete_thread`, `delete_for_runs`, `copy_thread`, `prune`,
//! `get_delta_channel_history`), with values in serialized form ([`Typed`]) as upstream savers
//! receive them. The engine talks to a custom saver through it ([`Saver::from_base`]); the built-in
//! savers implement [`CheckpointSaver`] on their own storage.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::*;
use crate::BoxFut;

/// The checkpointer contract (`langgraph.checkpoint.base.BaseCheckpointSaver`).
pub trait BaseCheckpointSaver: Send + Sync + 'static {
    /// Optional authoritative messages-only checkpoint projection. Existing
    /// implementations remain source-compatible; no unbounded fallback is used.
    fn messages_tuple(
        &self,
        _config: CheckpointConfig,
        _channels: Vec<String>,
    ) -> BoxFut<Result<Option<CheckpointTuple>, Error>> {
        Box::pin(async {
            Err(fail(
                "NotImplementedError",
                "messages-only checkpoint reads are not supported by this saver",
            ))
        })
    }
    /// `get_tuple(config)`: the given checkpoint, or the namespace's latest without an id.
    fn get_tuple(&self, config: CheckpointConfig)
    -> BoxFut<Result<Option<CheckpointTuple>, Error>>;
    /// `list(config, filter=…, before=…, limit=…)`: newest first.
    fn list(
        &self,
        config: Option<CheckpointConfig>,
        filter: Option<Map<String, Value>>,
        before: Option<CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFut<Result<Vec<CheckpointTuple>, Error>>;
    /// `put(config, checkpoint, metadata, new_versions)`: the stored checkpoint's config.
    fn put(
        &self,
        config: CheckpointConfig,
        checkpoint: Checkpoint,
        metadata: Value,
        new_versions: IndexMap<String, Value>,
    ) -> BoxFut<Result<CheckpointConfig, Error>>;
    /// `put_writes(config, writes, task_id, task_path)`.
    fn put_writes(
        &self,
        config: CheckpointConfig,
        writes: Vec<(String, Typed)>,
        task_id: String,
        task_path: String,
    ) -> BoxFut<Result<(), Error>>;
    /// `delete_thread(thread_id)` (upstream: `NotImplementedError` unless overridden).
    fn delete_thread(&self, _thread_id: String) -> BoxFut<Result<(), Error>> {
        Box::pin(async { Err(fail("NotImplementedError", "delete_thread")) })
    }
    /// `delete_for_runs(run_ids)`.
    fn delete_for_runs(&self, _run_ids: Vec<String>) -> BoxFut<Result<(), Error>> {
        Box::pin(async { Err(fail("NotImplementedError", "delete_for_runs")) })
    }
    /// `copy_thread(source, target)`.
    fn copy_thread(&self, _source: String, _target: String) -> BoxFut<Result<(), Error>> {
        Box::pin(async { Err(fail("NotImplementedError", "copy_thread")) })
    }
    /// `prune(thread_ids, strategy)`.
    fn prune(
        &self,
        _thread_ids: Vec<String>,
        _strategy: PruneStrategy,
    ) -> BoxFut<Result<(), Error>> {
        Box::pin(async { Err(fail("NotImplementedError", "prune")) })
    }
    /// The serializer for channel values and writes (`serde`): engine values go through it.
    fn serde(&self) -> Serde {
        Serde::default()
    }
    /// `get_delta_channel_history(config, channels)` overridden (e.g. one query instead of the
    /// parent walk). `None` (the default) uses [`default_delta_channel_history`] over
    /// `get_tuple`, as upstream's base class does.
    fn get_delta_channel_history(
        self: Arc<Self>,
        _config: CheckpointConfig,
        _channels: Vec<String>,
    ) -> Option<BoxFut<Result<IndexMap<String, DeltaHistory>, Error>>> {
        None
    }
}

/// `get_delta_channel_history(config, channels)` over the public contract, as upstream's default:
/// walk `parent_config` from the target's parent, collecting each channel's writes (newest
/// checkpoint first, then reversed) until an ancestor stores the channel's value (`seed`).
pub async fn default_delta_channel_history(
    saver: &dyn BaseCheckpointSaver,
    config: &CheckpointConfig,
    channels: &[String],
) -> Result<IndexMap<String, DeltaHistory>, Error> {
    let mut out: IndexMap<String, DeltaHistory> = channels
        .iter()
        .map(|c| (c.clone(), DeltaHistory::default()))
        .collect();
    if channels.is_empty() {
        return Ok(out);
    }
    let mut collected: IndexMap<String, Vec<PendingWrite>> =
        channels.iter().map(|c| (c.clone(), Vec::new())).collect();
    let mut remaining: std::collections::BTreeSet<String> = channels.iter().cloned().collect();
    let mut cursor = saver
        .get_tuple(config.clone())
        .await?
        .and_then(|t| t.parent_config);
    while let Some(cfg) = cursor {
        if remaining.is_empty() {
            break;
        }
        let Some(tup) = saver.get_tuple(cfg).await? else {
            break;
        };
        for w in tup.pending_writes.iter().rev() {
            if remaining.contains(&w.channel) {
                collected[&w.channel].push(w.clone());
            }
        }
        for ch in remaining.clone() {
            if let Some(v) = tup.checkpoint.channel_values.get(&ch) {
                out[&ch].seed = Some(v.clone());
                remaining.remove(&ch);
            }
        }
        cursor = tup.parent_config;
    }
    for (ch, mut ws) in collected {
        ws.reverse();
        out[&ch].writes = ws;
    }
    Ok(out)
}

/// A custom saver's checkpoint tuple as the engine loads it.
pub(crate) fn loaded_of(t: CheckpointTuple, serde: &Serde) -> Loaded {
    let cp = t.checkpoint;
    let versions = Value::Object(cp.channel_versions.into_iter().collect());
    let seen = Value::Object(
        cp.versions_seen
            .into_iter()
            .map(|(k, v)| (k, Value::Object(v.into_iter().collect())))
            .collect(),
    );
    Loaded {
        parent: t.parent_config.and_then(|p| p.checkpoint_id),
        ckpt: Ckpt::from_stored(
            cp.id,
            cp.ts,
            Some(&versions),
            Some(&seen),
            cp.updated_channels,
        ),
        meta: t.metadata,
        values: cp
            .channel_values
            .iter()
            .filter(|(_, v)| !v.is_empty_marker())
            .map(|(k, v)| (k.clone(), serde.load(v)))
            .collect(),
        pending: t
            .pending_writes
            .into_iter()
            .map(|w| (w.task_id, w.channel, serde.load(&w.value)))
            .collect(),
    }
}

/// The engine's checkpoint in the public form a custom saver stores.
pub(crate) fn checkpoint_of(ck: &Ckpt, values: &[(String, CVal)], serde: &Serde) -> Checkpoint {
    Checkpoint {
        v: 4,
        id: ck.id.clone(),
        ts: ck.ts.text(),
        channel_values: values
            .iter()
            .map(|(k, v)| (k.clone(), serde.dump(k, v)))
            .collect(),
        channel_versions: ck.versions_json().into_iter().collect(),
        versions_seen: ck
            .seen_json()
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    v.as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                )
            })
            .collect(),
        updated_channels: ck.updated.clone(),
        extra: Map::new(),
    }
}

pub(crate) struct BaseSaver(pub(crate) Arc<dyn BaseCheckpointSaver>);

impl CheckpointSaver for BaseSaver {
    fn messages_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        self.0.messages_tuple(config.clone(), channels.to_vec())
    }

    fn put<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        ck: &'a Ckpt,
        meta: &'a Value,
        values: &'a [(String, CVal)],
        new_versions: &'a [(String, Version)],
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        let s = self.0.serde();
        let nv = new_versions
            .iter()
            .map(|(k, v)| (k.clone(), ck.ver_json(*v)))
            .collect();
        let f = self.0.put(
            CheckpointConfig::new(thread, ns, parent),
            checkpoint_of(ck, values, &s),
            meta.clone(),
            nv,
        );
        Box::pin(async move { f.await.map(|_| ()) })
    }
    fn put_writes<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        ckpt_id: &'a str,
        task_id: &'a str,
        writes: &'a [(String, CVal)],
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        let s = self.0.serde();
        let w = writes
            .iter()
            .map(|(ch, v)| (ch.clone(), s.dump(ch, v)))
            .collect();
        self.0.put_writes(
            CheckpointConfig::new(thread, ns, Some(ckpt_id)),
            w,
            task_id.to_string(),
            task_path.to_string(),
        )
    }
    fn get<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        let f = self
            .0
            .get_tuple(CheckpointConfig::new(thread, ns, Some(id)));
        Box::pin(async move { Ok(f.await?.map(|t| loaded_of(t, &self.0.serde()))) })
    }
    fn latest<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        let f = self.0.get_tuple(CheckpointConfig::new(thread, ns, None));
        Box::pin(async move { Ok(f.await?.map(|t| loaded_of(t, &self.0.serde()))) })
    }
    fn list<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a str>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<Loaded>, Error>> {
        let before = before.map(|b| CheckpointConfig::new(thread, ns, Some(b)));
        let f = self.0.list(
            Some(CheckpointConfig::new(thread, ns, None)),
            filter.cloned(),
            before,
            limit,
        );
        Box::pin(async move {
            let s = self.0.serde();
            Ok(f.await?.into_iter().map(|t| loaded_of(t, &s)).collect())
        })
    }
    fn get_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        self.0.get_tuple(config.clone())
    }
    fn list_tuples<'a>(
        &'a self,
        config: Option<&'a CheckpointConfig>,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<CheckpointTuple>, Error>> {
        self.0
            .list(config.cloned(), filter.cloned(), before.cloned(), limit)
    }
    fn put_checkpoint<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        checkpoint: Checkpoint,
        meta: Value,
        new_versions: &'a IndexMap<String, Value>,
    ) -> BoxFuture<'a, Result<CheckpointConfig, Error>> {
        self.0
            .put(config.clone(), checkpoint, meta, new_versions.clone())
    }
    fn put_writes_typed<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        writes: &'a [(String, Typed)],
        task_id: &'a str,
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.0.put_writes(
            config.clone(),
            writes.to_vec(),
            task_id.to_string(),
            task_path.to_string(),
        )
    }
    fn delete_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        self.0.delete_thread(thread_id.to_string())
    }
    fn delete_for_runs<'a>(&'a self, run_ids: &'a [String]) -> BoxFuture<'a, Result<(), Error>> {
        self.0.delete_for_runs(run_ids.to_vec())
    }
    fn copy_thread<'a>(
        &'a self,
        source: &'a str,
        target: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.0.copy_thread(source.to_string(), target.to_string())
    }
    fn prune<'a>(
        &'a self,
        thread_ids: &'a [String],
        strategy: PruneStrategy,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.0.prune(thread_ids.to_vec(), strategy)
    }
    fn delta_channel_history<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<IndexMap<String, DeltaHistory>, Error>> {
        Box::pin(async move {
            if let Some(f) = self
                .0
                .clone()
                .get_delta_channel_history(config.clone(), channels.to_vec())
            {
                return f.await;
            }
            default_delta_channel_history(&*self.0, config, channels).await
        })
    }
    fn serde(&self) -> Option<Serde> {
        Some(self.0.serde())
    }
}

/// A small checkpointer written only against [`BaseCheckpointSaver`] (like a user's custom
/// saver): checkpoints in a sorted map per (thread, namespace), writes per checkpoint. It is
/// the reference example of the trait and runs the checkpoint conformance suite.
#[derive(Default)]
pub struct ExampleSaver {
    inner: std::sync::Mutex<ExampleInner>,
}

/// One stored checkpoint: (checkpoint, metadata, parent id).
type ExampleEntry = (Checkpoint, Value, Option<String>);
/// One stored write: (task id, idx, channel, value, task path).
type ExampleWrite = (String, i64, String, Typed, String);

#[derive(Default)]
struct ExampleInner {
    /// thread → namespace → checkpoint id (ordered) → entry
    cps: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, ExampleEntry>>,
    >,
    writes: std::collections::HashMap<(String, String, String), Vec<ExampleWrite>>,
}

impl ExampleInner {
    fn tuple(&self, thread: &str, ns: &str, id: &str, e: &ExampleEntry) -> CheckpointTuple {
        let mut ws: Vec<&ExampleWrite> = self
            .writes
            .get(&(thread.into(), ns.into(), id.into()))
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        // `writes_sort_key`: (task path, task id, idx)
        ws.sort_by(|a, b| (&a.4, &a.0, a.1).cmp(&(&b.4, &b.0, b.1)));
        CheckpointTuple {
            config: CheckpointConfig::new(thread, ns, Some(id)),
            checkpoint: e.0.clone(),
            metadata: e.1.clone(),
            parent_config: e
                .2
                .as_deref()
                .map(|p| CheckpointConfig::new(thread, ns, Some(p))),
            pending_writes: ws
                .into_iter()
                .map(|w| PendingWrite {
                    task_id: w.0.clone(),
                    channel: w.2.clone(),
                    value: w.3.clone(),
                })
                .collect(),
        }
    }
}

impl BaseCheckpointSaver for ExampleSaver {
    fn get_tuple(
        &self,
        config: CheckpointConfig,
    ) -> BoxFut<Result<Option<CheckpointTuple>, Error>> {
        let g = self.inner.lock().unwrap();
        let m = g
            .cps
            .get(&config.thread_id)
            .and_then(|t| t.get(&config.checkpoint_ns));
        let found = m.and_then(|m| match &config.checkpoint_id {
            Some(id) => m.get_key_value(id),
            None => m.iter().next_back(),
        });
        let out = found.map(|(id, e)| g.tuple(&config.thread_id, &config.checkpoint_ns, id, e));
        Box::pin(async move { Ok(out) })
    }

    fn list(
        &self,
        config: Option<CheckpointConfig>,
        filter: Option<Map<String, Value>>,
        before: Option<CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFut<Result<Vec<CheckpointTuple>, Error>> {
        let g = self.inner.lock().unwrap();
        let mut out = Vec::new();
        'outer: for (thread, nss) in &g.cps {
            if config.as_ref().is_some_and(|c| &c.thread_id != thread) {
                continue;
            }
            for (ns, m) in nss {
                if config
                    .as_ref()
                    .is_some_and(|c| !c.any_ns && &c.checkpoint_ns != ns)
                {
                    continue;
                }
                for (id, e) in m.iter().rev() {
                    if config
                        .as_ref()
                        .and_then(|c| c.checkpoint_id.as_ref())
                        .is_some_and(|x| x != id)
                    {
                        continue;
                    }
                    if before
                        .as_ref()
                        .and_then(|b| b.checkpoint_id.as_ref())
                        .is_some_and(|b| id >= b)
                    {
                        continue;
                    }
                    if filter
                        .as_ref()
                        .is_some_and(|f| !f.iter().all(|(k, v)| e.1.get(k) == Some(v)))
                    {
                        continue;
                    }
                    if limit.is_some_and(|l| out.len() >= l) {
                        break 'outer;
                    }
                    out.push(g.tuple(thread, ns, id, e));
                }
            }
        }
        Box::pin(async move { Ok(out) })
    }

    fn put(
        &self,
        config: CheckpointConfig,
        checkpoint: Checkpoint,
        metadata: Value,
        _new_versions: IndexMap<String, Value>,
    ) -> BoxFut<Result<CheckpointConfig, Error>> {
        let id = checkpoint.id.clone();
        let out = CheckpointConfig::new(&config.thread_id, &config.checkpoint_ns, Some(&id));
        self.inner
            .lock()
            .unwrap()
            .cps
            .entry(config.thread_id.clone())
            .or_default()
            .entry(config.checkpoint_ns.clone())
            .or_default()
            .insert(id, (checkpoint, metadata, config.checkpoint_id.clone()));
        Box::pin(async move { Ok(out) })
    }

    fn put_writes(
        &self,
        config: CheckpointConfig,
        writes: Vec<(String, Typed)>,
        task_id: String,
        task_path: String,
    ) -> BoxFut<Result<(), Error>> {
        let Some(id) = config.checkpoint_id.clone() else {
            return Box::pin(async { Ok(()) });
        };
        let mut g = self.inner.lock().unwrap();
        let list = g
            .writes
            .entry((config.thread_id.clone(), config.checkpoint_ns.clone(), id))
            .or_default();
        for (i, (ch, v)) in writes.into_iter().enumerate() {
            let (idx, special) = match special_idx(&ch) {
                Some(x) => (x, true),
                None => (i as i64, false),
            };
            match list.iter_mut().find(|w| w.0 == task_id && w.1 == idx) {
                // special writes replace; a regular write already stored is kept
                Some(w) if special => *w = (task_id.clone(), idx, ch, v, task_path.clone()),
                Some(_) => {}
                None => list.push((task_id.clone(), idx, ch, v, task_path.clone())),
            }
        }
        Box::pin(async { Ok(()) })
    }

    fn delete_thread(&self, thread_id: String) -> BoxFut<Result<(), Error>> {
        let mut g = self.inner.lock().unwrap();
        g.cps.remove(&thread_id);
        g.writes.retain(|k, _| k.0 != thread_id);
        Box::pin(async { Ok(()) })
    }

    fn delete_for_runs(&self, run_ids: Vec<String>) -> BoxFut<Result<(), Error>> {
        let mut g = self.inner.lock().unwrap();
        let mut doomed = Vec::new();
        for (t, nss) in &g.cps {
            for (ns, m) in nss {
                for (id, e) in m {
                    if e.1
                        .get("run_id")
                        .and_then(Value::as_str)
                        .is_some_and(|r| run_ids.iter().any(|x| x == r))
                    {
                        doomed.push((t.clone(), ns.clone(), id.clone()));
                    }
                }
            }
        }
        for (t, ns, id) in doomed {
            if let Some(m) = g.cps.get_mut(&t).and_then(|x| x.get_mut(&ns)) {
                m.remove(&id);
            }
            g.writes.remove(&(t, ns, id));
        }
        Box::pin(async { Ok(()) })
    }

    fn copy_thread(&self, source: String, target: String) -> BoxFut<Result<(), Error>> {
        let mut g = self.inner.lock().unwrap();
        if let Some(nss) = g.cps.get(&source).cloned() {
            g.cps.insert(target.clone(), nss);
        }
        let ws: Vec<_> = g
            .writes
            .iter()
            .filter(|(k, _)| k.0 == source)
            .map(|(k, v)| ((target.clone(), k.1.clone(), k.2.clone()), v.clone()))
            .collect();
        g.writes.extend(ws);
        Box::pin(async { Ok(()) })
    }

    fn prune(&self, thread_ids: Vec<String>, strategy: PruneStrategy) -> BoxFut<Result<(), Error>> {
        let mut g = self.inner.lock().unwrap();
        for t in &thread_ids {
            match strategy {
                PruneStrategy::Delete => {
                    g.cps.remove(t);
                    g.writes.retain(|k, _| &k.0 != t);
                }
                PruneStrategy::KeepLatest => {
                    let mut dropped = Vec::new();
                    if let Some(nss) = g.cps.get_mut(t) {
                        for (ns, m) in nss.iter_mut() {
                            let keep = m.keys().next_back().cloned();
                            for id in m
                                .keys()
                                .filter(|id| Some(*id) != keep.as_ref())
                                .cloned()
                                .collect::<Vec<_>>()
                            {
                                m.remove(&id);
                                dropped.push((t.clone(), ns.clone(), id));
                            }
                        }
                    }
                    for k in dropped {
                        g.writes.remove(&k);
                    }
                }
            }
        }
        Box::pin(async { Ok(()) })
    }
}
