//! Long-term store configuration (`quantum-agent.json` `store`, `QUANTUM_AGENT_STORE`): the semantic index
//! (`index: {dims, embed, fields}`) and item TTL (`ttl: {refresh_on_read, default_ttl,
//! sweep_interval_minutes}`), and the embedding models `index.embed` names.
//!
//! `embed` is `"<provider>:<model>"` — `openai:<model>` calls an OpenAI-compatible
//! `/embeddings` endpoint (`OPENAI_BASE_URL`, default `https://api.openai.com/v1`, and
//! `OPENAI_API_KEY`), the reference's `init_embeddings("openai:…")` — or a function registered in
//! code ([`FnEmbeddings`], what the CLI generates for `"<crate dir>:<function>"`).

use std::sync::Arc;
use std::time::Duration;

use quantum_agent::checkpoint::value::{BoxFut, Error, fail};
use quantum_agent::store::base::{Embeddings, IndexConfig, TtlConfig};
use serde_json::{Value, json};

/// `store` options.
#[derive(Clone, Default)]
pub struct StoreOptions {
    pub index: Option<IndexConfig>,
    pub ttl: Option<TtlConfig>,
}

impl std::fmt::Debug for StoreOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreOptions").field("index_dims", &self.index.as_ref().map(|i| i.dims)).field("ttl", &self.ttl).finish()
    }
}

impl StoreOptions {
    /// Parse `store`; `custom` is the embedding function registered in code (used when
    /// `index.embed` names a crate function, or when given without `embed`).
    pub fn from_json(v: &Value, custom: Option<Arc<dyn Embeddings>>) -> Result<Self, String> {
        let o = v.as_object().ok_or("`store` must be an object")?;
        let index = match o.get("index").filter(|i| !i.is_null()) {
            None => None,
            Some(i) => {
                let dims = i.get("dims").and_then(Value::as_u64).ok_or("store.index.dims must be a positive integer")? as usize;
                let fields = i.get("fields").and_then(Value::as_array).map(|a| a.iter().filter_map(|f| f.as_str().map(String::from)).collect());
                let embed = match (i.get("embed").and_then(Value::as_str), custom) {
                    (_, Some(c)) => c,
                    (Some(spec), None) => resolve(spec, dims)?,
                    (None, None) => return Err("store.index.embed is required".into()),
                };
                Some(IndexConfig { dims, embed, fields, text_fields: None })
            }
        };
        let ttl = o.get("ttl").filter(|t| !t.is_null()).map(|t| TtlConfig {
            refresh_on_read: t.get("refresh_on_read").and_then(Value::as_bool),
            default_ttl: t.get("default_ttl").and_then(Value::as_f64),
            sweep_interval_minutes: t.get("sweep_interval_minutes").and_then(Value::as_f64),
        });
        Ok(StoreOptions { index, ttl })
    }
}

/// `"<provider>:<model>"` (`init_embeddings`); `openai` is the provider supported.
pub fn resolve(spec: &str, dims: usize) -> Result<Arc<dyn Embeddings>, String> {
    let (provider, model) = spec.split_once(':').ok_or_else(|| format!("store.index.embed must be '<provider>:<model>' (e.g. 'openai:text-embedding-3-small'), got {spec:?}"))?;
    match provider {
        "openai" => Ok(Arc::new(OpenAiEmbeddings::from_env(model, Some(dims)))),
        other => Err(format!(
            "Could not load embeddings '{spec}': provider '{other}' is not supported by the Rust server (use 'openai:<model>' with an \
             OpenAI-compatible endpoint, or an embedding function in code)"
        )),
    }
}

/// An OpenAI-compatible `/embeddings` client.
pub struct OpenAiEmbeddings {
    pub model: String,
    pub base_url: String,
    api_key: Option<String>,
    /// Sent as `dimensions` for `text-embedding-3-*` models.
    pub dimensions: Option<usize>,
    http: reqwest::Client,
}

impl OpenAiEmbeddings {
    pub fn from_env(model: &str, dims: Option<usize>) -> Self {
        let base = std::env::var("OPENAI_BASE_URL").or_else(|_| std::env::var("OPENAI_API_BASE")).unwrap_or_else(|_| "https://api.openai.com/v1".into());
        OpenAiEmbeddings::new(model, &base, std::env::var("OPENAI_API_KEY").ok(), dims)
    }

    pub fn new(model: &str, base_url: &str, api_key: Option<String>, dims: Option<usize>) -> Self {
        OpenAiEmbeddings {
            model: model.into(),
            base_url: base_url.trim_end_matches('/').into(),
            api_key,
            dimensions: dims.filter(|_| model.starts_with("text-embedding-3")),
            http: reqwest::Client::builder().timeout(Duration::from_secs(60)).build().unwrap_or_default(),
        }
    }

