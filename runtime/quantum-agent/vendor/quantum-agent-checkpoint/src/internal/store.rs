//! Long-term memory store (`langgraph/store`): items under hierarchical namespaces, with
//! metadata filters, optional embedding search over chosen fields, and TTLs.
//!
//! A store runs batches of [`Op`]s (`BaseStore.batch`); the convenience methods
//! ([`Store::get`], [`Store::put`], [`Store::search`], …) build one-op batches and validate
//! namespaces as upstream's `BaseStore` methods do.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::pycompat::py_str_repr;
use crate::value::*;
use crate::BoxFuture;
use crate::BoxFut;

pub mod memory;
pub use memory::InMemoryStore;

/// A stored item.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub namespace: Vec<String>,
    pub key: String,
    pub value: Map<String, Value>,
    /// ISO 8601 (UTC).
    pub created_at: String,
    pub updated_at: String,
}

/// A search result: an item and its similarity score (when the search used a query).
#[derive(Clone, Debug, PartialEq)]
pub struct SearchItem {
    pub item: Item,
    pub score: Option<f64>,
}

/// `MatchCondition`: a namespace prefix or suffix pattern (`*` matches one label).
#[derive(Clone, Debug, PartialEq)]
pub struct MatchCondition {
    pub suffix: bool,
    pub path: Vec<String>,
}

/// Which fields of a put value to embed (`PutOp.index`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum IndexSpec {
    /// The store's configured fields.
    #[default]
    Default,
    /// Do not embed this item.
    Off,
    /// These paths.
    Fields(Vec<String>),
}

/// A store operation.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Get {
        namespace: Vec<String>,
        key: String,
        refresh_ttl: bool,
    },
    Search {
        namespace_prefix: Vec<String>,
        filter: Option<Map<String, Value>>,
        limit: i64,
        offset: i64,
        query: Option<String>,
        refresh_ttl: bool,
    },
    ListNamespaces {
        match_conditions: Vec<MatchCondition>,
        max_depth: Option<usize>,
        limit: i64,
        offset: i64,
    },
    /// `value: None` deletes.
    Put {
        namespace: Vec<String>,
        key: String,
        value: Option<Map<String, Value>>,
        index: IndexSpec,
        ttl: Option<f64>,
    },
}

/// What an op returns.
#[derive(Clone, Debug, PartialEq)]
pub enum OpResult {
    Item(Option<Item>),
    Items(Vec<SearchItem>),
    Namespaces(Vec<Vec<String>>),
    None,
}

/// An embedding model (`Embeddings`): documents in one call, queries one at a time.
pub trait Embeddings: Send + Sync {
    fn embed_documents(&self, texts: Vec<String>) -> BoxFut<Result<Vec<Vec<f32>>, Error>>;
    fn embed_query(&self, text: String) -> BoxFut<Result<Vec<f32>, Error>>;
}

/// `IndexConfig`: what to embed and how.
#[derive(Clone)]
pub struct IndexConfig {
    pub dims: usize,
    pub embed: Arc<dyn Embeddings>,
    /// Paths to embed (`"$"`: the whole value); default `["$"]`. Read by the in-memory and
    /// Postgres stores (upstream `IndexConfig.fields`).
    pub fields: Option<Vec<String>>,
    /// Paths the SQLite store embeds: upstream's `SqliteStore` reads `text_fields` (default
    /// `["$"]`) and ignores `fields` (UPSTREAM-FINDINGS.md #14).
    pub text_fields: Option<Vec<String>>,
}

/// `TTLConfig`.
#[derive(Clone, Debug, Default)]
pub struct TtlConfig {
    /// Refresh an item's TTL when it is read (default true).
    pub refresh_on_read: Option<bool>,
    /// Minutes an item lives when a put names no TTL.
    pub default_ttl: Option<f64>,
    /// Minutes between sweeps of expired items.
    pub sweep_interval_minutes: Option<f64>,
}

/// `InvalidNamespaceError` (a `ValueError`).
fn invalid(msg: String) -> Error {
    Error::new("InvalidNamespaceError", msg)
}

