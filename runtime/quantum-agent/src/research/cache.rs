//! Host-owned CVE and KEV caches. The CVE file retains Python's JSON layout.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::cve::Exploitability;

pub const CACHE_TTL_SECONDS: f64 = 24.0 * 60.0 * 60.0;
pub const MAX_CACHE_ENTRIES: usize = 2048;

#[derive(Clone, Debug)]
struct CveEntry {
    value: Exploitability,
    inserted_at: f64,
    used_at: f64,
}

#[derive(Clone, Debug)]
pub struct CveCache {
    path: Option<PathBuf>,
    entries: IndexMap<String, CveEntry>,
}

impl CveCache {
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut cache = Self {
            path,
            entries: IndexMap::new(),
        };
        let Some(path) = cache.path.as_deref() else {
            return cache;
        };
        let Some(data) = read_json(path) else {
            return cache;
        };
        let Some(raw) = data.as_object() else {
            return cache;
        };
        // serde_json's map is sorted by key. Restore the original LRU order
        // from Python's persisted `_lru` stamps before bounding the cache.
        let mut entries = Vec::new();
        for (key, raw_entry) in raw {
            let Some(inserted_at) = raw_entry["_ts"].as_f64().filter(|v| v.is_finite()) else {
                continue;
            };
            let used_at = raw_entry["_lru"]
                .as_f64()
                .filter(|v| v.is_finite())
                .unwrap_or(inserted_at);
            let Ok(value) = serde_json::from_value::<Exploitability>(raw_entry["value"].clone())
            else {
                continue;
            };
            entries.push((
                key.clone(),
                CveEntry {
                    value,
                    inserted_at,
                    used_at,
                },
            ));
        }
        entries.sort_by(|left, right| left.1.used_at.total_cmp(&right.1.used_at));
        for (key, entry) in entries.into_iter().rev().take(MAX_CACHE_ENTRIES).rev() {
            cache.entries.insert(key, entry);
        }
        cache
    }

    pub fn fresh(&mut self, key: &str, now: f64) -> Option<Exploitability> {
        let entry = self.entries.get(key)?;
        if now - entry.inserted_at > CACHE_TTL_SECONDS {
            return None;
        }
        let mut entry = self.entries.shift_remove(key)?;
        entry.used_at = now;
        let value = entry.value.clone();
        self.entries.insert(key.to_owned(), entry);
        Some(value)
    }

    pub fn stale(&self, key: &str) -> Option<Exploitability> {
        self.entries.get(key).map(|entry| entry.value.clone())
    }

    pub fn insert(&mut self, key: String, value: Exploitability, now: f64) {
        self.entries.shift_remove(&key);
        self.entries.insert(
            key,
            CveEntry {
                value,
                inserted_at: now,
                used_at: now,
            },
        );
        while self.entries.len() > MAX_CACHE_ENTRIES {
            self.entries.shift_remove_index(0);
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        let raw: IndexMap<_, _> = self
            .entries
            .iter()
            .map(|(key, entry)| {
                (
                    key,
                    json!({"value": entry.value.to_dict(), "_ts": entry.inserted_at, "_lru": entry.used_at}),
                )
            })
            .collect();
        atomic_json(path, &raw)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct KevCache {
    #[serde(rename = "_ts")]
    fetched_at: f64,
    ids: Vec<String>,
}

impl KevCache {
    pub fn load(path: &Path) -> Option<Self> {
        let value = read_json(path)?;
        let snapshot: Self = serde_json::from_value(value).ok()?;
        (!snapshot.ids.is_empty()).then(|| Self::new(snapshot.ids, snapshot.fetched_at))
    }

    pub fn new(mut ids: Vec<String>, fetched_at: f64) -> Self {
        ids.sort();
        ids.dedup();
        Self { fetched_at, ids }
    }

    pub fn fresh(&self, now: f64) -> bool {
        now - self.fetched_at <= CACHE_TTL_SECONDS
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids
            .binary_search_by(|candidate| candidate.as_str().cmp(id))
            .is_ok()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        atomic_json(path, self)
    }

    pub fn size(&self) -> usize {
        self.ids.len()
    }
}

fn read_json(path: &Path) -> Option<Value> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("cache path has no parent"))?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let written = serde_json::to_writer(&mut file, value)
        .map_err(io::Error::other)
        .and_then(|()| file.flush());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub fn kev_ids(data: &Value) -> Option<Vec<String>> {
    let rows = data.get("vulnerabilities")?.as_array()?;
    let ids: Vec<_> = rows
        .iter()
        .filter_map(|row| row.get("cveID")?.as_str())
        .map(str::to_ascii_uppercase)
        .collect();
    (!ids.is_empty()).then_some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_cache_shape_round_trips_and_lru_is_bounded() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("cve.json");
        let mut cache = CveCache::load(Some(path.clone()));
        let mut record = Exploitability::new("CVE-2024-1234");
        record.cvss = Some(8.0);
        record.fetched_at = 50.0;
        cache.insert("cve:CVE-2024-1234".into(), record, 100.0);
        cache.save().unwrap();
        let raw = read_json(&path).unwrap();
        assert_eq!(raw["cve:CVE-2024-1234"]["value"]["score"], 8.0);
        assert_eq!(raw["cve:CVE-2024-1234"]["_ts"], 100.0);
        let mut reopened = CveCache::load(Some(path));
        assert_eq!(
            reopened.fresh("cve:CVE-2024-1234", 101.0).unwrap().cvss,
            Some(8.0)
        );
        assert!(
            reopened
                .fresh("cve:CVE-2024-1234", 100.0 + CACHE_TTL_SECONDS + 1.0)
                .is_none()
        );
        assert_eq!(reopened.stale("cve:CVE-2024-1234").unwrap().cvss, Some(8.0));
        for index in 0..=MAX_CACHE_ENTRIES {
            reopened.insert(
                format!("cve:CVE-2099-{index:04}"),
                Exploitability::new("unused"),
                index as f64,
            );
        }
        assert!(reopened.stale("cve:CVE-2024-1234").is_none());
        assert_eq!(reopened.entries.len(), MAX_CACHE_ENTRIES);
    }

    #[test]
    fn corrupt_cache_is_empty_and_kev_cache_survives_reopen() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bad.json");
        fs::write(&path, b"{broken").unwrap();
        assert!(
            CveCache::load(Some(path))
                .stale("cve:CVE-2024-1234")
                .is_none()
        );
        let kev_path = root.path().join("kev.json");
        let kev = KevCache::new(vec!["CVE-2024-2222".into(), "CVE-2024-1111".into()], 100.0);
        kev.save(&kev_path).unwrap();
        let reopened = KevCache::load(&kev_path).unwrap();
        assert!(reopened.contains("CVE-2024-2222"));
        assert!(reopened.fresh(101.0));
        assert!(!reopened.fresh(100.0 + CACHE_TTL_SECONDS + 1.0));
        assert_eq!(reopened.size(), 2);
    }

    #[test]
    fn kev_feed_extracts_ids() {
        let data = json!({"vulnerabilities":[{"cveID":"CVE-2024-1234"},{"cveID":"CVE-2024-5678"}]});
        assert_eq!(
            kev_ids(&data),
            Some(vec!["CVE-2024-1234".into(), "CVE-2024-5678".into()])
        );
        assert_eq!(kev_ids(&json!({"vulnerabilities":[]})), None);
    }
}
