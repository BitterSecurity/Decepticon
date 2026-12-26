//! `InMemorySaver` (`checkpoint/memory`): per thread → namespace → checkpoint id, a body,
//! metadata and parent; value blobs per (thread, namespace, channel, version), only for new
//! versions; pending writes per checkpoint, keyed by (task, idx) with special writes in fixed
//! slots, returned in `writes_sort_key` order.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::*;

/// How a checkpoint was put: by the engine (msgpack of [`EngineBody`], versions as
/// [`Version`]s) or through the public contract (versions and extra keys kept as given).
#[derive(Clone)]
enum Body {
    Engine(Vec<u8>),
    Public(Box<Checkpoint>),
}

/// An engine checkpoint as stored (compact: upstream keeps serialized bytes too).
#[derive(serde::Serialize, serde::Deserialize)]
struct EngineBody {
    id: String,
    ts: Ts,
    versions: IndexMap<String, Version>,
    seen: IndexMap<String, IndexMap<String, Version>>,
    updated: Option<Vec<String>>,
    /// Versions whose stored form came from elsewhere (see `Ckpt::orig`).
    orig: Option<Vec<(Version, Value)>>,
}

/// [`EngineBody`] borrowed from a [`Ckpt`]: the same msgpack, without copying the maps.
#[derive(serde::Serialize)]
struct EngineBodyRef<'a> {
    id: &'a str,
    ts: &'a Ts,
    versions: &'a IndexMap<String, Version>,
    seen: &'a IndexMap<String, IndexMap<String, Version>>,
    updated: &'a Option<Vec<String>>,
    orig: Option<Vec<(Version, &'a Value)>>,
}

#[derive(Clone)]
struct Stored {
    parent: Option<String>,
    body: Body,
    /// msgpack of the metadata.
    meta: Vec<u8>,
}

impl Stored {
    fn meta(&self) -> Value {
        rmp_serde::from_slice(&self.meta).unwrap_or(Value::Null)
    }
}

#[derive(Clone)]
struct StoredWrite {
    task: String,
    channel: String,
    value: Typed,
    path: String,
}

type Blobs = IndexMap<(String, String, String, Version), Typed, rustc_hash::FxBuildHasher>;
type Writes = IndexMap<
    (String, String, String),
    IndexMap<(String, i64), StoredWrite>,
    rustc_hash::FxBuildHasher,
>;

/// A blob key borrowed: looked up without building three `String`s (hashes as the owned tuple).
#[derive(Hash)]
struct BlobRef<'a>(&'a str, &'a str, &'a str, Version);

impl indexmap::Equivalent<(String, String, String, Version)> for BlobRef<'_> {
    fn equivalent(&self, k: &(String, String, String, Version)) -> bool {
        self.0 == k.0 && self.1 == k.1 && self.2 == k.2 && self.3 == k.3
    }
}

/// A writes key (thread, namespace, checkpoint id) borrowed.
#[derive(Hash)]
struct WritesRef<'a>(&'a str, &'a str, &'a str);

impl indexmap::Equivalent<(String, String, String)> for WritesRef<'_> {
    fn equivalent(&self, k: &(String, String, String)) -> bool {
        self.0 == k.0 && self.1 == k.1 && self.2 == k.2
    }
}

#[derive(Default)]
struct Inner {
    /// thread → namespace → checkpoint id (time-ordered) → stored checkpoint
    storage: IndexMap<String, IndexMap<String, BTreeMap<String, Stored>>>,
    blobs: Blobs,
    writes: Writes,
}

#[derive(Default)]
pub struct MemorySaver {
    inner: Mutex<Inner>,
    pub(crate) serde: Serde,
}

impl Body {
    fn of_engine(c: &Ckpt) -> Body {
        let b = EngineBodyRef {
            id: &c.id,
            ts: &c.ts,
            versions: &c.versions,
            seen: &c.seen,
            updated: &c.updated,
            orig: c
                .orig
                .as_ref()
                .map(|o| o.iter().map(|(k, v)| (*k, v)).collect()),
        };
        Body::Engine(rmp_serde::to_vec(&b).expect("checkpoint body"))
    }

    fn versions(&self) -> Vec<(String, Version)> {
        match self {
            Body::Engine(_) => self.engine().versions.into_iter().collect(),
            Body::Public(c) => c
                .channel_versions
                .iter()
                .map(|(k, v)| (k.clone(), version_of(v)))
                .collect(),
        }
    }