fn tuple_repr(ns: &[String]) -> String {
    let parts: Vec<String> = ns.iter().map(|s| py_str_repr(s)).collect();
    if parts.len() == 1 { format!("({},)", parts[0]) } else { format!("({})", parts.join(", ")) }
}

/// `_validate_namespace_labels`.
pub fn validate_labels(ns: &[String]) -> Result<(), Error> {
    for label in ns {
        if label.contains('.') {
            return Err(invalid(format!(
                "Invalid namespace label '{label}' found in {}. Namespace labels cannot contain periods ('.').",
                tuple_repr(ns)
            )));
        } else if label.contains('\u{0}') {
            return Err(invalid(format!(
                "Invalid namespace label '{label}' found in {}. Namespace labels cannot contain NUL bytes ('\\\\x00').",
                tuple_repr(ns)
            )));
        } else if label.is_empty() {
            return Err(invalid(format!("Namespace labels cannot be empty strings. Got {label} in {}", tuple_repr(ns))));
        }
    }
    Ok(())
}

/// `_validate_namespace`: labels, non-empty, no "langgraph" root.
pub fn validate_namespace(ns: &[String]) -> Result<(), Error> {
    if ns.is_empty() {
        return Err(invalid("Namespace cannot be empty.".into()));
    }
    validate_labels(ns)?;
    if ns[0] == "langgraph" {
        return Err(invalid(format!("Root label for namespace cannot be \"langgraph\". Got: {}", tuple_repr(ns))));
    }
    Ok(())
}

/// `validate_op_namespace`.
pub fn validate_op(op: &Op) -> Result<(), Error> {
    match op {
        Op::Get { namespace, .. } | Op::Put { namespace, .. } => validate_labels(namespace),
        Op::Search { namespace_prefix, .. } => validate_labels(namespace_prefix),
        Op::ListNamespaces { match_conditions, .. } => {
            for c in match_conditions {
                // a `*` wildcard is allowed in conditions
                let labels: Vec<String> = c.path.iter().filter(|l| *l != "*").cloned().collect();
                validate_labels(&labels)?;
            }
            Ok(())
        }
    }
}

// ------------------------------------------------------------------------------ text paths

/// `tokenize_path`: `a.b[0].{c,d}` → `["a", "b", "[0]", "{c,d}"]`.
pub fn tokenize_path(path: &str) -> Vec<String> {
    let chars: Vec<char> = path.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '[' || c == '{' {
            let (open, close) = if c == '[' { ('[', ']') } else { ('{', '}') };
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            let mut depth = 1;
            let mut tok = String::from(open);
            i += 1;
            while i < chars.len() && depth > 0 {
                if chars[i] == open {
                    depth += 1;
                } else if chars[i] == close {
                    depth -= 1;
                }
                tok.push(chars[i]);
                i += 1;
            }
            tokens.push(tok);
            continue;
        } else if c == '.' {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
        i += 1;
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Python `json.dumps(obj, sort_keys=True, ensure_ascii=False)`.
pub fn py_json(v: &Value) -> String {
    let mut out = String::new();
    fn go(v: &Value, out: &mut String) {
        match v {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => out.push_str(&py_num(n)),
            Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    go(x, out);
                }
                out.push(']');
            }
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&serde_json::to_string(k).unwrap_or_default());
                    out.push_str(": ");
                    go(&m[k], out);
                }
                out.push('}');
            }
        }
    }
    go(v, &mut out);
    out
}

/// Python `str()`/`repr()` of a JSON number.
fn py_num(n: &serde_json::Number) -> String {
    if n.is_f64() {
        let f = n.as_f64().unwrap_or(0.0);
        let s = format!("{f:?}");
        if s.contains('e') || s.contains('.') || s.contains("inf") || s.contains("NaN") { s } else { format!("{s}.0") }
    } else {
        n.to_string()
    }
}

fn py_scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(py_num(n)),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        _ => None,
    }
}