    async fn call(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, Error> {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let mut body = json!({"model": self.model, "input": input, "encoding_format": "float"});
        if let Some(d) = self.dimensions {
            body["dimensions"] = json!(d);
        }
        let mut req = self.http.post(format!("{}/embeddings", self.base_url)).json(&body);
        if let Some(k) = &self.api_key {
            req = req.bearer_auth(k);
        }
        let res = req.send().await.map_err(|e| fail("APIConnectionError", e.to_string()))?;
        let status = res.status();
        let v: Value = res.json().await.map_err(|e| fail("APIError", e.to_string()))?;
        if !status.is_success() {
            return Err(fail("APIError", format!("embeddings request failed ({status}): {v}")));
        }
        let mut data: Vec<&Value> = v.get("data").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
        data.sort_by_key(|d| d.get("index").and_then(Value::as_u64).unwrap_or(0));
        data.into_iter()
            .map(|d| {
                d.get("embedding").and_then(Value::as_array).map(|e| e.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect()).ok_or_else(|| fail("APIError", "embedding missing"))
            })
            .collect()
    }
}

impl Embeddings for OpenAiEmbeddings {
    fn embed_documents(&self, texts: Vec<String>) -> BoxFut<Result<Vec<Vec<f32>>, Error>> {
        let me = OpenAiEmbeddings { model: self.model.clone(), base_url: self.base_url.clone(), api_key: self.api_key.clone(), dimensions: self.dimensions, http: self.http.clone() };
        Box::pin(async move { me.call(texts).await })
    }

    fn embed_query(&self, text: String) -> BoxFut<Result<Vec<f32>, Error>> {
        let me = OpenAiEmbeddings { model: self.model.clone(), base_url: self.base_url.clone(), api_key: self.api_key.clone(), dimensions: self.dimensions, http: self.http.clone() };
        Box::pin(async move { Ok(me.call(vec![text]).await?.into_iter().next().unwrap_or_default()) })
    }
}

type EmbedFn = Arc<dyn Fn(Vec<String>) -> BoxFut<Result<Vec<Vec<f32>>, Error>> + Send + Sync>;

/// An embedding function (`ensure_embeddings(aembed_texts)`): documents and queries alike.
#[derive(Clone)]
pub struct FnEmbeddings(EmbedFn);

impl FnEmbeddings {
    pub fn new<F, Fut>(f: F) -> Self
    where
        F: Fn(Vec<String>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Vec<Vec<f32>>, Error>> + Send + 'static,
    {
        FnEmbeddings(Arc::new(move |t| Box::pin(f(t))))
    }

    /// A synchronous function.
    pub fn sync(f: impl Fn(&[String]) -> Vec<Vec<f32>> + Send + Sync + 'static) -> Self {
        let f = Arc::new(f);
        FnEmbeddings(Arc::new(move |t| {
            let f = f.clone();
            Box::pin(async move { Ok(f(&t)) })
        }))
    }
}

impl Embeddings for FnEmbeddings {
    fn embed_documents(&self, texts: Vec<String>) -> BoxFut<Result<Vec<Vec<f32>>, Error>> {
        (self.0)(texts)
    }

