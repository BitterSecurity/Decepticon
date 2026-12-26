//! In-memory state kept across `quantum-agent dev` restarts and reloads (`QUANTUM_AGENT_DEV_STATE`, a JSON
//! file), as upstream's in-memory runtime pickles its records, checkpoints and store into
//! `.langgraph_api` (every 10 s and at shutdown) and loads them at start. Runs left `running` are
//! retried at start (the run recovery of [`crate::runs::recover`]), as upstream's.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use quantum_agent::checkpoint::base::{Checkpoint, CheckpointConfig, Saver};
use quantum_agent::checkpoint::serde::Typed;
use quantum_agent::store::base::{IndexSpec, Store};
use serde_json::{Map, Value, json};

use crate::meta::MetaStore;
use crate::model::{Assistant, AssistantVersion};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

fn typed_json(t: &Typed) -> Value {
    json!([t.kind, B64.encode(&t.data)])
}

fn typed_from(v: &Value) -> Option<Typed> {
    let a = v.as_array()?;
    Some(Typed::new(a.first()?.as_str()?.to_string(), B64.decode(a.get(1)?.as_str()?).ok()?))
}

/// A JSON array written element by element.
struct Seq {
    first: bool,
}

impl Seq {
    fn open<W: Write>(w: &mut W, key: &str, first_key: bool) -> std::io::Result<Seq> {
        write!(w, "{}{}:[", if first_key { "{" } else { "," }, Value::String(key.into()))?;
        Ok(Seq { first: true })
    }

    fn item<W: Write, T: serde::Serialize + ?Sized>(&mut self, w: &mut W, v: &T) -> std::io::Result<()> {
        if !std::mem::take(&mut self.first) {
            w.write_all(b",")?;
        }
        serde_json::to_writer(&mut *w, v).map_err(std::io::Error::other)
    }