/// `get_text_at_path`: the texts a path selects in a value.
pub fn get_text_at_path(obj: &Value, tokens: &[String]) -> Vec<String> {
    fn extract(obj: &Value, tokens: &[String], pos: usize, out: &mut Vec<String>) {
        if pos >= tokens.len() {
            match obj {
                Value::Null => {}
                Value::Array(_) | Value::Object(_) => out.push(py_json(obj)),
                other => out.extend(py_scalar(other)),
            }
            return;
        }
        let token = &tokens[pos];
        if token.starts_with('[') && token.ends_with(']') {
            let Value::Array(a) = obj else { return };
            let index = &token[1..token.len() - 1];
            if index == "*" {
                for x in a {
                    extract(x, tokens, pos + 1, out);
                }
            } else if let Ok(mut idx) = index.parse::<i64>() {
                if idx < 0 {
                    idx += a.len() as i64;
                }
                if idx >= 0 && (idx as usize) < a.len() {
                    extract(&a[idx as usize], tokens, pos + 1, out);
                }
            }
        } else if token.starts_with('{') && token.ends_with('}') {
            let Value::Object(_) = obj else { return };
            for field in token[1..token.len() - 1].split(',').map(str::trim) {
                let nested = tokenize_path(field);
                if nested.is_empty() {
                    continue;
                }
                let mut cur = Some(obj);
                for t in &nested {
                    cur = cur.and_then(|c| c.as_object()).and_then(|m| m.get(t));
                }
                match cur {
                    Some(Value::Null) | None => {}
                    Some(v @ (Value::Array(_) | Value::Object(_))) => out.push(py_json(v)),
                    Some(v) => out.extend(py_scalar(v)),
                }
            }
        } else if token == "*" {
            match obj {
                Value::Object(m) => {
                    for x in m.values() {
                        extract(x, tokens, pos + 1, out);
                    }
                }
                Value::Array(a) => {
                    for x in a {
                        extract(x, tokens, pos + 1, out);
                    }
                }
                _ => {}
            }
        } else if let Some(x) = obj.as_object().and_then(|m| m.get(token)) {
            extract(x, tokens, pos + 1, out);
        }
    }
    if tokens.is_empty() {
        return vec![py_json(obj)];
    }
    let mut out = Vec::new();
    extract(obj, tokens, 0, &mut out);
    out
}

/// The texts to embed for one put: (text, field path label).
pub(crate) fn texts_to_embed(value: &Map<String, Value>, fields: &[String]) -> Vec<(String, String)> {
    let obj = Value::Object(value.clone());
    let mut out = Vec::new();
    for path in fields {
        let texts = if path == "$" { vec![py_json(&obj)] } else { get_text_at_path(&obj, &tokenize_path(path)) };
        if texts.len() > 1 {
            for (i, t) in texts.into_iter().enumerate() {
                out.push((t, format!("{path}.{i}")));
            }
        } else if let Some(t) = texts.into_iter().next() {
            out.push((t, path.clone()));
        }
    }
    out
}

// ------------------------------------------------------------------------------ filters