    fn engine(&self) -> Ckpt {
        match self {
            Body::Engine(bytes) => {
                let b: EngineBody = rmp_serde::from_slice(bytes).expect("checkpoint body");
                Ckpt {
                    id: b.id,
                    ts: b.ts,
                    versions: b.versions,
                    seen: b.seen,
                    updated: b.updated,
                    orig: b.orig.map(|o| Arc::new(o.into_iter().collect())),
                }
            }
            Body::Public(c) => Ckpt::from_stored(
                c.id.clone(),
                c.ts.clone(),
                Some(&serde_json::to_value(&c.channel_versions).unwrap_or_default()),
                Some(&serde_json::to_value(&c.versions_seen).unwrap_or_default()),
                c.updated_channels.clone(),
            ),
        }
    }

    fn public(&self) -> Checkpoint {
        match self {
            Body::Public(c) => (**c).clone(),
            Body::Engine(_) => {
                let c = self.engine();
                Checkpoint {
                    v: 4,
                    id: c.id.clone(),
                    ts: c.ts.text(),
                    channel_values: IndexMap::new(),
                    channel_versions: c.versions_json().into_iter().collect(),
                    versions_seen: c
                        .seen_json()
                        .into_iter()
                        .map(|(n, s)| {
                            (
                                n,
                                s.as_object()
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .collect(),
                            )
                        })
                        .collect(),
                    updated_channels: c.updated.clone(),
                    extra: Map::new(),
                }
            }
        }
    }
}

impl Inner {
    fn ns_map(&self, thread: &str, ns: &str) -> Option<&BTreeMap<String, Stored>> {
        self.storage.get(thread)?.get(ns)
    }

    /// Writes of a checkpoint in `writes_sort_key` order: (task path, task id, idx).
    fn ordered_writes(&self, thread: &str, ns: &str, id: &str) -> Vec<&StoredWrite> {
        let Some(w) = self.writes.get(&WritesRef(thread, ns, id)) else {
            return Vec::new();
        };
        let mut out: Vec<(&(String, i64), &StoredWrite)> = w.iter().collect();
        out.sort_by(|a, b| (&a.1.path, &a.0.0, a.0.1).cmp(&(&b.1.path, &b.0.0, b.0.1)));
        out.into_iter().map(|(_, w)| w).collect()
    }

    fn blob(&self, thread: &str, ns: &str, ch: &str, ver: Version) -> Option<&Typed> {
        self.blobs
            .get(&BlobRef(thread, ns, ch, ver))
            .filter(|t| !t.is_empty_marker())
    }

    fn load(&self, serde: &Serde, thread: &str, ns: &str, id: &str, s: &Stored) -> Loaded {
        let ckpt = s.body.engine();
        let mut values = IndexMap::new();
        for (k, ver) in &ckpt.versions {
            if let Some(b) = self.blob(thread, ns, k, *ver) {
                values.insert(k.clone(), serde.load(b));
            }
        }
        let pending = self
            .ordered_writes(thread, ns, id)
            .into_iter()
            .map(|w| (w.task.clone(), w.channel.clone(), serde.load(&w.value)))
            .collect();
        Loaded {
            parent: s.parent.clone(),
            ckpt,
            meta: s.meta(),
            values,
            pending,
        }
    }

    fn tuple(&self, thread: &str, ns: &str, id: &str, s: &Stored) -> CheckpointTuple {
        let mut checkpoint = s.body.public();
        checkpoint.channel_values = s
            .body
            .versions()
            .into_iter()
            .filter_map(|(k, ver)| self.blob(thread, ns, &k, ver).map(|b| (k, b.clone())))
            .collect();
        CheckpointTuple {
            config: CheckpointConfig::new(thread, ns, Some(id)),
            checkpoint,
            metadata: s.meta(),
            parent_config: s
                .parent
                .as_deref()
                .map(|p| CheckpointConfig::new(thread, ns, Some(p))),
            pending_writes: self
                .ordered_writes(thread, ns, id)
                .into_iter()
                .map(|w| PendingWrite {
                    task_id: w.task.clone(),
                    channel: w.channel.clone(),
                    value: w.value.clone(),
                })
                .collect(),
        }
    }

