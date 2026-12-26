//! Custom at-rest encryption (`langgraph_sdk.Encryption`, `quantum-agent.json` `encryption`).
//!
//! An [`Encryption`] has JSON handlers (`@encryption.encrypt.json` / `.decrypt.json`), blob
//! handlers (`.encrypt.blob` / `.decrypt.blob`) and an optional context handler
//! (`@encryption.context`). As the reference's runtime does:
//!
//! - JSON handlers run per field of each record — thread `metadata`, `config`, `values`,
//!   `interrupts`, `error`; run `metadata`, `kwargs`; assistant `metadata`, `config`,
//!   `context`; cron `metadata`, `payload`; store item `value` — and separately on nested
//!   objects (`run.kwargs.{input,config,context,command}`, `….config.{configurable,metadata}`,
//!   `cron.payload.{metadata,context,input,config}`, `{assistant,thread}.config.configurable`).
//!   Ids, pregel internals, timing and system keys (`NEVER_ENCRYPT_FIELDS`, `…_PATHS`) are
//!   taken out before the handler and put back after. The handler must keep the keys (only
//!   values change); the request's encryption context is stored next to the values as
//!   `__encryption_context__` and given back to the decrypt handler (`ctx.metadata`). Data
//!   without the marker is plaintext and passes through.
//! - Blob handlers encrypt checkpoint values (the checkpointer's cipher, type `"<type>+custom"`).
//!   Checkpoint metadata extras are encrypted only when the deployment opts in
//!   (`QUANTUM_AGENT_ENCRYPT_CHECKPOINT_METADATA`), as the platform's structural encryption of
//!   `checkpoint.metadata` does (model `"checkpoint"`, the system keys `source`/`step`/`parents`/
//!   `run_attempt`/`counters_since_delta_snapshot` stay plaintext); the OSS reference server never
//!   encrypts metadata.
//! - The context of a request is the `X-Encryption-Context` header (base64 of a JSON object),
//!   or what the context handler derives from the user and that header. Runs keep the context
//!   of the request that created them.
//! - Store values are encrypted by the API (`/store/*`), as the reference's in-memory runtime;
//!   graph nodes reading the store see what the API stored.
//!
//! Rust handlers are synchronous (they run inside record updates, which hold the record's row
//! lock); a handler calling a key service can block on it (`tokio::task::block_in_place`).
//! Searches over encrypted records filter after decryption (the reference's in-memory runtime;
//! on Postgres the reference can only filter on unencrypted keys).

use std::sync::Arc;

use async_trait::async_trait;
use quantum_agent::checkpoint::serde::encrypted::MetaCodec;
use serde_json::{Map, Value, json};

use crate::auth::AuthUser;
use crate::meta::{
    AssistantQuery, DbResult, MetaStore, Modify, ModifyIf, SetLatest, ThreadQuery, Visible,
};
use crate::model::{Assistant, AssistantVersion, Cron, Run, Thread};
use crate::state::Sources;
#[cfg(feature = "postgres")]
use crate::state::StoreSource;

/// `EncryptionContext`: the model and field being encrypted and the request's context.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EncryptionContext {
    pub model: Option<String>,
    pub field: Option<String>,
    pub metadata: Map<String, Value>,
}

type JsonFn = Arc<
    dyn Fn(&EncryptionContext, Map<String, Value>) -> Result<Map<String, Value>, String>
        + Send
        + Sync,
>;
type BlobFn = Arc<dyn Fn(&EncryptionContext, &[u8]) -> Result<Vec<u8>, String> + Send + Sync>;
type CtxFn = Arc<
    dyn Fn(Option<&AuthUser>, &EncryptionContext) -> Result<Map<String, Value>, String>
        + Send
        + Sync,
>;

/// Custom encryption handlers (`Encryption()`).
#[derive(Clone, Default)]
pub struct Encryption {
    encrypt_json: Option<JsonFn>,
    decrypt_json: Option<JsonFn>,
    encrypt_blob: Option<BlobFn>,
    decrypt_blob: Option<BlobFn>,
    context: Option<CtxFn>,
}

impl std::fmt::Debug for Encryption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encryption")
            .field("json", &self.encrypt_json.is_some())
            .field("blob", &self.encrypt_blob.is_some())
            .finish()
    }
}

impl Encryption {
    pub fn new() -> Self {
        Self::default()
    }

    /// `@encryption.encrypt.json`.
    pub fn encrypt_json(
        mut self,
        f: impl Fn(&EncryptionContext, Map<String, Value>) -> Result<Map<String, Value>, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        assert!(
            self.encrypt_json.is_none(),
            "JSON encryptor already registered"
        );
        self.encrypt_json = Some(Arc::new(f));
        self
    }

    /// `@encryption.decrypt.json`.
    pub fn decrypt_json(
        mut self,
        f: impl Fn(&EncryptionContext, Map<String, Value>) -> Result<Map<String, Value>, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        assert!(
            self.decrypt_json.is_none(),
            "JSON decryptor already registered"
        );
        self.decrypt_json = Some(Arc::new(f));
        self
    }

    /// `@encryption.encrypt.blob`.
    pub fn encrypt_blob(
        mut self,
        f: impl Fn(&EncryptionContext, &[u8]) -> Result<Vec<u8>, String> + Send + Sync + 'static,
    ) -> Self {
        assert!(
            self.encrypt_blob.is_none(),
            "Blob encryptor already registered"
        );
        self.encrypt_blob = Some(Arc::new(f));
        self
    }

    /// `@encryption.decrypt.blob`.
    pub fn decrypt_blob(
        mut self,
        f: impl Fn(&EncryptionContext, &[u8]) -> Result<Vec<u8>, String> + Send + Sync + 'static,
    ) -> Self {
        assert!(
            self.decrypt_blob.is_none(),
            "Blob decryptor already registered"
        );
        self.decrypt_blob = Some(Arc::new(f));
        self
    }

    /// `@encryption.context`: the request's encryption context from its user and header.
    pub fn context(
        mut self,
        f: impl Fn(Option<&AuthUser>, &EncryptionContext) -> Result<Map<String, Value>, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.context = Some(Arc::new(f));
        self
    }