/// `_compare_values`: JSONB-like containment with `$` operators.
pub fn compare_values(item: Option<&Value>, filter: &Value) -> Result<bool, Error> {
    match filter {
        Value::Object(f) => {
            if f.keys().any(|k| k.starts_with('$')) {
                for (op, v) in f {
                    if !apply_operator(item, op, v)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            let Some(Value::Object(m)) = item else { return Ok(false);
            };
            for (k, v) in f {
                if !compare_values(m.get(k), v)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Value::Array(fa) => {
            let Some(Value::Array(ia)) = item else { return Ok(false);
            };
            if ia.len() != fa.len() {
                return Ok(false);
            }
            for (i, f) in ia.iter().zip(fa) {
                if !compare_values(Some(i), f)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        other => Ok(py_eq(item.unwrap_or(&Value::Null), other)),
    }
}

/// Python `==` on JSON values (`1 == 1.0`).
fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        (Value::Bool(x), Value::Number(y)) | (Value::Number(y), Value::Bool(x)) => {
            y.as_f64() == Some(*x as i64 as f64)
        }
        _ => a == b,
    }
}

fn py_float(v: Option<&Value>) -> Result<f64, Error> {
    match v {
        Some(Value::Number(n)) => Ok(n.as_f64().unwrap_or(0.0)),
        Some(Value::Bool(b)) => Ok(*b as i64 as f64),
        Some(Value::String(s)) => s.trim().parse().map_err(|_| {
            Error::new("ValueError", format!("could not convert string to float: '{s}'"))
        }),
        Some(Value::Null) | None => Err(Error::new("TypeError", "float() argument must be a string or a real number, not 'NoneType'")),
        Some(_) => Err(Error::new("TypeError", "float() argument must be a string or a real number")),
    }
}

/// `_apply_operator`.
fn apply_operator(value: Option<&Value>, op: &str, arg: &Value) -> Result<bool, Error> {
    let v = value.unwrap_or(&Value::Null);
    Ok(match op {
        "$eq" => py_eq(v, arg),
        "$ne" => !py_eq(v, arg),
        "$gt" => py_float(value)? > py_float(Some(arg))?,
        "$gte" => py_float(value)? >= py_float(Some(arg))?,
        "$lt" => py_float(value)? < py_float(Some(arg))?,
        "$lte" => py_float(value)? <= py_float(Some(arg))?,
        other => {
            return Err(Error::new("ValueError", format!("Unsupported operator: {other}")));
        }
    })
}

/// `_does_match`.
pub fn does_match(c: &MatchCondition, ns: &[String]) -> bool {
    if ns.len() < c.path.len() {
        return false;
    }
    let pairs: Box<dyn Iterator<Item = (&String, &String)>> =
        if c.suffix { Box::new(ns.iter().rev().zip(c.path.iter().rev())) } else { Box::new(ns.iter().zip(c.path.iter())) };
    for (k, p) in pairs {
        if p != "*" && k != p {
            return false;
        }
    }
    true
}

/// Cosine similarity of `x` with each row (0 for a zero row).
pub fn cosine(x: &[f32], rows: &[&[f32]]) -> Vec<f64> {
    let nx = x.iter().map(|a| (*a as f64) * (*a as f64)).sum::<f64>().sqrt();
    rows.iter()
        .map(|y| {
            let ny = y.iter().map(|a| (*a as f64) * (*a as f64)).sum::<f64>().sqrt();
            if nx == 0.0 || ny == 0.0 {
                return 0.0;
            }
            let dot: f64 = x.iter().zip(y.iter()).map(|(a, b)| *a as f64 * *b as f64).sum();
            dot / (nx * ny)
        })
        .collect()
}

// ------------------------------------------------------------------------------ store

/// A value transform at rest (e.g. LangGraph Server's at-rest encryption): a store with a codec
/// indexes and filters the plaintext and keeps `encode(value)`; reads `decode` before returning.
/// Errors are reported as `ValueError`.
pub trait StoreValueCodec: Send + Sync {
    /// The value as stored, after its index text was extracted and embedded.
    fn encode(
        &self,
        namespace: &[String],
        key: &str,
        value: Map<String, Value>,
    ) -> Result<Map<String, Value>, String>;
    /// The stored value as returned by get / search / batch.
    fn decode(
        &self,
        namespace: &[String],
        key: &str,
        value: Map<String, Value>,
    ) -> Result<Map<String, Value>, String>;
}

/// A store handle: the in-memory store, a backend crate's store (`SqliteStore`,
/// `PostgresStore`) or a user store. Cloning shares the store.
#[derive(Clone)]
pub struct Store(Arc<dyn BaseStore>);

/// The store contract (`langgraph.store.base.BaseStore`): `batch(ops)` answers every op in
/// order (reads first, then writes, as upstream's stores do); `get`, `put`, `delete`, `search`
/// and `list_namespaces` are built on it (with upstream's validation) by [`Store`].
pub trait BaseStore: Send + Sync + 'static {
    /// `batch(ops)` / `abatch(ops)`.
    fn batch<'a>(&'a self, ops: Vec<Op>) -> BoxFuture<'a, Result<Vec<OpResult>, Error>>;
}

impl BaseStore for InMemoryStore {
    fn batch<'a>(&'a self, ops: Vec<Op>) -> BoxFuture<'a, Result<Vec<OpResult>, Error>> {
        Box::pin(InMemoryStore::batch(self, ops))
    }
}

/// A user store written against [`BaseStore`]: it keeps its own operation log and serves the ops
/// from an in-memory store it owns (the reference example of the trait; it runs upstream's store
/// tests with `RUST_STORE_KIND=custom`).
pub struct ExampleStore {
    inner: Arc<InMemoryStore>,
    /// How many ops this store answered (what a user store might meter).
    pub ops: Arc<std::sync::atomic::AtomicUsize>,
}