    fn embed_query(&self, text: String) -> BoxFut<Result<Vec<f32>, Error>> {
        let f = self.0.clone();
        Box::pin(async move { Ok(f(vec![text]).await?.into_iter().next().unwrap_or_default()) })
    }
}

/// `checkpointer` options (`QUANTUM_AGENT_CHECKPOINTER`): the thread TTL defaults
/// (`ttl: {strategy, default_ttl, sweep_interval_minutes, sweep_limit}`).
#[derive(Clone, Debug, Default)]
pub struct CheckpointerOptions {
    pub default_ttl: Option<crate::model::ThreadTtl>,
    pub sweep_interval: Option<Duration>,
}

impl CheckpointerOptions {
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let o = v.as_object().ok_or("`checkpointer` must be an object")?;
        // `backend` as upstream's discriminator: `default` (memory or Postgres), `custom` (needs
        // `path`, registered in code: `Setup::checkpointer`); a `path` without a backend is custom
        let has_path = o.get("path").is_some_and(|p| !p.is_null());
        match o.get("backend").and_then(Value::as_str) {
            None | Some("default") | Some("custom") => {}
            Some("mongo") => return Err("checkpointer.backend 'mongo' (the licensed runtime's MongoDB checkpointer) has no Rust implementation; serve a MongoDB `BaseCheckpointSaver` through `checkpointer.path`".into()),
            Some(b) => return Err(format!("checkpointer.backend '{b}' must be 'default', 'custom' or 'mongo'")),
        }
        if o.get("backend").and_then(Value::as_str) == Some("custom") && !has_path {
            return Err("checkpointer.backend 'custom' requires `path`".into());
        }
        if let Some(sd) = o.get("serde").filter(|v| !v.is_null()) {
            validate_serde(sd)?;
        }
        let mut out = CheckpointerOptions::default();
        if let Some(t) = o.get("ttl").filter(|t| !t.is_null()) {
            let strategy = t.get("strategy").and_then(Value::as_str).unwrap_or("delete");
            if let Some(minutes) = t.get("default_ttl").and_then(Value::as_f64) {
                out.default_ttl = crate::model::ThreadTtl::parse(&json!({"strategy": strategy, "ttl": minutes}))?;
            }
            out.sweep_interval = t.get("sweep_interval_minutes").and_then(Value::as_f64).map(|m| Duration::from_secs_f64((m * 60.0).max(0.05)));
        }
        Ok(out)
    }
}

/// `checkpointer.serde` (upstream `SerdeConfig`): `allowed_json_modules` (a list of module
/// paths, `true` or null) and `pickle_fallback` (bool). Both decide which *Python* objects a
/// checkpoint may revive (constructor payloads of allowed modules, pickled values); the Rust
/// serializer reads every extension payload as its JSON view — upstream's behaviour for modules
/// not allowed — and never writes pickle, so a valid setting changes nothing here.
fn validate_serde(v: &Value) -> Result<(), String> {
    let o = v.as_object().ok_or("`checkpointer.serde` must be an object")?;
    for k in o.keys() {
        if !matches!(k.as_str(), "allowed_json_modules" | "allowed_msgpack_modules" | "pickle_fallback") {
            return Err(format!("checkpointer.serde: unknown key `{k}`"));
        }
    }
    for k in ["allowed_json_modules", "allowed_msgpack_modules"] {
        match o.get(k) {
            None | Some(Value::Null) | Some(Value::Bool(true)) => {}
            Some(Value::Array(mods)) if mods.iter().all(|m| m.as_array().is_some_and(|p| p.iter().all(Value::is_string))) => {}
            Some(other) => return Err(format!("checkpointer.serde.{k} must be a list of module paths (lists of strings), true or null; got {other}")),
        }
    }
    if o.get("pickle_fallback").is_some_and(|p| !p.is_boolean() && !p.is_null()) {
        return Err("checkpointer.serde.pickle_fallback must be a boolean".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_store_and_checkpointer() {
        let custom: Arc<dyn Embeddings> = Arc::new(FnEmbeddings::sync(|t| t.iter().map(|_| vec![1.0, 0.0]).collect()));
        let s = StoreOptions::from_json(&json!({"index": {"dims": 2, "embed": "./e:embed", "fields": ["text"]}, "ttl": {"default_ttl": 5}}), Some(custom)).unwrap();
        assert_eq!(s.index.as_ref().unwrap().dims, 2);
        assert_eq!(s.index.as_ref().unwrap().fields.as_deref(), Some(&["text".to_string()][..]));
        assert_eq!(s.ttl.unwrap().default_ttl, Some(5.0));
        assert!(StoreOptions::from_json(&json!({"index": {"dims": 2, "embed": "cohere:x"}}), None).is_err());
        assert!(StoreOptions::from_json(&json!({"index": {"dims": 2, "embed": "openai:text-embedding-3-small"}}), None).is_ok());
        let c = CheckpointerOptions::from_json(&json!({"ttl": {"strategy": "keep_latest", "default_ttl": 60, "sweep_interval_minutes": 2}})).unwrap();
        assert_eq!(c.default_ttl.unwrap().strategy, "keep_latest");
        assert_eq!(c.sweep_interval, Some(Duration::from_secs(120)));
        assert!(CheckpointerOptions::from_json(&json!({"backend": "mongo"})).is_err());
        assert!(CheckpointerOptions::from_json(&json!({"backend": "custom"})).is_err());
        assert!(CheckpointerOptions::from_json(&json!({"backend": "custom", "path": "./c:saver"})).is_ok());
        assert!(CheckpointerOptions::from_json(&json!({"serde": {"allowed_json_modules": [["my_agent", "T"]], "pickle_fallback": false}})).is_ok());
        assert!(CheckpointerOptions::from_json(&json!({"serde": {"allowed_json_modules": "x"}})).is_err());
    }
}