    pub fn has_json(&self) -> bool {
        self.encrypt_json.is_some()
    }
}

/// The marker next to encrypted values.
pub const CONTEXT_KEY: &str = "__encryption_context__";

const NEVER_FIELDS: &[&str] = &[
    "thread_id",
    "run_id",
    "assistant_id",
    "graph_id",
    "checkpoint_id",
    "task_id",
    "__pregel_checkpointer",
    "__pregel_resuming",
    "__pregel_durability",
    "__pregel_stream",
    "__pregel_task_id",
    "__pregel_checkpoint_ns",
    "__after_seconds__",
    "__request_start_time_ms__",
    "__encryption_context__",
    "__blob_encryption_context__",
    "langgraph_version",
    "langgraph_api_version",
    "langgraph_plan",
    "langgraph_host",
    "langgraph_api_url",
    "langgraph_request_id",
    "langgraph_auth_user_id",
    "langgraph_auth_permissions",
];

const NEVER_PATHS: &[&str] = &[
    "run.kwargs.config.recursion_limit",
    "run.kwargs.config.max_concurrency",
    "run.kwargs.temporary",
    "run.kwargs.config.configurable.ttl",
];

fn nested(model: &str, field: &str) -> &'static [&'static str] {
    match (model, field) {
        ("run", "kwargs") => &["input", "config", "context", "command"],
        ("run", "config") | ("cron", "config") => &["configurable", "metadata"],
        ("cron", "payload") => &["metadata", "context", "input", "config"],
        ("assistant", "config") | ("thread", "config") => &["configurable"],
        _ => &[],
    }
}

tokio::task_local! {
    /// The encryption context of the request (or run) being served.
    static REQUEST_CONTEXT: Map<String, Value>;
}

/// The current request's encryption context.
pub fn current_context() -> Map<String, Value> {
    REQUEST_CONTEXT.try_with(Clone::clone).unwrap_or_default()
}

/// Run `fut` with `ctx` as the encryption context (a run keeps its creator's).
pub async fn with_context<F: std::future::Future>(ctx: Map<String, Value>, fut: F) -> F::Output {
    REQUEST_CONTEXT.scope(ctx, fut).await
}

/// Serve a protected request inside its encryption context (`EncryptionContextMiddleware`):
/// `X-Encryption-Context` (base64 JSON object), passed through the context handler.
pub async fn scope_request(
    app: &crate::state::App,
    header: Option<axum::http::HeaderValue>,
    user: Option<Arc<AuthUser>>,
    fut: impl std::future::Future<Output = axum::response::Response>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(enc) = app.encryption.clone() else {
        return fut.await;
    };
    let mut ctx = Map::new();
    if let Some(h) = &header {
        use base64::Engine;
        let parsed = h
            .to_str()
            .ok()
            .and_then(|s| {
                base64::engine::general_purpose::STANDARD
                    .decode(s.trim())
                    .ok()
            })
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        match parsed {
            Some(Value::Object(m)) => ctx = m,
            _ => {
                return (
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    axum::Json(json!({"detail": "Invalid X-Encryption-Context header: expected base64-encoded JSON object"})),
                )
                    .into_response();
            }
        }
    }
    if let (Some(f), Some(u)) = (&enc.context, &user) {
        match f(
            Some(u),
            &EncryptionContext {
                model: None,
                field: None,
                metadata: ctx.clone(),
            },
        ) {
            Ok(m) => ctx = m,
            Err(e) => tracing::warn!(error = %e, "encryption context handler failed"),
        }
    }
    with_context(ctx, fut).await
}

const WEBHOOK_FIELDS: [(&str, &str); 4] = [
    ("run", "metadata"),
    ("run", "kwargs"),
    ("thread", "values"),
    ("thread", "error"),
];
const WEBHOOK_KEY_ORDER: &str = "__key_order__";

/// The keys of an object `encrypt_obj` splits, in order: a key, or `[key, order]` for a nested
/// object it encrypts on its own.
fn key_order(model: &str, field: &str, v: &Value) -> Value {
    let Value::Object(m) = v else {
        return Value::Null;
    };
    Value::Array(
        m.iter()
            .map(|(k, x)| match x {
                Value::Object(n) if !n.is_empty() && nested(model, field).contains(&k.as_str()) => {
                    json!([k, key_order(model, k, x)])
                }
                _ => json!(k),
            })
            .collect(),
    )
}

fn restore_key_order(v: &mut Value, order: &Value) {
    let (Value::Object(m), Value::Array(keys)) = (v, order) else {
        return;
    };
    let mut out = Map::new();
    for e in keys {
        let (k, sub) = match e {
            Value::Array(p) => (p.first().and_then(Value::as_str), p.get(1)),
            k => (k.as_str(), None),
        };
        if let Some((k, mut x)) = k.and_then(|k| m.shift_remove_entry(k)) {
            if let Some(sub) = sub {
                restore_key_order(&mut x, sub);
            }
            out.insert(k, x);
        }
    }
    out.extend(std::mem::take(m));
    *m = out;
}

