//! Per-host route learning persisted in a JSON file.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, SecondsFormat, Timelike, Utc};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::url_parts::{UrlParts, normalized_urlsplit_input};

const EVICT_AFTER_FAILS: u64 = 2;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

type StoreData = IndexMap<String, Value>;

pub struct LearningStore {
    path: PathBuf,
    ttl_days: i64,
    max_entries: usize,
}

impl LearningStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_limits(path, 30, 500)
    }

    pub fn with_limits(path: impl Into<PathBuf>, ttl_days: i64, max_entries: usize) -> Self {
        Self {
            path: path.into(),
            ttl_days,
            max_entries,
        }
    }

    pub fn lookup(&self, url: &str, device_class: &str) -> Option<Map<String, Value>> {
        self.lookup_at(url, device_class, Utc::now())
    }

    pub fn lookup_at(
        &self,
        url: &str,
        device_class: &str,
        now: DateTime<Utc>,
    ) -> Option<Map<String, Value>> {
        self.load_at(now)
            .get(&key_for(url, device_class))?
            .get("route")?
            .as_object()
            .cloned()
    }

    pub fn record_success(&self, url: &str, device_class: &str, route: Map<String, Value>) {
        self.record_success_at(url, device_class, route, Utc::now());
    }

    pub fn record_success_at(
        &self,
        url: &str,
        device_class: &str,
        route: Map<String, Value>,
        now: DateTime<Utc>,
    ) {
        let mut data = self.load_at(now);
        let key = key_for(url, device_class);
        let old = data.get(&key);
        let wins = if old
            .and_then(|entry| entry.get("route"))
            .and_then(Value::as_object)
            == Some(&route)
        {
            old.and_then(|entry| entry.get("wins"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .saturating_add(1)
        } else {
            1
        };
        let timestamp = timestamp(now);
        data.insert(
            key,
            json!({
                "route": route,
                "wins": wins,
                "consecutive_fails": 0,
                "last_used": timestamp,
                "last_success": timestamp,
            }),
        );
        self.save(&self.prune(data, now));
    }

    pub fn record_failure(&self, url: &str, device_class: &str, penalize: bool) {
        self.record_failure_at(url, device_class, penalize, Utc::now());
    }

    pub fn record_failure_at(
        &self,
        url: &str,
        device_class: &str,
        penalize: bool,
        now: DateTime<Utc>,
    ) {
        let mut data = self.load_at(now);
        let key = key_for(url, device_class);
        let Some(entry) = data.get_mut(&key).and_then(Value::as_object_mut) else {
            return;
        };
        if penalize {
            let fails = entry
                .get("consecutive_fails")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .saturating_add(1);
            if fails >= EVICT_AFTER_FAILS {
                data.shift_remove(&key);
            } else {
                entry.insert("consecutive_fails".into(), json!(fails));
                entry.insert("last_used".into(), json!(timestamp(now)));
            }
        } else {
            entry.insert("last_used".into(), json!(timestamp(now)));
        }
        self.save(&self.prune(data, now));
    }

    fn load_at(&self, now: DateTime<Utc>) -> StoreData {
        let Ok(bytes) = fs::read(&self.path) else {
            return StoreData::new();
        };
        let Ok(data) = serde_json::from_slice::<StoreData>(&bytes) else {
            return StoreData::new();
        };
        self.prune(data, now)
    }

    fn prune(&self, mut data: StoreData, now: DateTime<Utc>) -> StoreData {
        let cutoff = now - Duration::days(self.ttl_days);
        data.retain(|_, entry| entry_time(entry).is_none_or(|last_used| last_used >= cutoff));
        if data.len() > self.max_entries {
            let mut ordered: Vec<_> = data.into_iter().collect();
            ordered.sort_by(|(_, left), (_, right)| {
                entry_time(right)
                    .unwrap_or(now)
                    .cmp(&entry_time(left).unwrap_or(now))
            });
            ordered.truncate(self.max_entries);
            data = ordered.into_iter().collect();
        }
        data
    }

    fn save(&self, data: &StoreData) {
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let sorted: BTreeMap<_, _> = data.iter().collect();
        let Ok(contents) = serde_json::to_vec_pretty(&sorted) else {
            return;
        };
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = temporary_path(&self.path, sequence);
        if fs::write(&temp, contents).is_err() {
            let _ = fs::remove_file(&temp);
            return;
        }
        if fs::rename(&temp, &self.path).is_err() {
            let _ = fs::remove_file(temp);
        }
    }
}

fn temporary_path(path: &Path, sequence: u64) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tmp.{}.{}", std::process::id(), sequence));
    PathBuf::from(name)
}

fn entry_time(entry: &Value) -> Option<DateTime<Utc>> {
    parse_time(entry.get("last_used")?.as_str()?)
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(value, format) {
            return Some(DateTime::from_naive_utc_and_offset(parsed, Utc));
        }
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|date| DateTime::from_naive_utc_and_offset(date, Utc))
}

fn timestamp(now: DateTime<Utc>) -> String {
    let micros = now.nanosecond() / 1_000;
    now.with_nanosecond(micros * 1_000)
        .expect("microsecond is in range")
        .to_rfc3339_opts(
            if micros == 0 {
                SecondsFormat::Secs
            } else {
                SecondsFormat::Micros
            },
            false,
        )
}

pub fn is_real_failure(stop_reason: &str) -> bool {
    matches!(stop_reason, "exhausted" | "challenge" | "blocked")
}

pub fn key_for(url: &str, device_class: &str) -> String {
    let normalized = normalized_urlsplit_input(url);
    let host = UrlParts::split(&normalized)
        .map(|parts| parts.authority().to_lowercase())
        .unwrap_or_default();
    let device = if device_class == "mobile" {
        "mobile"
    } else {
        "desktop"
    };
    format!("{host}::{device}")
}
