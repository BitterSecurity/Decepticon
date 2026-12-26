//! `InMemoryStore` (`store/memory`): items per namespace (insertion order), and per item the
//! embeddings of its indexed fields.

use std::collections::HashMap;
use std::sync::RwLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::*;

type Vectors = HashMap<Vec<String>, HashMap<String, IndexMap<String, Vec<f32>>>>;

#[derive(Default)]
struct Inner {
    data: IndexMap<Vec<String>, IndexMap<String, Stored>>,
    vectors: Vectors,
}

/// A stored item without what its place in `data` already says: the namespace and the key are
/// the two maps' keys, and a put sets `created_at` and `updated_at` to the same instant (as
/// upstream's `_apply_put_ops`). The [`Item`] is assembled when read — reads copied the whole
/// item anyway; storing it whole kept a namespace, a key and a timestamp copy per item
/// (~300 bytes of heap per stored item: ST-memory minor faults).
struct Stored {
    value: Map<String, Value>,
    at: String,
}

impl Stored {
    fn item(&self, namespace: &[String], key: &str) -> Item {
        Item { namespace: namespace.to_vec(), key: key.to_string(), value: self.value.clone(), created_at: self.at.clone(), updated_at: self.at.clone() }
    }
}

#[derive(Default)]
pub struct InMemoryStore {
    inner: RwLock<Inner>,
    index: Option<IndexConfig>,
}

/// One search's candidates: (namespace, key), read again when ranked (only the results are
/// copied out).
type Candidates = Vec<(Vec<String>, String)>;

impl InMemoryStore {
    pub fn new(index: Option<IndexConfig>) -> Self {
        InMemoryStore { inner: RwLock::new(Inner::default()), index }
    }

    fn fields(&self) -> Vec<String> {
        self.index.as_ref().and_then(|i| i.fields.clone()).unwrap_or_else(|| vec!["$".into()])
    }

