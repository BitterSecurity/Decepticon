//! Node result cache (`langgraph/cache/memory`; the node's `CachePolicy` is in the engine).
//!
//! A task whose node has a cache policy looks up its writes by (node, hash of its input) before
//! running; a hit skips the node and replays the writes, marked `cached` in `updates`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::value::*;

type Entry = (Vec<(String, CVal)>, Option<Instant>);

/// `BaseCache`: where nodes with a cache policy keep their writes, by (namespace, key). The
/// engine's namespace is one string (`__pregel_ns_writes:<node>`; upstream's tuple joined).
/// Upstream's `aget`/`aset`/`aclear` are the same calls here (the engine is async-only and
/// these are quick); a backend that fails behaves as a miss, as upstream's do.
pub trait BaseCache: Send + Sync {
    /// `get([(ns, key)])`: the cached writes, `None` when absent or expired.
    fn get(&self, ns: &str, key: &str) -> Option<Vec<(String, CVal)>>;
    /// `set({(ns, key): (writes, ttl)})`: `ttl` in seconds.
    fn set(&self, ns: &str, key: &str, writes: Vec<(String, CVal)>, ttl: Option<u64>);
    /// `clear(namespaces=None)`: every entry, or those of the given namespaces.
    fn clear(&self, namespaces: Option<&[String]>);
}

/// Writes as the bytes a persistent cache stores: msgpack of `[[channel, value], …]`
/// (upstream: `serde.dumps_typed(writes)`, encoding "msgpack").
pub fn encode_writes(writes: &[(String, CVal)]) -> Vec<u8> {
    let v = serde_json::Value::Array(writes.iter().map(|(c, x)| serde_json::json!([c, x.to_value()])).collect());
    crate::jsonplus::encode(&v)
}

/// The writes [`encode_writes`] stored; `None` for bytes of another shape.
pub fn decode_writes(bytes: &[u8]) -> Option<Vec<(String, CVal)>> {
    let v = crate::jsonplus::decode(bytes);
    v.as_array()?
        .iter()
        .map(|p| Some((p.get(0)?.as_str()?.to_string(), crate::json_to_cval(p.get(1)?))))
        .collect()
}

impl BaseCache for InMemoryCache {
    fn get(&self, ns: &str, key: &str) -> Option<Vec<(String, CVal)>> {
        InMemoryCache::get(self, ns, key)
    }
    fn set(&self, ns: &str, key: &str, writes: Vec<(String, CVal)>, ttl: Option<u64>) {
        InMemoryCache::set(self, ns, key, writes, ttl)
    }
    fn clear(&self, namespaces: Option<&[String]>) {
        InMemoryCache::clear(self, namespaces)
    }
}

/// `RedisCache(redis, prefix="langgraph:cache:")` (`langgraph.cache.redis`): one Redis key per
/// entry, `<prefix><ns>:<key>` holding `b"<encoding>:" + bytes`, `SETEX` for a TTL. Redis errors
/// count as misses (upstream swallows them).
#[cfg(feature = "redis")]
pub struct RedisCache {
    client: redis::Client,
    conn: Mutex<Option<redis::Connection>>,
    pub prefix: String,
}

#[cfg(feature = "redis")]
impl RedisCache {
    pub fn new(url: &str, prefix: &str) -> redis::RedisResult<Self> {
        Ok(RedisCache { client: redis::Client::open(url)?, conn: Mutex::new(None), prefix: prefix.to_string() })
    }

    fn key(&self, ns: &str, key: &str) -> String {
        if ns.is_empty() { format!("{}{key}", self.prefix) } else { format!("{}{ns}:{key}", self.prefix) }
    }

    fn with<T>(&self, f: impl FnOnce(&mut redis::Connection) -> redis::RedisResult<T>) -> Option<T> {
        let mut g = self.conn.lock().unwrap();
        if g.is_none() {
            *g = self.client.get_connection().ok();
        }
        let out = f(g.as_mut()?);
        if out.is_err() {
            *g = None;
        }
        out.ok()
    }
}

#[cfg(feature = "redis")]
impl BaseCache for RedisCache {
    fn get(&self, ns: &str, key: &str) -> Option<Vec<(String, CVal)>> {
        let k = self.key(ns, key);
        let raw: Option<Vec<u8>> = self.with(|c| redis::cmd("GET").arg(&k).query(c))?;
        let raw = raw?;
        let i = raw.iter().position(|b| *b == b':')?;
        decode_writes(&raw[i + 1..])
    }
    fn set(&self, ns: &str, key: &str, writes: Vec<(String, CVal)>, ttl: Option<u64>) {
        let k = self.key(ns, key);
        let mut v = b"msgpack:".to_vec();
        v.extend(encode_writes(&writes));
        let _: Option<()> = self.with(|c| match ttl {
            Some(t) => redis::cmd("SETEX").arg(&k).arg(t).arg(v).query(c),
            None => redis::cmd("SET").arg(&k).arg(v).query(c),
        });
    }
    fn clear(&self, namespaces: Option<&[String]>) {
        let patterns: Vec<String> = match namespaces {
            None => vec![format!("{}*", self.prefix)],
            Some(ns) => ns.iter().map(|n| if n.is_empty() { format!("{}*", self.prefix) } else { format!("{}{n}:*", self.prefix) }).collect(),
        };
        let _: Option<()> = self.with(|c| {
            for p in &patterns {
                let keys: Vec<String> = redis::cmd("KEYS").arg(p).query(c)?;
                if !keys.is_empty() {
                    redis::cmd("DEL").arg(keys).query::<()>(c)?;
                }
            }
            Ok(())
        });
    }
}

/// `InMemoryCache`: (namespace, key) -> writes, with optional expiry.
#[derive(Default)]
pub struct InMemoryCache {
    map: Mutex<HashMap<(String, String), Entry>>,
}

impl InMemoryCache {
    pub fn get(&self, ns: &str, key: &str) -> Option<Vec<(String, CVal)>> {
        let mut g = self.map.lock().unwrap();
        let k = (ns.to_string(), key.to_string());
        match g.get(&k) {
            Some((_, Some(exp))) if *exp <= Instant::now() => {
                g.remove(&k);
                None
            }
            Some((w, _)) => Some(w.clone()),
            None => None,
        }
    }

    pub fn set(&self, ns: &str, key: &str, writes: Vec<(String, CVal)>, ttl: Option<u64>) {
        let exp = ttl.map(|t| Instant::now() + Duration::from_secs(t));
        self.map
            .lock()
            .unwrap()
            .insert((ns.to_string(), key.to_string()), (writes, exp));
    }

    /// `clear_cache()`: drop every entry (or those of the given namespaces).
    pub fn clear(&self, namespaces: Option<&[String]>) {
        let mut g = self.map.lock().unwrap();
        match namespaces {
            None => g.clear(),
            Some(ns) => g.retain(|(n, _), _| !ns.contains(n)),
        }
    }
}