    fn put_writes(
        &mut self,
        thread: &str,
        ns: &str,
        id: &str,
        task_id: &str,
        task_path: &str,
        writes: Vec<(String, Typed)>,
    ) {
        let outer = match self.writes.get_index_of(&WritesRef(thread, ns, id)) {
            Some(i) => &mut self.writes[i],
            None => self
                .writes
                .entry((thread.to_string(), ns.to_string(), id.to_string()))
                .or_default(),
        };
        // a regular write already stored for (task, idx) is kept; special writes replace
        for (i, (c, mut v)) in writes.into_iter().enumerate() {
            let (idx, special) = match special_idx(&c) {
                Some(x) => (x, true),
                None => (i as i64, false),
            };
            let key = (task_id.to_string(), idx);
            if !special && outer.contains_key(&key) {
                continue;
            }
            v.data.shrink_to_fit();
            outer.insert(
                key,
                StoredWrite {
                    task: task_id.to_string(),
                    channel: c,
                    value: v,
                    path: task_path.to_string(),
                },
            );
        }
    }

    fn put(
        &mut self,
        thread: &str,
        ns: &str,
        id: String,
        s: Stored,
        blobs: Vec<(String, Version, Typed)>,
    ) {
        // kept for the thread's life: without the encoder's spare capacity
        for (ch, ver, mut b) in blobs {
            b.data.shrink_to_fit();
            self.blobs
                .insert((thread.to_string(), ns.to_string(), ch, ver), b);
        }
        self.storage
            .entry(thread.to_string())
            .or_default()
            .entry(ns.to_string())
            .or_default()
            .insert(id, s);
    }

    fn drop_checkpoint(&mut self, thread: &str, ns: &str, id: &str) {
        if let Some(m) = self.storage.get_mut(thread).and_then(|t| t.get_mut(ns)) {
            m.remove(id);
        }
        self.writes.swap_remove(&WritesRef(thread, ns, id));
    }
}

impl MemorySaver {
    /// Encrypt stored values and writes (`InMemorySaver(serde=EncryptedSerializer(…))`).
    pub fn with_cipher(mut self, cipher: Arc<dyn Cipher>) -> Self {
        self.serde = Serde {
            cipher: Some(cipher),
        };
        self
    }

    // ---- engine face

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(
        &self,
        thread: &str,
        ns: &str,
        ck: &Ckpt,
        meta: &Value,
        values: &[(String, CVal)],
        new_versions: &[(String, Version)],
        parent: Option<&str>,
    ) -> Result<(), Error> {
        let blobs: Vec<(String, Version, Typed)> = new_versions
            .iter()
            .map(|(k, ver)| {
                let blob = values
                    .iter()
                    .find(|(n, _)| n == k)
                    .map_or_else(Typed::empty, |(_, v)| self.serde.dump(k, v));
                (k.clone(), *ver, blob)
            })
            .collect();
        // `InMemorySaver.put`'s `get_checkpoint_metadata`: NUL removed from string values (the
        // run's metadata is merged in already)
        let nul = meta.as_object().is_some_and(|m| {
            m.values()
                .any(|v| v.as_str().is_some_and(|s| s.contains('\0')))
        });
        let stripped =
            nul.then(|| checkpoint_metadata(&CheckpointConfig::new(thread, ns, None), meta));
        let s = Stored {
            parent: parent.map(String::from),
            body: Body::of_engine(ck),
            meta: ser(stripped.as_ref().unwrap_or(meta)),
        };
        self.inner
            .lock()
            .unwrap()
            .put(thread, ns, ck.id.clone(), s, blobs);
        Ok(())
    }

    pub(crate) fn put_writes(
        &self,
        thread: &str,
        ns: &str,
        ckpt_id: &str,
        task_id: &str,
        writes: &[(String, CVal)],
        task_path: &str,
    ) -> Result<(), Error> {
        let enc: Vec<(String, Typed)> = writes
            .iter()
            .map(|(c, v)| (c.clone(), self.serde.dump(c, v)))
            .collect();
        self.inner
            .lock()
            .unwrap()
            .put_writes(thread, ns, ckpt_id, task_id, task_path, enc);
        Ok(())
    }

    /// One checkpoint (`id`), or the latest.
    pub(crate) fn get(&self, thread: &str, ns: &str, id: Option<&str>) -> Option<Loaded> {
        let g = self.inner.lock().unwrap();
        let m = g.ns_map(thread, ns)?;
        let (id, s) = match id {
            Some(id) => m.get_key_value(id)?,
            None => m.iter().next_back()?,
        };
        Some(g.load(&self.serde, thread, ns, id, s))
    }