    /// `_filter_items`: the namespace prefix's items passing the filter (stop early when
    /// nothing reorders them).
    fn filter_items<'a>(&self, g: &'a Inner, prefix: &[String], filter: &Option<Map<String, Value>>, limit: i64, offset: i64, query: bool) -> Result<Vec<(&'a Vec<String>, &'a String, &'a Stored)>, Error> {
        let stop = (filter.as_ref().is_none_or(Map::is_empty) && !(query && self.index.is_some()) && offset.min(limit) >= 0)
            .then_some((offset + limit) as usize);
        let mut out = Vec::new();
        for (ns, items) in &g.data {
            if ns.len() < prefix.len() || ns[..prefix.len()] != *prefix {
                continue;
            }
            for (key, item) in items {
                if let Some(f) = filter.as_ref().filter(|f| !f.is_empty()) {
                    let mut keep = true;
                    for (k, fv) in f {
                        if !compare_values(item.value.get(k), fv)? {
                            keep = false;
                            break;
                        }
                    }
                    if !keep {
                        continue;
                    }
                }
                let _ = query;
                out.push((ns, key, item));
                if Some(out.len()) == stop {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    fn list_namespaces(&self, g: &Inner, conds: &[MatchCondition], max_depth: Option<usize>, limit: i64, offset: i64) -> Vec<Vec<String>> {
        let mut nss: Vec<Vec<String>> = g.data.keys().filter(|ns| conds.iter().all(|c| does_match(c, ns))).cloned().collect();
        if let Some(d) = max_depth {
            nss = nss.into_iter().map(|ns| ns.into_iter().take(d).collect()).collect();
            nss.sort();
            nss.dedup();
        } else {
            nss.sort();
        }
        py_slice(&nss, offset, offset + limit)
    }

    pub async fn batch(&self, ops: Vec<Op>) -> Result<Vec<OpResult>, Error> {
        // `_prepare_ops`: reads now, puts (last one per item wins) after
        let mut results: Vec<OpResult> = Vec::with_capacity(ops.len());
        let mut puts: IndexMap<(Vec<String>, String), (Option<Map<String, Value>>, IndexSpec)> = IndexMap::new();
        let mut searches: Vec<(usize, i64, i64, Option<String>, Candidates)> = Vec::new();
        {
            let g = self.inner.read().unwrap();
            for (i, op) in ops.into_iter().enumerate() {
                match op {
                    Op::Get { namespace, key, .. } => {
                        results.push(OpResult::Item(g.data.get(&namespace).and_then(|m| m.get(&key)).map(|s| s.item(&namespace, &key))));
                    }
                    Op::Search { namespace_prefix, filter, limit, offset, query, .. } => {
                        let c = self.filter_items(&g, &namespace_prefix, &filter, limit, offset, query.is_some())?;
                        if query.is_some() && self.index.is_some() {
                            // ranked after the query is embedded
                            let c: Candidates = c.into_iter().map(|(n, k, _)| (n.clone(), k.clone())).collect();
                            searches.push((i, limit, offset, query, c));
                            results.push(OpResult::None);
                        } else {
                            // no scores: the page now, copying only its items
                            let idx: Vec<usize> = (0..c.len()).collect();
                            let page = py_slice(&idx, offset, offset + limit);
                            results.push(OpResult::Items(
                                page.into_iter().map(|j| SearchItem { item: c[j].2.item(c[j].0, c[j].1), score: None }).collect(),
                            ));
                        }
                    }
                    Op::ListNamespaces { match_conditions, max_depth, limit, offset } => {
                        results.push(OpResult::Namespaces(self.list_namespaces(&g, &match_conditions, max_depth, limit, offset)));
                    }
                    Op::Put { namespace, key, value, index, .. } => {
                        puts.shift_remove(&(namespace.clone(), key.clone()));
                        puts.insert((namespace, key), (value, index));
                        results.push(OpResult::None);
                    }
                }
            }
        }
        // `_embed_search_queries`
        let mut query_vecs: HashMap<String, Vec<f32>> = HashMap::new();
        if let Some(ix) = &self.index {
            let mut queries: Vec<&String> = searches.iter().filter_map(|s| s.3.as_ref()).collect();
            queries.sort();
            queries.dedup();
            for q in queries {
                let v = ix.embed.embed_query(q.clone()).await?;
                query_vecs.insert(q.clone(), v);
            }
        }
        if !searches.is_empty() {
            let g = self.inner.read().unwrap();
            for (i, limit, offset, query, candidates) in searches {
                results[i] = OpResult::Items(rank(&g, &candidates, query.as_ref().and_then(|q| query_vecs.get(q)), limit, offset));
            }
        }
        // `_extract_texts` + embed
        let mut to_embed: IndexMap<String, Vec<(Vec<String>, String, String)>> = IndexMap::new();
        if self.index.is_some() {
            let default_fields = self.fields();
            for ((ns, key), (value, index)) in &puts {
                let Some(value) = value else { continue };
                let fields = match index {
                    IndexSpec::Off => continue,
                    IndexSpec::Default => default_fields.clone(),
                    IndexSpec::Fields(f) => f.clone(),
                };
                for (text, path) in texts_to_embed(value, &fields) {
                    to_embed.entry(text).or_default().push((ns.clone(), key.clone(), path));
                }
            }
        }
        let mut new_vecs: Vec<(Vec<String>, String, String, Vec<f32>)> = Vec::new();
        if let (Some(ix), false) = (&self.index, to_embed.is_empty()) {
            let embeddings = ix.embed.embed_documents(to_embed.keys().cloned().collect()).await?;
            let targets: Vec<&(Vec<String>, String, String)> = to_embed.values().flatten().collect();
            // upstream zips one embedding per text with the flattened targets
            if targets.len() != embeddings.len() {
                return Err(Error::new(
                    "ValueError",
                    format!("Number of embeddings ({}) does not match number of indices ({})", embeddings.len(), targets.len()),
                ));
            }
            for (e, (ns, key, path)) in embeddings.into_iter().zip(targets) {
                new_vecs.push((ns.clone(), key.clone(), path.clone(), e));
            }
        }
        let mut g = self.inner.write().unwrap();
        for (ns, key, path, e) in new_vecs {
            g.vectors.entry(ns).or_default().entry(key).or_default().insert(path, e);
        }
        // `_apply_put_ops`
        let now = crate::time::utc_now_iso();
        for ((ns, key), (value, _)) in puts {
            match value {
                None => {
                    if let Some(m) = g.data.get_mut(&ns) {
                        m.shift_remove(&key);
                    }
                    if let Some(m) = g.vectors.get_mut(&ns) {
                        m.remove(&key);
                    }
                }
                Some(v) => {
                    g.data.entry(ns).or_default().insert(key, Stored { value: v, at: now.clone() });
                }
            }
        }
        Ok(results)
    }
}

/// Python slice `xs[a:b]` (negative bounds count from the end).
fn py_slice<T: Clone>(xs: &[T], a: i64, b: i64) -> Vec<T> {
    let n = xs.len() as i64;
    let clamp = |i: i64| if i < 0 { (n + i).max(0) } else { i.min(n) };
    let (a, b) = (clamp(a), clamp(b));
    if a >= b { Vec::new() } else { xs[a as usize..b as usize].to_vec() }
}

/// `_batch_search`: by score when there is a query vector (best field per item; items without
/// vectors after), else in order. Ranks on references; only the returned items are copied.
fn rank(g: &Inner, keys: &Candidates, query: Option<&Vec<f32>>, limit: i64, offset: i64) -> Vec<SearchItem> {
    // no query: the page in order; only its items are read and copied
    if query.is_none() {
        let idx: Vec<usize> = (0..keys.len()).collect();
        return py_slice(&idx, offset, offset + limit)
            .into_iter()
            .filter_map(|i| g.data.get(&keys[i].0)?.get(&keys[i].1).map(|s| s.item(&keys[i].0, &keys[i].1)))
            .map(|item| SearchItem { item, score: None })
            .collect();
    }
    let candidates: Vec<((&Vec<String>, &String, &Stored), Vec<&[f32]>)> = keys
        .iter()
        .filter_map(|(ns, key)| {
            let item = (ns, key, g.data.get(ns)?.get(key)?);
            let vecs = match query {
                Some(_) => g.vectors.get(ns).and_then(|m| m.get(key)).map(|v| v.values().map(Vec::as_slice).collect()).unwrap_or_default(),
                None => Vec::new(),
            };
            Some((item, vecs))
        })
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let Some(q) = query else {
        let idx: Vec<usize> = (0..candidates.len()).collect();
        return py_slice(&idx, offset, offset + limit).into_iter().map(|i| SearchItem { item: candidates[i].0.2.item(candidates[i].0.0, candidates[i].0.1), score: None }).collect();
    };
    let mut flat: Vec<(usize, &[f32])> = Vec::new();
    let mut scoreless: Vec<usize> = Vec::new();
    for (i, (_, vecs)) in candidates.iter().enumerate() {
        for v in vecs {
            flat.push((i, v));
        }
        if vecs.is_empty() {
            scoreless.push(i);
        }
    }
    let rows: Vec<&[f32]> = flat.iter().map(|(_, v)| *v).collect();
    let scores = cosine(q, &rows);
    let mut order: Vec<(f64, usize)> = scores.into_iter().zip(flat.iter().map(|(i, _)| *i)).collect();
    // `sorted(..., reverse=True)` is stable: equal scores keep their order
    order.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut kept: Vec<(Option<f64>, usize)> = Vec::new();
    for (score, i) in order {
        if !seen.insert(i) {
            continue;
        }
        let ix = seen.len() as i64 - 1;
        if ix >= offset + limit {
            break;
        }
        if ix < offset {
            continue;
        }
        kept.push((Some(score), i));
    }
    if !scoreless.is_empty() && (kept.len() as i64) < limit {
        let room = (limit - kept.len() as i64).max(0) as usize;
        kept.extend(scoreless.into_iter().take(room).map(|i| (None, i)));
    }
    kept.into_iter().map(|(score, i)| SearchItem { item: candidates[i].0.2.item(candidates[i].0.0, candidates[i].0.1), score }).collect()
}