impl Encryption {
    /// Encrypt one object of `model.field` (keys from `NEVER_*` kept aside), nested objects
    /// separately; adds the context marker.
    fn encrypt_obj(
        &self,
        model: &str,
        field: &str,
        path: &str,
        data: Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let Some(f) = &self.encrypt_json else {
            return Ok(data);
        };
        if data.contains_key(CONTEXT_KEY) {
            // already encrypted (a record stored again unchanged)
            return Ok(data);
        }
        let mut nested_vals = Map::new();
        let mut skipped = Map::new();
        let mut plain = Map::new();
        for (k, v) in data {
            if nested(model, field).contains(&k.as_str())
                && v.as_object().is_some_and(|m| !m.is_empty())
            {
                nested_vals.insert(k, v);
            } else if NEVER_FIELDS.contains(&k.as_str())
                || NEVER_PATHS.contains(&format!("{path}.{k}").as_str())
            {
                skipped.insert(k, v);
            } else {
                plain.insert(k, v);
            }
        }
        let ctx = EncryptionContext {
            model: Some(model.into()),
            field: Some(field.into()),
            metadata: current_context(),
        };
        let in_keys: std::collections::BTreeSet<String> = plain.keys().cloned().collect();
        let mut out = f(&ctx, plain)?;
        let out_keys: std::collections::BTreeSet<String> = out.keys().cloned().collect();
        if out_keys != in_keys {
            let added: Vec<&String> = out_keys.difference(&in_keys).collect();
            let removed: Vec<&String> = in_keys.difference(&out_keys).collect();
            return Err(format!(
                "JSON encryptor must preserve key structure for SQL JSONB merge compatibility. Added keys: {added:?}, removed keys: {removed:?}. \
                 Use per-key encryption (transform values, not keys) instead of envelope patterns."
            ));
        }
        out.extend(skipped);
        for (k, v) in nested_vals {
            let Value::Object(m) = v else { continue };
            let sub = self.encrypt_obj(model, &k, &format!("{path}.{k}"), m)?;
            out.insert(k, Value::Object(sub));
        }
        out.insert(CONTEXT_KEY.into(), Value::Object(ctx.metadata));
        Ok(out)
    }

    /// Decrypt one object (and its nested objects); unmarked data passes through.
    fn decrypt_obj(
        &self,
        model: &str,
        field: &str,
        mut data: Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        if let Some(Value::Object(stored)) = data.shift_remove(CONTEXT_KEY) {
            let f = self.decrypt_json.as_ref().ok_or_else(|| format!("Data contains custom encryption marker but no decryptor is configured for {model}"))?;
            let ctx = EncryptionContext {
                model: Some(model.into()),
                field: Some(field.into()),
                metadata: stored,
            };
            data = f(&ctx, data)?;
            data.shift_remove(CONTEXT_KEY);
        }
        for k in nested(model, field) {
            if let Some(Value::Object(m)) = data.get(*k).cloned() {
                data.insert((*k).into(), Value::Object(self.decrypt_obj(model, k, m)?));
            }
        }
        Ok(data)
    }

    /// Encrypt a field value that is a non-empty object (others are stored as they are).
    fn enc_value(&self, model: &str, field: &str, v: &mut Value) {
        if let Value::Object(m) = v {
            match self.encrypt_obj(model, field, &format!("{model}.{field}"), std::mem::take(m)) {
                Ok(e) => *m = e,
                Err(e) => panic!("encryption failed ({model}.{field}): {e}"),
            }
        }
    }

    fn dec_value(&self, model: &str, field: &str, v: &mut Value) {
        if let Value::Object(m) = v {
            match self.decrypt_obj(model, field, std::mem::take(m)) {
                Ok(d) => *m = d,
                Err(e) => panic!("decryption failed ({model}.{field}): {e}"),
            }
        }
    }

    fn enc_map(&self, model: &str, field: &str, m: &mut Map<String, Value>) {
        let mut v = Value::Object(std::mem::take(m));
        self.enc_value(model, field, &mut v);
        if let Value::Object(x) = v {
            *m = x;
        }
    }

    fn dec_map(&self, model: &str, field: &str, m: &mut Map<String, Value>) {
        let mut v = Value::Object(std::mem::take(m));
        self.dec_value(model, field, &mut v);
        if let Value::Object(x) = v {
            *m = x;
        }
    }

    pub fn encrypt_thread(&self, t: &mut Thread) {
        self.enc_map("thread", "metadata", &mut t.metadata);
        self.enc_value("thread", "config", &mut t.config);
        if let Some(v) = &mut t.values {
            self.enc_value("thread", "values", v);
        }
        if let Some(v) = &mut t.interrupts {
            self.enc_value("thread", "interrupts", v);
        }
        if let Some(v) = &mut t.error {
            self.enc_value("thread", "error", v);
        }
    }

    pub fn decrypt_thread(&self, t: &mut Thread) {
        self.dec_map("thread", "metadata", &mut t.metadata);
        self.dec_value("thread", "config", &mut t.config);
        if let Some(v) = &mut t.values {
            self.dec_value("thread", "values", v);
        }
        if let Some(v) = &mut t.interrupts {
            self.dec_value("thread", "interrupts", v);
        }
        if let Some(v) = &mut t.error {
            self.dec_value("thread", "error", v);
        }
    }

    pub fn encrypt_run(&self, r: &mut Run) {
        self.enc_map("run", "metadata", &mut r.metadata);
        self.enc_value("run", "kwargs", &mut r.kwargs);
    }

    pub fn decrypt_run(&self, r: &mut Run) {
        self.dec_map("run", "metadata", &mut r.metadata);
        self.dec_value("run", "kwargs", &mut r.kwargs);
    }

    /// A stored webhook call's body: its `WEBHOOK_FIELDS` encrypted as on their records, with
    /// their key order (encryption moves never-encrypted and nested keys last; the call is sent
    /// as it was built).
    pub fn encrypt_webhook(&self, body: &mut Value) {
        let mut order = Map::new();
        for (model, field) in WEBHOOK_FIELDS {
            if let Some(v) = body.get_mut(field) {
                order.insert(field.into(), key_order(model, field, v));
                self.enc_value(model, field, v);
            }
        }
        if let Value::Object(b) = body {
            b.insert(WEBHOOK_KEY_ORDER.into(), Value::Object(order));
        }
    }

    pub fn decrypt_webhook(&self, body: &mut Value) {
        let order = body
            .as_object_mut()
            .and_then(|b| b.shift_remove(WEBHOOK_KEY_ORDER))
            .unwrap_or(Value::Null);
        for (model, field) in WEBHOOK_FIELDS {
            if let Some(v) = body.get_mut(field) {
                self.dec_value(model, field, v);
                if let Some(o) = order.get(field) {
                    restore_key_order(v, o);
                }
            }
        }
    }