    pub(crate) fn list(
        &self,
        thread: &str,
        ns: &str,
        filter: Option<&Map<String, Value>>,
        before: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<Loaded> {
        let g = self.inner.lock().unwrap();
        let Some(m) = g.ns_map(thread, ns) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (id, s) in m.iter().rev() {
            if before.is_some_and(|b| id.as_str() >= b) {
                continue;
            }
            if let Some(f) = filter
                && !f.iter().all(|(k, v)| s.meta().get(k) == Some(v))
            {
                continue;
            }
            if limit.is_some_and(|n| out.len() >= n) {
                break;
            }
            out.push(g.load(&self.serde, thread, ns, id, s));
        }
        out
    }

    /// The thread's latest root checkpoint.
    pub fn latest(&self, thread: &str) -> Option<Loaded> {
        self.get(thread, "", None)
    }

    /// The thread's root checkpoints, oldest first.
    pub fn root_checkpoints(&self, thread: &str) -> Vec<Loaded> {
        let g = self.inner.lock().unwrap();
        g.ns_map(thread, "")
            .map(|m| {
                m.iter()
                    .map(|(id, s)| g.load(&self.serde, thread, "", id, s))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every checkpoint of the thread in every namespace: (namespace, checkpoint), namespaces
    /// sorted, oldest first within one.
    pub fn list_ns(&self, thread: &str) -> Vec<(String, Loaded)> {
        let g = self.inner.lock().unwrap();
        let Some(t) = g.storage.get(thread) else {
            return Vec::new();
        };
        let mut nss: Vec<&String> = t.keys().collect();
        nss.sort();
        nss.into_iter()
            .flat_map(|ns| t[ns].iter().map(move |(id, s)| (ns, id, s)))
            .map(|(ns, id, s)| (ns.clone(), g.load(&self.serde, thread, ns, id, s)))
            .collect()
    }

    /// Bytes held: (checkpoint bodies + metadata, value blobs, pending writes), as msgpack.
    pub fn bytes(&self) -> (usize, usize, usize) {
        let g = self.inner.lock().unwrap();
        let body_len = |s: &Stored| -> usize {
            let b = match &s.body {
                Body::Engine(b) => b.len(),
                Body::Public(c) => ser(&(
                    c.v,
                    &c.id,
                    &c.ts,
                    &c.channel_versions,
                    &c.versions_seen,
                    &c.updated_channels,
                ))
                .len(),
            };
            b + s.meta.len()
        };
        let c = g
            .storage
            .values()
            .flat_map(|t| t.values())
            .flat_map(|m| m.values())
            .map(body_len)
            .sum();
        let b = g.blobs.values().map(|t| t.data.len()).sum();
        let w = g
            .writes
            .values()
            .flat_map(|m| m.values())
            .map(|w| w.value.data.len())
            .sum();
        (c, b, w)
    }

    pub fn checkpoint_count(&self) -> usize {
        let g = self.inner.lock().unwrap();
        g.storage
            .values()
            .flat_map(|t| t.values())
            .map(BTreeMap::len)
            .sum()
    }

    // ---- public face

    pub(crate) fn get_tuple(&self, config: &CheckpointConfig) -> Option<CheckpointTuple> {
        let g = self.inner.lock().unwrap();
        let (thread, ns) = (config.thread_id.as_str(), config.checkpoint_ns.as_str());
        let m = g.ns_map(thread, ns)?;
        let (id, s) = match &config.checkpoint_id {
            Some(id) => m.get_key_value(id.as_str())?,
            None => m.iter().next_back()?,
        };
        Some(g.tuple(thread, ns, id, s))
    }

    pub(crate) fn list_tuples(
        &self,
        config: Option<&CheckpointConfig>,
        filter: Option<&Map<String, Value>>,
        before: Option<&CheckpointConfig>,
        limit: Option<usize>,
    ) -> Vec<CheckpointTuple> {
        let g = self.inner.lock().unwrap();
        let threads: Vec<&String> = match config {
            Some(c) => g
                .storage
                .get_key_value(&c.thread_id)
                .map(|(k, _)| vec![k])
                .unwrap_or_default(),
            None => g.storage.keys().collect(),
        };
        let only_ns = config.and_then(|c| (!c.any_ns).then_some(c.checkpoint_ns.as_str()));
        let only_id = config.and_then(|c| c.checkpoint_id.as_deref());
        // upstream's `before and (before_checkpoint_id := get_checkpoint_id(before))`: no or an empty id
        // does not filter
        let before_id = before
            .and_then(|b| b.checkpoint_id.as_deref())
            .filter(|b| !b.is_empty());
        let mut left = limit;
        let mut out = Vec::new();
        for thread in threads {
            for (ns, m) in &g.storage[thread] {
                if only_ns.is_some_and(|n| n != ns) {
                    continue;
                }
                for (id, s) in m.iter().rev() {
                    if only_id.is_some_and(|x| x != id) {
                        continue;
                    }
                    if before_id.is_some_and(|b| id.as_str() >= b) {
                        continue;
                    }
                    if let Some(f) = filter
                        && !f.iter().all(|(k, v)| s.meta().get(k) == Some(v))
                    {
                        continue;
                    }
                    match left {
                        Some(0) => return out,
                        Some(n) => left = Some(n - 1),
                        None => {}
                    }
                    out.push(g.tuple(thread, ns, id, s));
                }
            }
        }
        out
    }

    pub(crate) fn put_checkpoint(
        &self,
        config: &CheckpointConfig,
        mut checkpoint: Checkpoint,
        meta: Value,
        new_versions: &IndexMap<String, Value>,
    ) -> CheckpointConfig {
        let (thread, ns) = (config.thread_id.as_str(), config.checkpoint_ns.as_str());
        let values = std::mem::take(&mut checkpoint.channel_values);
        let blobs = new_versions
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    version_of(v),
                    values.get(k).cloned().unwrap_or_else(Typed::empty),
                )
            })
            .collect();
        let id = checkpoint.id.clone();
        let s = Stored {
            parent: config.checkpoint_id.clone(),
            body: Body::Public(Box::new(checkpoint)),
            meta: ser(&meta),
        };
        self.inner
            .lock()
            .unwrap()
            .put(thread, ns, id.clone(), s, blobs);
        CheckpointConfig::new(thread, ns, Some(&id))
    }

    pub(crate) fn put_writes_typed(
        &self,
        config: &CheckpointConfig,
        writes: &[(String, Typed)],
        task_id: &str,
        task_path: &str,
    ) {
        let Some(id) = &config.checkpoint_id else {
            return;
        };
        self.inner.lock().unwrap().put_writes(
            &config.thread_id,
            &config.checkpoint_ns,
            id,
            task_id,
            task_path,
            writes.to_vec(),
        );
    }

    pub(crate) fn delete_thread(&self, thread: &str) {
        let mut g = self.inner.lock().unwrap();
        g.storage.shift_remove(thread);
        g.writes.retain(|k, _| k.0 != thread);
        g.blobs.retain(|k, _| k.0 != thread);
    }

    pub(crate) fn delete_for_runs(&self, run_ids: &[String]) {
        let mut g = self.inner.lock().unwrap();
        let mut doomed = Vec::new();
        for (t, nss) in &g.storage {
            for (ns, m) in nss {
                for (id, s) in m {
                    if s.meta()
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
            g.drop_checkpoint(&t, &ns, &id);
        }
    }

    pub(crate) fn copy_thread(&self, source: &str, target: &str) {
        let mut g = self.inner.lock().unwrap();
        let Some(src) = g.storage.get(source).cloned() else {
            return;
        };
        let writes: Vec<_> = g
            .writes
            .iter()
            .filter(|(k, _)| k.0 == source)
            .map(|(k, v)| ((target.to_string(), k.1.clone(), k.2.clone()), v.clone()))
            .collect();
        let blobs: Vec<_> = g
            .blobs
            .iter()
            .filter(|(k, _)| k.0 == source)
            .map(|(k, v)| {
                (
                    (target.to_string(), k.1.clone(), k.2.clone(), k.3),
                    v.clone(),
                )
            })
            .collect();
        let dst = g.storage.entry(target.to_string()).or_default();
        for (ns, m) in src {
            dst.entry(ns).or_default().extend(m);
        }
        g.writes.extend(writes);
        g.blobs.extend(blobs);
    }

    pub(crate) fn prune(&self, thread_ids: &[String], strategy: PruneStrategy) {
        if strategy == PruneStrategy::Delete {
            for t in thread_ids {
                self.delete_thread(t);
            }
            return;
        }
        let mut g = self.inner.lock().unwrap();
        for t in thread_ids {
            let Some(nss) = g.storage.get(t) else {
                continue;
            };
            let mut doomed = Vec::new();
            let mut kept: HashSet<(String, String, Version)> = HashSet::new();
            for (ns, m) in nss {
                let latest = m.keys().next_back().cloned();
                for (id, s) in m {
                    if Some(id) == latest.as_ref() {
                        kept.extend(
                            s.body
                                .versions()
                                .into_iter()
                                .map(|(k, v)| (ns.clone(), k, v)),
                        );
                    } else {
                        doomed.push((ns.clone(), id.clone()));
                    }
                }
            }
            for (ns, id) in doomed {
                g.drop_checkpoint(t, &ns, &id);
            }
            g.blobs
                .retain(|k, _| k.0 != *t || kept.contains(&(k.1.clone(), k.2.clone(), k.3)));
        }
    }

    pub(crate) fn delta_channel_history(
        &self,
        config: &CheckpointConfig,
        channels: &[String],
    ) -> IndexMap<String, DeltaHistory> {
        let mut out: IndexMap<String, DeltaHistory> = channels
            .iter()
            .map(|c| (c.clone(), DeltaHistory::default()))
            .collect();
        if channels.is_empty() {
            return out;
        }
        let g = self.inner.lock().unwrap();
        let (thread, ns) = (config.thread_id.as_str(), config.checkpoint_ns.as_str());
        let Some(m) = g.ns_map(thread, ns) else {
            return out;
        };
        let target = match &config.checkpoint_id {
            Some(id) => Some(id.clone()),
            None => m.keys().next_back().cloned(),
        };
        // the target's ancestors, nearest first (the target itself is not part of the walk)
        let mut chain = Vec::new();
        let mut cur = target
            .and_then(|id| m.get(&id))
            .and_then(|s| s.parent.clone());
        while let Some(id) = cur {
            let Some(s) = m.get(&id) else { break };
            chain.push(id.clone());
            cur = s.parent.clone();
        }
        let mut remaining: HashSet<&String> = channels.iter().collect();
        let mut collected: HashMap<&String, Vec<PendingWrite>> = HashMap::new();
        for id in chain {
            if remaining.is_empty() {
                break;
            }
            let s = &m[&id];
            let versions: HashMap<String, Version> = s.body.versions().into_iter().collect();
            let mut seeds: Vec<(&String, Typed)> = Vec::new();
            for ch in &remaining {
                if let Some(ver) = versions.get(ch.as_str())
                    && let Some(b) = g.blob(thread, ns, ch, *ver)
                {
                    seeds.push((ch, b.clone()));
                }
            }
            for w in g.ordered_writes(thread, ns, &id).into_iter().rev() {
                if let Some(ch) = remaining.iter().find(|c| ***c == w.channel) {
                    collected.entry(ch).or_default().push(PendingWrite {
                        task_id: w.task.clone(),
                        channel: w.channel.clone(),
                        value: w.value.clone(),
                    });
                }
            }
            for (ch, b) in seeds {
                out[ch.as_str()].seed = Some(b);
                remaining.remove(ch);
            }
        }
        for (ch, mut w) in collected {
            w.reverse();
            out[ch.as_str()].writes = w;
        }
        out
    }
}

impl SyncCheckpointSaver for MemorySaver {
    fn put(
        &self,
        thread: &str,
        ns: &str,
        ck: &Ckpt,
        meta: &Value,
        values: &[(String, CVal)],
        new_versions: &[(String, Version)],
        parent: Option<&str>,
    ) -> Result<(), Error> {
        MemorySaver::put(self, thread, ns, ck, meta, values, new_versions, parent)
    }
    fn put_writes(
        &self,
        thread: &str,
        ns: &str,
        ckpt_id: &str,
        task_id: &str,
        writes: &[(String, CVal)],
        task_path: &str,
    ) -> Result<(), Error> {
        MemorySaver::put_writes(self, thread, ns, ckpt_id, task_id, writes, task_path)
    }
}

impl CheckpointSaver for MemorySaver {
    fn messages_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        let inner = self.inner.lock().unwrap();
        let tuple = inner
            .ns_map(&config.thread_id, &config.checkpoint_ns)
            .and_then(|checkpoints| {
                let (id, stored) = match &config.checkpoint_id {
                    Some(id) => (id.as_str(), checkpoints.get(id)?),
                    None => {
                        let (id, stored) = checkpoints.last_key_value()?;
                        (id.as_str(), stored)
                    }
                };
                let mut checkpoint = stored.body.public();
                checkpoint.channel_values.clear();
                for channel in channels {
                    if let Some(version) = checkpoint.channel_versions.get(channel)
                        && let Some(blob) = inner.blob(
                            &config.thread_id,
                            &config.checkpoint_ns,
                            channel,
                            version_of(version),
                        )
                    {
                        checkpoint
                            .channel_values
                            .insert(channel.clone(), blob.clone());
                    }
                }
                let pending_writes = inner
                    .ordered_writes(&config.thread_id, &config.checkpoint_ns, id)
                    .into_iter()
                    .filter(|write| channels.contains(&write.channel))
                    .map(|write| PendingWrite {
                        task_id: write.task.clone(),
                        channel: write.channel.clone(),
                        value: write.value.clone(),
                    })
                    .collect();
                Some(CheckpointTuple {
                    config: CheckpointConfig::new(
                        &config.thread_id,
                        &config.checkpoint_ns,
                        Some(id),
                    ),
                    checkpoint,
                    metadata: stored.meta(),
                    parent_config: stored.parent.as_deref().map(|parent| {
                        CheckpointConfig::new(
                            &config.thread_id,
                            &config.checkpoint_ns,
                            Some(parent),
                        )
                    }),
                    pending_writes,
                })
            });
        Box::pin(async move { Ok(tuple) })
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
        let r = MemorySaver::put(self, thread, ns, ck, meta, values, new_versions, parent);
        Box::pin(async move { r })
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
        let r = MemorySaver::put_writes(self, thread, ns, ckpt_id, task_id, writes, task_path);
        Box::pin(async move { r })
    }
    fn get<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        let r = MemorySaver::get(self, thread, ns, Some(id));
        Box::pin(async move { Ok(r) })
    }
    fn latest<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        let r = MemorySaver::get(self, thread, ns, None);
        Box::pin(async move { Ok(r) })
    }
    fn list<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a str>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<Loaded>, Error>> {
        let r = MemorySaver::list(self, thread, ns, filter, before, limit);
        Box::pin(async move { Ok(r) })
    }
    fn get_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        let r = MemorySaver::get_tuple(self, config);
        Box::pin(async move { Ok(r) })
    }
    fn list_tuples<'a>(
        &'a self,
        config: Option<&'a CheckpointConfig>,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<CheckpointTuple>, Error>> {
        let r = MemorySaver::list_tuples(self, config, filter, before, limit);
        Box::pin(async move { Ok(r) })
    }
    fn put_checkpoint<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        checkpoint: Checkpoint,
        meta: Value,
        new_versions: &'a IndexMap<String, Value>,
    ) -> BoxFuture<'a, Result<CheckpointConfig, Error>> {
        let r = MemorySaver::put_checkpoint(self, config, checkpoint, meta, new_versions);
        Box::pin(async move { Ok(r) })
    }
    fn put_writes_typed<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        writes: &'a [(String, Typed)],
        task_id: &'a str,
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        MemorySaver::put_writes_typed(self, config, writes, task_id, task_path);
        Box::pin(async { Ok(()) })
    }
    fn delete_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        MemorySaver::delete_thread(self, thread_id);
        Box::pin(async { Ok(()) })
    }
    fn delete_for_runs<'a>(&'a self, run_ids: &'a [String]) -> BoxFuture<'a, Result<(), Error>> {
        MemorySaver::delete_for_runs(self, run_ids);
        Box::pin(async { Ok(()) })
    }
    fn copy_thread<'a>(
        &'a self,
        source: &'a str,
        target: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        MemorySaver::copy_thread(self, source, target);
        Box::pin(async { Ok(()) })
    }
    fn prune<'a>(
        &'a self,
        thread_ids: &'a [String],
        strategy: PruneStrategy,
    ) -> BoxFuture<'a, Result<(), Error>> {
        MemorySaver::prune(self, thread_ids, strategy);
        Box::pin(async { Ok(()) })
    }
    fn delta_channel_history<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<IndexMap<String, DeltaHistory>, Error>> {
        let r = MemorySaver::delta_channel_history(self, config, channels);
        Box::pin(async move { Ok(r) })
    }
    fn serde(&self) -> Option<Serde> {
        Some(self.serde.clone())
    }
    fn sync(&self) -> Option<&dyn SyncCheckpointSaver> {
        Some(self)
    }
}