impl ExampleStore {
    pub fn new(index: Option<IndexConfig>) -> Self {
        ExampleStore { inner: Arc::new(InMemoryStore::new(index)), ops: Default::default() }
    }
}

impl BaseStore for ExampleStore {
    fn batch<'a>(&'a self, ops: Vec<Op>) -> BoxFuture<'a, Result<Vec<OpResult>, Error>> {
        self.ops.fetch_add(ops.len(), std::sync::atomic::Ordering::Relaxed);
        let inner = self.inner.clone();
        Box::pin(async move { inner.batch(ops).await })
    }
}

impl Store {
    pub fn new(s: impl BaseStore) -> Self {
        Store(Arc::new(s))
    }

    /// A store the caller also holds (a user store, or a built-in one whose own methods the
    /// caller reaches).
    pub fn from_arc(s: Arc<dyn BaseStore>) -> Self {
        Store(s)
    }

    /// `InMemoryStore()` without an index.
    pub fn memory() -> Self {
        Store::new(InMemoryStore::new(None))
    }

    /// `batch(ops)`: one result per op, in order.
    pub async fn batch(&self, ops: Vec<Op>) -> Result<Vec<OpResult>, Error> {
        self.0.batch(ops).await
    }

    async fn one(&self, op: Op) -> Result<OpResult, Error> {
        Ok(self.batch(vec![op]).await?.into_iter().next().unwrap_or(OpResult::None))
    }

    /// `get(namespace, key)`.
    pub async fn get(&self, namespace: &[String], key: &str) -> Result<Option<Item>, Error> {
        validate_labels(namespace)?;
        match self.one(Op::Get { namespace: namespace.to_vec(), key: key.into(), refresh_ttl: true }).await? {
            OpResult::Item(i) => Ok(i),
            _ => Ok(None),
        }
    }

    /// `put(namespace, key, value, index=…, ttl=…)`.
    pub async fn put(&self, namespace: &[String], key: &str, value: Map<String, Value>, index: IndexSpec, ttl: Option<f64>) -> Result<(), Error> {
        validate_namespace(namespace)?;
        self.one(Op::Put { namespace: namespace.to_vec(), key: key.into(), value: Some(value), index, ttl }).await?;
        Ok(())
    }

    /// `delete(namespace, key)`.
    pub async fn delete(&self, namespace: &[String], key: &str) -> Result<(), Error> {
        self.one(Op::Put { namespace: namespace.to_vec(), key: key.into(), value: None, index: IndexSpec::Default, ttl: None }).await?;
        Ok(())
    }

    /// `search(namespace_prefix, query=…, filter=…, limit=10, offset=0)`.
    pub async fn search(
        &self,
        namespace_prefix: &[String],
        query: Option<&str>,
        filter: Option<Map<String, Value>>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<SearchItem>, Error> {
        validate_labels(namespace_prefix)?;
        let op = Op::Search {
            namespace_prefix: namespace_prefix.to_vec(),
            filter,
            limit,
            offset,
            query: query.map(String::from),
            refresh_ttl: true,
        };
        match self.one(op).await? {
            OpResult::Items(i) => Ok(i),
            _ => Ok(Vec::new()),
        }
    }

    /// `list_namespaces(prefix=…, suffix=…, max_depth=…, limit=100, offset=0)`.
    pub async fn list_namespaces(
        &self,
        prefix: Option<Vec<String>>,
        suffix: Option<Vec<String>>,
        max_depth: Option<usize>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Vec<String>>, Error> {
        let mut conds = Vec::new();
        if let Some(p) = prefix {
            conds.push(MatchCondition { suffix: false, path: p });
        }
        if let Some(s) = suffix {
            conds.push(MatchCondition { suffix: true, path: s });
        }
        let op = Op::ListNamespaces { match_conditions: conds, max_depth, limit, offset };
        validate_op(&op)?;
        match self.one(op).await? {
            OpResult::Namespaces(n) => Ok(n),
            _ => Ok(Vec::new()),
        }
    }
}