    pub fn encrypt_assistant(&self, a: &mut Assistant) {
        self.enc_map("assistant", "metadata", &mut a.metadata);
        self.enc_value("assistant", "config", &mut a.config);
        self.enc_value("assistant", "context", &mut a.context);
    }

    pub fn decrypt_assistant(&self, a: &mut Assistant) {
        self.dec_map("assistant", "metadata", &mut a.metadata);
        self.dec_value("assistant", "config", &mut a.config);
        self.dec_value("assistant", "context", &mut a.context);
    }

    pub fn encrypt_assistant_version(&self, v: &mut AssistantVersion) {
        self.enc_map("assistant", "metadata", &mut v.metadata);
        self.enc_value("assistant", "config", &mut v.config);
        self.enc_value("assistant", "context", &mut v.context);
    }

    pub fn decrypt_assistant_version(&self, v: &mut AssistantVersion) {
        self.dec_map("assistant", "metadata", &mut v.metadata);
        self.dec_value("assistant", "config", &mut v.config);
        self.dec_value("assistant", "context", &mut v.context);
    }

    pub fn encrypt_cron(&self, c: &mut Cron) {
        self.enc_map("cron", "metadata", &mut c.metadata);
        self.enc_map("cron", "payload", &mut c.payload);
    }

    pub fn decrypt_cron(&self, c: &mut Cron) {
        self.dec_map("cron", "metadata", &mut c.metadata);
        self.dec_map("cron", "payload", &mut c.payload);
    }

    /// A store item's value as stored.
    pub fn encrypt_store_value(&self, v: Map<String, Value>) -> Result<Map<String, Value>, String> {
        if v.is_empty() || self.encrypt_json.is_none() {
            return Ok(v);
        }
        self.encrypt_obj("store", "value", "store.value", v)
    }

    pub fn decrypt_store_value(&self, v: Map<String, Value>) -> Result<Map<String, Value>, String> {
        self.decrypt_obj("store", "value", v)
    }
}

/// The checkpointer cipher of the blob handlers (`"<type>+custom"`).
struct BlobCipher(Arc<Encryption>);

impl quantum_agent::checkpoint::serde::encrypted::Cipher for BlobCipher {
    fn encrypt(&self, plaintext: &[u8]) -> (String, Vec<u8>) {
        let ctx = EncryptionContext {
            model: Some("checkpoint".into()),
            field: None,
            metadata: current_context(),
        };
        match self.0.encrypt_blob.as_ref().map(|f| f(&ctx, plaintext)) {
            Some(Ok(b)) => ("custom".into(), b),
            Some(Err(e)) => panic!("blob encryption failed: {e}"),
            None => (String::new(), plaintext.to_vec()),
        }
    }

    fn decrypt(&self, name: &str, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        if name != "custom" {
            return Err(format!("unknown cipher {name:?}"));
        }
        let ctx = EncryptionContext {
            model: Some("checkpoint".into()),
            field: None,
            metadata: current_context(),
        };
        let f = self
            .0
            .decrypt_blob
            .as_ref()
            .ok_or("No blob decryptor configured")?;
        f(&ctx, ciphertext)
    }
}

/// Store values encrypted at rest by the store itself, after their index text was embedded
/// (the Postgres runtime's behaviour: its core encrypts the built-in store, the index sees
/// plaintext).
#[cfg(feature = "postgres")]
struct StoreCodec(Arc<Encryption>);

#[cfg(feature = "postgres")]
impl quantum_agent::store::base::StoreValueCodec for StoreCodec {
    fn encode(
        &self,
        _ns: &[String],
        _key: &str,
        value: Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        self.0.encrypt_store_value(value)
    }

    fn decode(
        &self,
        _ns: &[String],
        _key: &str,
        value: Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        self.0.decrypt_store_value(value)
    }
}

/// Checkpoint metadata encryption at rest (the platform's structural encryption of
/// `checkpoint.metadata`, model `"checkpoint"` field `"metadata"`): the checkpoint's own
/// system keys stay plaintext so SQL history filters keep working, the run's extras go
/// through the JSON handlers (`QUANTUM_AGENT_ENCRYPT_CHECKPOINT_METADATA`; the OSS reference
/// server never encrypts metadata, so this is off unless the deployment opts in).
struct CheckpointMetaCodec(Arc<Encryption>);

/// The checkpoint's system keys, plaintext (the platform's `NEVER_ENCRYPT_PATHS` entries
/// under `checkpoint.metadata.`).
const CHECKPOINT_META_PLAINTEXT_KEYS: &[&str] = &[
    "source",
    "step",
    "parents",
    "run_attempt",
    "counters_since_delta_snapshot",
];