    fn close<W: Write>(self, w: &mut W) -> std::io::Result<()> {
        w.write_all(b"]")
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedAssistant {
    #[serde(flatten)]
    a: Assistant,
    versions: Vec<AssistantVersion>,
}

fn io_err(e: std::io::Error) -> crate::meta::DbError {
    crate::meta::DbError::new(format!("writing dev state: {e}"), false)
}

/// Write the state of an in-memory server as JSON (`{"assistants", "threads", "runs", "crons",
/// "checkpoints", "store"}`). A custom checkpointer or store keeps its own data
/// (`checkpointer.path` / `store.path`), so only the built-in ones are saved.
///
/// Streamed record by record (a thread's checkpoints at a time) rather than built as one JSON
/// value first: the whole-state value and its serialized copy took several times the state's own
/// memory at every save, and the allocator kept that peak (L3 sat-w1: 12.7k runs, 4 GB killed).
/// Upstream pickles its dicts straight into the file the same way.
pub async fn write<W: Write + Send>(w: &mut W, meta: &dyn MetaStore, saver: Option<&Saver>, store: Option<&Store>) -> crate::meta::DbResult<()> {
    let mut seq = Seq::open(w, "assistants", true).map_err(io_err)?;
    for a in meta.assistant_list().await? {
        let Some(mut versions) = meta.assistant_versions(&a.assistant_id, &|_: &Assistant| true).await? else { continue };
        versions.reverse();
        seq.item(w, &SavedAssistant { a, versions }).map_err(io_err)?;
    }
    seq.close(w).map_err(io_err)?;
    // one thread record at a time: a copy of every record (values included) was a peak of its own
    let mut ids = meta.thread_ids().await?;
    let mut seq = Seq::open(w, "threads", false).map_err(io_err)?;
    let mut kept = Vec::with_capacity(ids.len());
    for id in ids.drain(..) {
        // a thread deleted since the id list was taken is left out
        if let Some(t) = meta.thread_get(&id).await? {
            seq.item(w, &t).map_err(io_err)?;
            kept.push(id);
        }
    }
    let ids = kept;
    seq.close(w).map_err(io_err)?;
    let mut seq = Seq::open(w, "runs", false).map_err(io_err)?;
    for id in &ids {
        for r in meta.run_list(id).await? {
            seq.item(w, &r).map_err(io_err)?;
        }
    }
    seq.close(w).map_err(io_err)?;
    let mut seq = Seq::open(w, "crons", false).map_err(io_err)?;
    for c in meta.cron_list().await? {
        seq.item(w, &c).map_err(io_err)?;
    }
    seq.close(w).map_err(io_err)?;
    let mut seq = Seq::open(w, "checkpoints", false).map_err(io_err)?;
    if let Some(saver) = saver {
        for id in &ids {
            let cfg = CheckpointConfig { thread_id: id.clone(), any_ns: true, ..Default::default() };
            let mut tuples = saver.list_tuples(Some(&cfg), None, None, None).await?;
            tuples.reverse();
            for tp in tuples {
                let c = &tp.checkpoint;
                seq.item(
                    w,
                    &json!({
                        "thread_id": id, "ns": tp.config.checkpoint_ns,
                        "parent": tp.parent_config.as_ref().and_then(|p| p.checkpoint_id.clone()),
                        "checkpoint": {
                            "v": c.v, "id": c.id, "ts": c.ts,
                            "channel_values": c.channel_values.iter().map(|(k, v)| (k.clone(), typed_json(v))).collect::<Map<String, Value>>(),
                            "channel_versions": c.channel_versions, "versions_seen": c.versions_seen,
                            "updated_channels": c.updated_channels, "extra": c.extra,
                        },
                        "metadata": tp.metadata,
                        "writes": tp.pending_writes.iter().map(|w| json!([w.task_id, w.channel, typed_json(&w.value)])).collect::<Vec<_>>(),
                    }),
                )
                .map_err(io_err)?;
            }
        }
    }
    seq.close(w).map_err(io_err)?;
    let mut seq = Seq::open(w, "store", false).map_err(io_err)?;
    if let Some(store) = store
        && let Ok(nss) = store.list_namespaces(None, None, None, i64::MAX / 2, 0).await {
        for ns in nss {
            if let Ok(found) = store.search(&ns, None, None, i64::MAX / 2, 0).await {
                for s in found.into_iter().filter(|s| s.item.namespace == ns) {
                    seq.item(w, &json!({"namespace": s.item.namespace, "key": s.item.key, "value": s.item.value})).map_err(io_err)?;
                }
            }
        }
    }
    seq.close(w).map_err(io_err)?;
    w.write_all(b"}").map_err(io_err)?;
    w.flush().map_err(io_err)
}

/// The state of an in-memory server as one JSON value ([`write()`] parsed back; tests).
pub async fn export(meta: &dyn MetaStore, saver: Option<&Saver>, store: Option<&Store>) -> crate::meta::DbResult<Value> {
    let mut buf = Vec::new();
    write(&mut buf, meta, saver, store).await?;
    serde_json::from_slice(&buf).map_err(|e| crate::meta::DbError::new(format!("dev state: {e}"), false))
}

fn report(r: crate::meta::DbResult<()>) {
    if let Err(e) = r {
        tracing::warn!(error = %e, "dev state record not restored");
    }
}

/// Load an exported state; system assistants are left to be registered again from the graphs
/// (upstream drops them at load).
pub async fn import(v: &Value, meta: &dyn MetaStore, saver: Option<&Saver>, store: Option<&Store>) {
    let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    for a in list("assistants") {
        if let Ok(SavedAssistant { a, versions }) = serde_json::from_value(a)
            && a.metadata.get("created_by").and_then(Value::as_str) != Some("system")
        {
            report(meta.assistant_create(a, versions).await);
        }
    }
    for t in list("threads") {
        if let Ok(t) = serde_json::from_value(t) {
            report(meta.thread_put(t).await);
        }
    }
    for r in list("runs") {
        if let Ok(r) = serde_json::from_value(r) {
            report(meta.run_put(r).await);
        }
    }
    for c in list("crons") {
        if let Ok(c) = serde_json::from_value(c) {
            report(meta.cron_put(c).await);
        }
    }
    if let Some(saver) = saver {
        for c in list("checkpoints") {
            let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            let ck = &c["checkpoint"];
            let obj = |k: &str| ck.get(k).and_then(Value::as_object).cloned().unwrap_or_default();
            let checkpoint = Checkpoint {
                v: ck.get("v").and_then(Value::as_i64).unwrap_or(1),
                id: ck.get("id").and_then(Value::as_str).unwrap_or_default().into(),
                ts: ck.get("ts").and_then(Value::as_str).unwrap_or_default().into(),
                channel_values: obj("channel_values").iter().filter_map(|(k, v)| Some((k.clone(), typed_from(v)?))).collect(),
                channel_versions: obj("channel_versions").into_iter().collect(),
                versions_seen: obj("versions_seen").into_iter().map(|(k, v)| (k, v.as_object().cloned().unwrap_or_default().into_iter().collect())).collect(),
                updated_channels: ck.get("updated_channels").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
                extra: obj("extra"),
            };
            let (tid, ns) = (s("thread_id"), s("ns"));
            let parent = c.get("parent").and_then(Value::as_str);
            let versions = checkpoint.channel_versions.clone();
            let id = checkpoint.id.clone();
            report(saver.put_checkpoint(&CheckpointConfig::new(&tid, &ns, parent), checkpoint, &c["metadata"], &versions).await.map(drop).map_err(Into::into));
            let at = CheckpointConfig::new(&tid, &ns, Some(&id));
            let mut by_task: indexmap::IndexMap<String, Vec<(String, Typed)>> = indexmap::IndexMap::new();
            for w in c.get("writes").and_then(Value::as_array).into_iter().flatten() {
                if let (Some(task), Some(ch), Some(val)) = (w.get(0).and_then(Value::as_str), w.get(1).and_then(Value::as_str), w.get(2).and_then(typed_from)) {
                    by_task.entry(task.into()).or_default().push((ch.into(), val));
                }
            }
            for (task, writes) in by_task {
                report(saver.put_writes_typed(&at, &writes, &task, "").await.map_err(Into::into));
            }
        }
    }
    if let Some(store) = store {
        for it in list("store") {
            let ns: Vec<String> = it["namespace"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
            if let (Some(key), Some(value)) = (it["key"].as_str(), it["value"].as_object()) {
                let _ = store.put(&ns, key, value.clone(), IndexSpec::Default, None).await;
            }
        }
    }
}

/// Write the state atomically (`<file>.tmp`, then rename).
pub async fn save(path: &Path, meta: &dyn MetaStore, saver: Option<&Saver>, store: Option<&Store>) {
    let tmp = path.with_extension("tmp");
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let written = match std::fs::File::create(&tmp) {
        Ok(f) => write(&mut std::io::BufWriter::with_capacity(1 << 16, f), meta, saver, store).await,
        Err(e) => Err(io_err(e)),
    };
    let ok = match written {
        Ok(()) => std::fs::rename(&tmp, path).is_ok(),
        Err(e) => {
            tracing::warn!(error = %e, "cannot export dev state");
            false
        }
    };
    if !ok {
        tracing::warn!(path = %path.display(), "cannot save dev state");
    }
}

/// Keeps the dev state of a server: loads it, then saves it every 10 s and when dropped via
/// [`Persister::finish`].
pub struct Persister {
    path: PathBuf,
    meta: Arc<dyn MetaStore>,
    saver: Option<Saver>,
    store: Option<Store>,
    task: tokio::task::JoinHandle<()>,
}

impl Persister {
    /// Load `path` (a file that cannot be read is set aside as `<file>.bak-<time>`) and start
    /// saving.
    /// `saver`, `store`: the built-in ones the server owns (a user's keeps its own data).
    pub async fn start(path: PathBuf, meta: Arc<dyn MetaStore>, saver: Option<Saver>, store: Option<Store>) -> Self {
        if path.exists() {
            match std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                Some(v) => {
                    import(&v, meta.as_ref(), saver.as_ref(), store.as_ref()).await;
                    tracing::info!(path = %path.display(), "restored dev state");
                }
                None => {
                    let bak = path.with_extension(format!("bak-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S")));
                    let _ = std::fs::rename(&path, &bak);
                    tracing::warn!(path = %path.display(), moved_to = %bak.display(), "unreadable dev state set aside");
                }
            }
        }
        let (p, m, s, st) = (path.clone(), meta.clone(), saver.clone(), store.clone());
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                save(&p, m.as_ref(), s.as_ref(), st.as_ref()).await;
            }
        });
        Persister { path, meta, saver, store, task }
    }

    /// Stop the periodic saves and save once more.
    pub async fn finish(self) {
        self.task.abort();
        save(&self.path, self.meta.as_ref(), self.saver.as_ref(), self.store.as_ref()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::InMemoryMeta;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// The streamed save writes what loads back into the same state: records, checkpoints
    /// (history and writes) and store items survive a save → load → save unchanged.
    #[tokio::test]
    async fn streamed_save_round_trips() {
        let mut graphs = crate::GraphRegistry::new();
        graphs.register_factory("chain", crate::testing::counter(&["n0", "n1"], 0)).unwrap();
        let app = crate::AppState::new(crate::ServerConfig::in_memory(graphs)).await;
        let r = crate::api::router(app.clone(), None);
        let call = |method: &'static str, uri: String, body: Value| {
            let r = r.clone();
            async move {
                let req = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
                let b = r.oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes();
                serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null)
            }
        };
        for i in 0..3 {
            let t = call("POST", "/threads".into(), json!({"metadata": {"i": i}})).await;
            let tid = t["thread_id"].as_str().unwrap();
            for _ in 0..2 {
                call("POST", format!("/threads/{tid}/runs/wait"), json!({"assistant_id": "chain", "input": {"count": i}})).await;
            }
        }
        call("PUT", "/store/items".into(), json!({"namespace": ["a", "b"], "key": "k", "value": {"x": 0.5}})).await;
        let first = export(app.meta.as_ref(), Some(&app.saver), Some(&app.store)).await.unwrap();
        assert_eq!(first["threads"].as_array().unwrap().len(), 3);
        assert_eq!(first["runs"].as_array().unwrap().len(), 6);
        assert_eq!(first["checkpoints"].as_array().unwrap().len(), 3 * 2 * 4);
        assert_eq!(first["store"].as_array().unwrap().len(), 1);
        let (meta, saver, store) = (InMemoryMeta::default(), Saver::memory(), Store::memory());
        import(&first, &meta, Some(&saver), Some(&store)).await;
        let second = export(&meta, Some(&saver), Some(&store)).await.unwrap();
        for k in ["threads", "runs", "crons", "checkpoints", "store"] {
            assert_eq!(first[k], second[k], "{k} changed across save and load");
        }
        // the file save writes the same document
        let dir = std::env::temp_dir().join(format!("lgdev-{}", uuid::Uuid::new_v4()));
        let path = dir.join("state.json");
        save(&path, app.meta.as_ref(), Some(&app.saver), Some(&app.store)).await;
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(on_disk["checkpoints"], first["checkpoints"]);
        assert_eq!(on_disk["threads"], first["threads"]);
    }
}