/// `QUANTUM_AGENT_ENCRYPT_CHECKPOINT_METADATA=1`: the platform deployment's checkpoint metadata
/// encryption (the OSS reference server never encrypts metadata; the gaps parity keeps it off).
fn checkpoint_metadata_encryption_enabled() -> bool {
    std::env::var("QUANTUM_AGENT_ENCRYPT_CHECKPOINT_METADATA")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

impl MetaCodec for CheckpointMetaCodec {
    fn encrypt_meta(&self, meta: &mut Value) {
        let Value::Object(m) = meta else { return };
        if m.contains_key(CONTEXT_KEY) {
            // already encrypted (a checkpoint stored again unchanged)
            return;
        }
        let extras: Map<String, Value> = m
            .iter()
            .filter(|(k, _)| {
                !CHECKPOINT_META_PLAINTEXT_KEYS.contains(&k.as_str()) && k.as_str() != CONTEXT_KEY
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if extras.is_empty() {
            return;
        }
        match self
            .0
            .encrypt_obj("checkpoint", "metadata", "checkpoint.metadata", extras)
        {
            Ok(enc) => m.extend(enc),
            Err(e) => panic!("checkpoint metadata encryption failed: {e}"),
        }
    }

    fn decrypt_meta(&self, meta: &mut Value) {
        let Value::Object(m) = meta else { return };
        let Some(Value::Object(stored)) = m.get(CONTEXT_KEY).cloned() else {
            return;
        };
        let f = self.0.decrypt_json.as_ref().unwrap_or_else(|| {
            panic!("checkpoint metadata has the encryption marker but no JSON decryptor")
        });
        let plain: Map<String, Value> = m
            .iter()
            .filter(|(k, _)| {
                !CHECKPOINT_META_PLAINTEXT_KEYS.contains(&k.as_str()) && k.as_str() != CONTEXT_KEY
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let ctx = EncryptionContext {
            model: Some("checkpoint".into()),
            field: Some("metadata".into()),
            metadata: stored,
        };
        let decrypted =
            f(&ctx, plain).unwrap_or_else(|e| panic!("checkpoint metadata decryption failed: {e}"));
        m.extend(decrypted);
        m.shift_remove(CONTEXT_KEY);
    }
}

/// Wrap the record store with JSON encryption and give the checkpointer the blob cipher. On
/// Postgres the store encrypts its values itself (a value codec), and the API then hands the
/// store plaintext. In memory the API encrypts store values before `put`, as the in-memory
/// runtime does (its index embeds what it is given).
pub(crate) fn wrap(enc: Arc<Encryption>, meta: Arc<dyn MetaStore>, sources: Sources) -> Wrapped {
    let Sources { saver, store } = sources;
    let meta: Arc<dyn MetaStore> = if enc.has_json() {
        Arc::new(EncryptedMeta {
            inner: meta,
            enc: enc.clone(),
        })
    } else {
        meta
    };
    let (store, store_codec) = match store {
        #[cfg(feature = "postgres")]
        StoreSource::Postgres(p) if enc.encrypt_json.is_some() => (
            StoreSource::Postgres(p.with_value_codec(Arc::new(StoreCodec(enc.clone())))),
            true,
        ),
        other => (other, false),
    };
    let saver = if enc.encrypt_blob.is_some() {
        saver.with_cipher_if_builtin(Arc::new(BlobCipher(enc.clone())))
    } else {
        saver
    };
    // checkpoint metadata encryption (`QUANTUM_AGENT_ENCRYPT_CHECKPOINT_METADATA`): off by default —
    // the OSS reference server never encrypts metadata (the gaps diff compares handler calls);
    // the platform deployment opts in
    let meta_codec = (checkpoint_metadata_encryption_enabled() && enc.has_json())
        .then(|| Arc::new(CheckpointMetaCodec(enc)) as Arc<dyn MetaCodec>);
    Wrapped {
        meta,
        sources: Sources { saver, store },
        store_codec,
        meta_codec,
    }
}

pub(crate) struct Wrapped {
    pub(crate) meta: Arc<dyn MetaStore>,
    pub(crate) sources: Sources,
    pub(crate) store_codec: bool,
    pub(crate) meta_codec: Option<Arc<dyn MetaCodec>>,
}

/// A [`MetaStore`] that encrypts records on the way in and decrypts them on the way out.
pub struct EncryptedMeta {
    inner: Arc<dyn MetaStore>,
    enc: Arc<Encryption>,
}

macro_rules! enc_modify {
    ($self:ident, $method:ident, $id:expr, $f:expr, $dec:ident, $enc:ident) => {{
        let enc = $self.enc.clone();
        let f = $f;
        let mut wrapped = |r: &mut _| {
            enc.$dec(r);
            f(r);
            enc.$enc(r);
        };
        Ok($self.inner.$method($id, &mut wrapped).await?.map(|mut r| {
            $self.enc.$dec(&mut r);
            r
        }))
    }};
}

impl EncryptedMeta {
    fn dec<T>(&self, v: Option<T>, f: impl Fn(&Encryption, &mut T)) -> Option<T> {
        v.map(|mut r| {
            f(&self.enc, &mut r);
            r
        })
    }

    fn dec_all<T>(&self, mut v: Vec<T>, f: impl Fn(&Encryption, &mut T)) -> Vec<T> {
        v.iter_mut().for_each(|r| f(&self.enc, r));
        v
    }
}

#[async_trait]
impl MetaStore for EncryptedMeta {
    fn is_postgres_runtime(&self) -> bool {
        self.inner.is_postgres_runtime()
    }

    fn pool_status(&self) -> crate::meta::PoolStatus {
        self.inner.pool_status()
    }

    async fn ping(&self) -> Result<(), String> {
        self.inner.ping().await
    }

    async fn assistant_get(&self, id: &str) -> DbResult<Option<Assistant>> {
        Ok(self.dec(
            self.inner.assistant_get(id).await?,
            Encryption::decrypt_assistant,
        ))
    }
    async fn assistant_create(
        &self,
        mut a: Assistant,
        mut versions: Vec<AssistantVersion>,
    ) -> DbResult<()> {
        self.enc.encrypt_assistant(&mut a);
        versions
            .iter_mut()
            .for_each(|v| self.enc.encrypt_assistant_version(v));
        self.inner.assistant_create(a, versions).await
    }
    async fn assistant_update(
        &self,
        id: &str,
        f: ModifyIf<'_, Assistant>,
    ) -> DbResult<Option<Assistant>> {
        let enc = self.enc.clone();
        let mut wrapped = |a: &mut Assistant| {
            enc.decrypt_assistant(a);
            let ok = f(a);
            enc.encrypt_assistant(a);
            ok
        };
        Ok(self.dec(
            self.inner.assistant_update(id, &mut wrapped).await?,
            Encryption::decrypt_assistant,
        ))
    }
    async fn assistant_versions(
        &self,
        id: &str,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<Option<Vec<AssistantVersion>>> {
        let seen = |a: &Assistant| {
            let mut a = a.clone();
            self.enc.decrypt_assistant(&mut a);
            visible(&a)
        };
        Ok(self
            .inner
            .assistant_versions(id, &seen)
            .await?
            .map(|vs| self.dec_all(vs, Encryption::decrypt_assistant_version)))
    }
    async fn assistant_set_latest(
        &self,
        id: &str,
        version: i64,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<SetLatest> {
        let seen = |a: &Assistant| {
            let mut a = a.clone();
            self.enc.decrypt_assistant(&mut a);
            visible(&a)
        };
        Ok(
            match self.inner.assistant_set_latest(id, version, &seen).await? {
                SetLatest::Set(mut a) => {
                    self.enc.decrypt_assistant(&mut a);
                    SetLatest::Set(a)
                }
                other => other,
            },
        )
    }
    async fn assistant_delete(&self, id: &str) -> DbResult<bool> {
        self.inner.assistant_delete(id).await
    }
    async fn assistant_list(&self) -> DbResult<Vec<Assistant>> {
        Ok(self.dec_all(
            self.inner.assistant_list().await?,
            Encryption::decrypt_assistant,
        ))
    }

    async fn thread_get(&self, id: &str) -> DbResult<Option<Thread>> {
        Ok(self.dec(self.inner.thread_get(id).await?, Encryption::decrypt_thread))
    }
    async fn thread_metadata(&self, id: &str) -> DbResult<Option<Map<String, Value>>> {
        let mut metadata = self.inner.thread_metadata(id).await?;
        if let Some(metadata) = &mut metadata {
            self.enc.dec_map("thread", "metadata", metadata);
        }
        Ok(metadata)
    }
    async fn assistant_and_thread(
        &self,
        assistant_id: &str,
        thread_id: &str,
    ) -> DbResult<(Option<Assistant>, Option<Thread>)> {
        let (a, t) = self
            .inner
            .assistant_and_thread(assistant_id, thread_id)
            .await?;
        Ok((
            self.dec(a, Encryption::decrypt_assistant),
            self.dec(t, Encryption::decrypt_thread),
        ))
    }
    async fn thread_put(&self, mut t: Thread) -> DbResult<()> {
        self.enc.encrypt_thread(&mut t);
        self.inner.thread_put(t).await
    }
    async fn thread_insert_new(&self, mut t: Thread) -> DbResult<bool> {
        self.enc.encrypt_thread(&mut t);
        self.inner.thread_insert_new(t).await
    }
    async fn thread_modify(&self, id: &str, f: Modify<'_, Thread>) -> DbResult<Option<Thread>> {
        enc_modify!(self, thread_modify, id, f, decrypt_thread, encrypt_thread)
    }
    async fn thread_delete(&self, id: &str) -> DbResult<bool> {
        self.inner.thread_delete(id).await
    }
    async fn thread_copy_with_checkpoints(
        &self,
        saver: &quantum_agent::checkpoint::base::Saver,
        source: &str,
        mut t: Thread,
    ) -> DbResult<bool> {
        self.enc.encrypt_thread(&mut t);
        self.inner
            .thread_copy_with_checkpoints(saver, source, t)
            .await
    }
    async fn thread_delete_with_checkpoints(
        &self,
        saver: &quantum_agent::checkpoint::base::Saver,
        id: &str,
    ) -> DbResult<Option<Vec<String>>> {
        self.inner.thread_delete_with_checkpoints(saver, id).await
    }
    async fn thread_list(&self) -> DbResult<Vec<Thread>> {
        Ok(self.dec_all(self.inner.thread_list().await?, Encryption::decrypt_thread))
    }
    async fn thread_ids(&self) -> DbResult<Vec<String>> {
        self.inner.thread_ids().await
    }

    async fn run_get(&self, run_id: &str) -> DbResult<Option<Run>> {
        Ok(self.dec(self.inner.run_get(run_id).await?, Encryption::decrypt_run))
    }
    async fn run_put(&self, mut r: Run) -> DbResult<()> {
        self.enc.encrypt_run(&mut r);
        self.inner.run_put(r).await
    }
    async fn run_modify(&self, run_id: &str, f: Modify<'_, Run>) -> DbResult<Option<Run>> {
        enc_modify!(self, run_modify, run_id, f, decrypt_run, encrypt_run)
    }
    async fn run_delete(&self, run_id: &str) -> DbResult<bool> {
        self.inner.run_delete(run_id).await
    }
    async fn run_delete_with_checkpoints(
        &self,
        saver: &quantum_agent::checkpoint::base::Saver,
        thread_id: &str,
        run_id: &str,
    ) -> DbResult<bool> {
        self.inner
            .run_delete_with_checkpoints(saver, thread_id, run_id)
            .await
    }
    async fn run_list(&self, thread_id: &str) -> DbResult<Vec<Run>> {
        Ok(self.dec_all(
            self.inner.run_list(thread_id).await?,
            Encryption::decrypt_run,
        ))
    }
    async fn run_of_thread(&self, thread_id: &str, run_id: &str) -> DbResult<Option<Run>> {
        Ok(self.dec(
            self.inner.run_of_thread(thread_id, run_id).await?,
            Encryption::decrypt_run,
        ))
    }
    async fn thread_runs(&self, thread_id: &str) -> DbResult<Option<Vec<Run>>> {
        Ok(self
            .inner
            .thread_runs(thread_id)
            .await?
            .map(|v| self.dec_all(v, Encryption::decrypt_run)))
    }
    async fn run_list_active(&self) -> DbResult<Vec<Run>> {
        Ok(self.dec_all(self.inner.run_list_active().await?, Encryption::decrypt_run))
    }
    async fn assistant_runs_in_flight(&self, assistant_id: &str) -> DbResult<Vec<Run>> {
        Ok(self.dec_all(
            self.inner.assistant_runs_in_flight(assistant_id).await?,
            Encryption::decrypt_run,
        ))
    }

    async fn cron_get(&self, id: &str) -> DbResult<Option<Cron>> {
        Ok(self.dec(self.inner.cron_get(id).await?, Encryption::decrypt_cron))
    }
    async fn cron_put(&self, mut c: Cron) -> DbResult<()> {
        self.enc.encrypt_cron(&mut c);
        self.inner.cron_put(c).await
    }
    async fn cron_modify(&self, id: &str, f: Modify<'_, Cron>) -> DbResult<Option<Cron>> {
        enc_modify!(self, cron_modify, id, f, decrypt_cron, encrypt_cron)
    }
    async fn cron_delete(&self, id: &str) -> DbResult<bool> {
        self.inner.cron_delete(id).await
    }
    async fn cron_list(&self) -> DbResult<Vec<Cron>> {
        Ok(self.dec_all(self.inner.cron_list().await?, Encryption::decrypt_cron))
    }

    // searches filter decrypted records
    async fn thread_search(&self, q: &ThreadQuery) -> DbResult<(Vec<Thread>, bool)> {
        let mut rows: Vec<Thread> = self
            .thread_list()
            .await?
            .into_iter()
            .filter(|t| q.matches(t))
            .collect();
        crate::meta::sort_by_field(&mut rows, Thread::to_json, &q.sort_by, q.desc);
        Ok(crate::meta::page_of(rows, q.offset, q.limit))
    }
    async fn thread_count(&self, q: &ThreadQuery) -> DbResult<usize> {
        Ok(self
            .thread_list()
            .await?
            .iter()
            .filter(|t| q.matches(t))
            .count())
    }
    async fn assistant_search(&self, q: &AssistantQuery) -> DbResult<(Vec<Assistant>, bool)> {
        let mut rows: Vec<Assistant> = self
            .assistant_list()
            .await?
            .into_iter()
            .filter(|a| q.matches(a))
            .collect();
        crate::meta::sort_by_field(&mut rows, Assistant::to_json, &q.sort_by, q.desc);
        Ok(crate::meta::page_of(rows, q.offset, q.limit))
    }
    async fn assistant_count(&self, q: &AssistantQuery) -> DbResult<usize> {
        Ok(self
            .assistant_list()
            .await?
            .iter()
            .filter(|a| q.matches(a))
            .count())
    }
    async fn threads_of_assistant(&self, assistant_id: &str) -> DbResult<Vec<Thread>> {
        Ok(self
            .thread_list()
            .await?
            .into_iter()
            .filter(|t| {
                t.metadata.get("assistant_id").and_then(Value::as_str) == Some(assistant_id)
            })
            .collect())
    }
    async fn cron_claim(&self, id: &str, due: &str, next: &str) -> DbResult<bool> {
        // `next_run_date` is not encrypted: the backend's claim works as is
        self.inner.cron_claim(id, due, next).await
    }
    async fn run_claim(
        &self,
        run: &Run,
        owner: &str,
        lease_secs: f64,
    ) -> DbResult<crate::meta::Claim> {
        Ok(match self.inner.run_claim(run, owner, lease_secs).await? {
            crate::meta::Claim::Claimed(mut r) => {
                self.enc.decrypt_run(&mut r);
                crate::meta::Claim::Claimed(r)
            }
            other => other,
        })
    }
    async fn run_insert_new(&self, mut r: Run, owner: Option<(&str, f64)>) -> DbResult<bool> {
        self.enc.encrypt_run(&mut r);
        self.inner.run_insert_new(r, owner).await
    }
    async fn run_put_owned(&self, mut r: Run, owner: &str, lease_secs: f64) -> DbResult<()> {
        self.enc.encrypt_run(&mut r);
        self.inner.run_put_owned(r, owner, lease_secs).await
    }
    async fn release_lease(&self, run_id: &str) -> DbResult<()> {
        self.inner.release_lease(run_id).await
    }
    async fn release_pending(&self, owner: &str) -> DbResult<()> {
        self.inner.release_pending(owner).await
    }
    async fn run_take(&self, run_id: &str, owner: &str, lease_secs: f64) -> DbResult<Option<Run>> {
        Ok(self.dec(
            self.inner.run_take(run_id, owner, lease_secs).await?,
            Encryption::decrypt_run,
        ))
    }
    async fn renew_leases(&self, owner: &str, run_ids: &[String], lease_secs: f64) -> DbResult<()> {
        self.inner.renew_leases(owner, run_ids, lease_secs).await
    }
    async fn expired_runs(&self) -> DbResult<Vec<Run>> {
        Ok(self.dec_all(self.inner.expired_runs().await?, Encryption::decrypt_run))
    }
    async fn run_create(
        &self,
        mut r: Run,
        owner: Option<(&str, f64)>,
        only_new: bool,
        ft: Modify<'_, Thread>,
    ) -> DbResult<bool> {
        self.enc.encrypt_run(&mut r);
        let enc = self.enc.clone();
        let mut wt = |t: &mut Thread| {
            enc.decrypt_thread(t);
            ft(t);
            enc.encrypt_thread(t);
        };
        self.inner.run_create(r, owner, only_new, &mut wt).await
    }
    async fn run_finish(
        &self,
        thread_id: &str,
        run_id: &str,
        ft: Modify<'_, Thread>,
        fr: crate::meta::ModifyIf<'_, Run>,
        delete: bool,
        webhook: Option<&crate::meta::WebhookCall<'_>>,
    ) -> DbResult<Option<Option<Run>>> {
        let body = webhook.map(|w| {
            let enc = self.enc.clone();
            move |r: Option<&Run>| {
                let r = r.cloned().map(|mut r| {
                    enc.decrypt_run(&mut r);
                    r
                });
                let mut b = (w.body)(r.as_ref());
                enc.encrypt_webhook(&mut b);
                b
            }
        });
        let webhook = webhook
            .zip(body.as_ref())
            .map(|(w, body)| crate::meta::WebhookCall {
                owner: w.owner,
                lease_secs: w.lease_secs,
                body,
            });
        let (e1, e2) = (self.enc.clone(), self.enc.clone());
        let mut wt = |t: &mut Thread| {
            e1.decrypt_thread(t);
            ft(t);
            e1.encrypt_thread(t);
        };
        let mut wr = |r: &mut Run| {
            e2.decrypt_run(r);
            let mine = fr(r);
            e2.encrypt_run(r);
            mine
        };
        Ok(self
            .inner
            .run_finish(
                thread_id,
                run_id,
                &mut wt,
                &mut wr,
                delete,
                webhook.as_ref(),
            )
            .await?
            .map(|r| self.dec(r, Encryption::decrypt_run)))
    }
    async fn take_webhooks(
        &self,
        owner: &str,
        lease_secs: f64,
        limit: i64,
    ) -> DbResult<Vec<(String, Value)>> {
        let mut calls = self.inner.take_webhooks(owner, lease_secs, limit).await?;
        calls
            .iter_mut()
            .for_each(|(_, b)| self.enc.decrypt_webhook(b));
        Ok(calls)
    }
    async fn renew_webhooks(
        &self,
        owner: &str,
        run_ids: &[String],
        lease_secs: f64,
    ) -> DbResult<()> {
        self.inner.renew_webhooks(owner, run_ids, lease_secs).await
    }
    async fn webhook_done(&self, run_id: &str) -> DbResult<()> {
        self.inner.webhook_done(run_id).await
    }
    async fn take_expired(
        &self,
        owner: &str,
        lease_secs: f64,
        skip: &[String],
    ) -> DbResult<Vec<Run>> {
        Ok(self.dec_all(
            self.inner.take_expired(owner, lease_secs, skip).await?,
            Encryption::decrypt_run,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent::checkpoint::serde::encrypted::MetaCodec;

    fn enc() -> Encryption {
        Encryption::new()
            .encrypt_json(|_, d| {
                Ok(d.into_iter()
                    .map(|(k, v)| (k, json!(format!("enc:{v}"))))
                    .collect())
            })
            .decrypt_json(|_, d| {
                Ok(d.into_iter()
                    .map(
                        |(k, v)| match v.as_str().and_then(|s| s.strip_prefix("enc:")) {
                            Some(s) => (k, serde_json::from_str(s).unwrap()),
                            None => (k, v),
                        },
                    )
                    .collect())
            })
    }

    #[test]
    fn decryption_keeps_the_key_order_of_a_record_read_with_sorted_keys() {
        let e = enc();
        let mut t = Thread::new("t".into(), Map::new());
        t.values = Some(json!({"zeta": "z", "alpha": "a", "mid": "m"}));
        e.encrypt_thread(&mut t);
        t.values.as_mut().unwrap().sort_all_objects();
        e.decrypt_thread(&mut t);
        let keys: Vec<&String> = t
            .values
            .as_ref()
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(keys, ["alpha", "mid", "zeta"]);
    }

    #[test]
    fn round_trip_keeps_skipped_and_nested() {
        let e = enc();
        let mut r: Run = serde_json::from_value(json!({
            "run_id": "r", "thread_id": "t", "assistant_id": "a", "metadata": {"owner": "u", "assistant_id": "a"}, "status": "pending",
            "kwargs": {"input": {"q": 1}, "config": {"configurable": {"thread_id": "t", "k": "v"}, "recursion_limit": 5}, "temporary": false, "stream_mode": ["values"]},
            "multitask_strategy": "enqueue", "created_at": "", "updated_at": "", "cancel_reason": null, "cancel_action": null,
        }))
        .unwrap();
        let plain = r.clone();
        e.encrypt_run(&mut r);
        assert_eq!(r.metadata["owner"], json!("enc:\"u\""));
        assert_eq!(r.metadata["assistant_id"], json!("a"));
        assert_eq!(r.kwargs["temporary"], json!(false));
        assert_eq!(r.kwargs["config"]["recursion_limit"], json!(5));
        assert_eq!(r.kwargs["config"]["configurable"]["thread_id"], json!("t"));
        assert_eq!(r.kwargs["config"]["configurable"]["k"], json!("enc:\"v\""));
        assert_eq!(r.kwargs["input"]["q"], json!("enc:1"));
        assert!(r.kwargs["input"].get(CONTEXT_KEY).is_some());
        e.decrypt_run(&mut r);
        assert_eq!(r.metadata, plain.metadata);
        assert_eq!(r.kwargs, plain.kwargs);
    }

    #[test]
    fn key_changes_are_refused() {
        let e = Encryption::new().encrypt_json(|_, _| Ok(Map::new()));
        assert!(
            e.encrypt_obj(
                "thread",
                "metadata",
                "thread.metadata",
                json!({"a": 1}).as_object().unwrap().clone()
            )
            .unwrap_err()
            .contains("preserve key structure")
        );
    }

    #[test]
    fn checkpoint_metadata_codec_keeps_system_keys_and_roundtrips() {
        let e = enc();
        let codec = CheckpointMetaCodec(Arc::new(e));
        let plain = json!({
            "source": "loop", "step": 3, "parents": {}, "run_attempt": 1,
            "soak_op": "rw-abc123", "model_name": "gpt-4o", "thread_id": "t1", "run_id": "r1",
        });
        let mut m = plain.clone();
        codec.encrypt_meta(&mut m);
        // system keys stay plaintext (SQL history filters keep working)
        assert_eq!(m["source"], json!("loop"));
        assert_eq!(m["step"], json!(3));
        assert_eq!(m["parents"], json!({}));
        assert_eq!(m["run_attempt"], json!(1));
        // system-ish id keys of the NEVER list stay plaintext too
        assert_eq!(m["thread_id"], json!("t1"));
        assert_eq!(m["run_id"], json!("r1"));
        // the run's extras are encrypted, and the context marker is present
        assert_ne!(m["soak_op"], json!("rw-abc123"));
        assert!(m.get(CONTEXT_KEY).is_some());
        codec.decrypt_meta(&mut m);
        assert_eq!(m, plain);
    }

    #[test]
    fn checkpoint_metadata_codec_skips_plaintext_and_double_encrypt() {
        let e = enc();
        let codec = CheckpointMetaCodec(Arc::new(e));
        // a metadata without extras (only system keys) passes through untouched
        let mut m = json!({"source": "input", "step": -1, "parents": {}});
        codec.encrypt_meta(&mut m);
        assert_eq!(m, json!({"source": "input", "step": -1, "parents": {}}));
        // an already-encrypted metadata (the marker) is not encrypted twice
        let mut m =
            json!({"source": "loop", "step": 1, "parents": {}, "soak_op": "rw-x", CONTEXT_KEY: {}});
        let before = m.clone();
        codec.encrypt_meta(&mut m);
        assert_eq!(m, before);
    }
}
