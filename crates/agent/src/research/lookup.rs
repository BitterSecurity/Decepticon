//! Network-backed CVE intelligence lookup for the Exploit agent.

#[path = "bhce_status.rs"]
pub mod bhce_status;

#[path = "bhce_cypher.rs"]
pub mod bhce_cypher;

#[cfg(test)]
pub(super) static BHCE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use std::path::{Component, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use reqwest::header::HeaderValue;
use reqwest::{Client, Url};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::cache::{CveCache, KevCache, kev_ids};
use super::cve::{Exploitability, parse_epss, parse_nvd, rank_exploitability};
use crate::references::poc::lookup_poc;

static CVE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^CVE-[0-9]{4}-[0-9]{4,19}$").expect("CVE ID regex"));
static DEFAULT_SERVICE: LazyLock<Arc<CveService>> = LazyLock::new(|| {
    Arc::new(CveService::new(ServiceConfig::host()).expect("valid CVE service configuration"))
});

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn parse_ids(input: &str) -> Result<Vec<String>, String> {
    let ids: Vec<_> = input
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    if ids.is_empty() {
        return Err("no CVE IDs provided".into());
    }
    if ids.len() > 8 {
        return Err("provide at most 8 CVE IDs per lookup".into());
    }
    for id in &ids {
        if !CVE_ID.is_match(id) {
            return Err(format!("invalid CVE ID: {id}; expected CVE-YYYY-NNNN"));
        }
    }
    Ok(ids)
}

fn host_cache_path(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute()
        || path.starts_with("/workspace")
        || path.components().any(|part| part == Component::ParentDir)
    {
        return None;
    }
    let existing = path.ancestors().find(|ancestor| ancestor.exists())?;
    if existing.canonicalize().ok()?.starts_with("/workspace") {
        return None;
    }
    Some(path)
}

#[derive(Clone)]
struct Endpoints {
    nvd: Url,
    epss: Url,
    kev: Url,
}

impl Endpoints {
    fn official() -> Self {
        Self {
            nvd: Url::parse("https://services.nvd.nist.gov/rest/json/cves/2.0").unwrap(),
            epss: Url::parse("https://api.first.org/data/v1/epss").unwrap(),
            kev: Url::parse(
                "https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json",
            )
            .unwrap(),
        }
    }
}

/// Host-owned paths and fixed intelligence sources, never supplied by an agent.
pub struct ServiceConfig {
    cache_path: Option<PathBuf>,
    references_root: Option<PathBuf>,
    endpoints: Endpoints,
    nvd_api_key: Option<HeaderValue>,
    nvd_spacing: Duration,
    auxiliary_timeout: Duration,
}

impl ServiceConfig {
    pub fn host() -> Self {
        let cache_path = std::env::var_os("DECEPTICON_CVE_CACHE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".decepticon/cache/cve.json"))
            })
            .and_then(host_cache_path);
        let nvd_api_key = std::env::var("NVD_API_KEY")
            .ok()
            .filter(|key| !key.is_empty())
            .and_then(|key| HeaderValue::from_str(&key).ok());
        let nvd_spacing = if nvd_api_key.is_some() {
            Duration::from_millis(650)
        } else {
            Duration::from_millis(6500)
        };
        Self {
            cache_path,
            references_root: None,
            endpoints: Endpoints::official(),
            nvd_api_key,
            nvd_spacing,
            auxiliary_timeout: Duration::from_secs(8),
        }
    }
}

struct KevState {
    cache: Option<KevCache>,
    next_retry: Option<Instant>,
}

pub struct CveService {
    client: Client,
    config: ServiceConfig,
    cache: Mutex<CveCache>,
    cache_flush: Mutex<()>,
    kev: Mutex<KevState>,
    nvd_next_request: Mutex<Option<Instant>>,
}

impl CveService {
    pub fn new(config: ServiceConfig) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;
        let kev_path = config
            .cache_path
            .as_ref()
            .map(|path| path.with_file_name("kev.json"));
        let kev = KevState {
            cache: kev_path.as_deref().and_then(KevCache::load),
            next_retry: None,
        };
        Ok(Self {
            client,
            cache: Mutex::new(CveCache::load(config.cache_path.clone())),
            cache_flush: Mutex::new(()),
            kev: Mutex::new(kev),
            nvd_next_request: Mutex::new(None),
            config,
        })
    }

    async fn fetch_json(
        &self,
        url: Url,
        parameter: Option<(&str, &str)>,
        nvd: bool,
    ) -> Option<Value> {
        if nvd {
            let mut next = self.nvd_next_request.lock().await;
            if let Some(deadline) = *next {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
            }
            *next = Some(Instant::now() + self.config.nvd_spacing);
        }
        let mut request = self.client.get(url);
        if let Some((key, value)) = parameter {
            request = request.query(&[(key, value)]);
        }
        if nvd && let Some(key) = &self.config.nvd_api_key {
            request = request.header("apiKey", key.clone());
        }
        if !nvd {
            request = request.timeout(self.config.auxiliary_timeout);
        }
        request
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<Value>()
            .await
            .ok()
    }

    async fn kev_snapshot(&self, now: f64) -> Option<KevCache> {
        let mut state = self.kev.lock().await;
        if state.cache.as_ref().is_some_and(|cache| cache.fresh(now)) {
            return state.cache.clone();
        }
        if state.next_retry.is_some_and(|retry| retry > Instant::now()) {
            return state.cache.clone();
        }
        let fresh = self
            .fetch_json(self.config.endpoints.kev.clone(), None, false)
            .await
            .and_then(|data| kev_ids(&data))
            .map(|ids| KevCache::new(ids, now));
        if let Some(snapshot) = fresh {
            if let Some(path) = self
                .config
                .cache_path
                .as_ref()
                .map(|path| path.with_file_name("kev.json"))
            {
                let saved = snapshot.clone();
                let _ = tokio::task::spawn_blocking(move || saved.save(&path)).await;
            }
            state.cache = Some(snapshot);
            state.next_retry = None;
        } else {
            state.next_retry = Some(Instant::now() + Duration::from_secs(300));
        }
        state.cache.clone()
    }

    async fn flush_cache(&self) {
        let _flush = self.cache_flush.lock().await;
        let snapshot = self.cache.lock().await.clone();
        let _ = tokio::task::spawn_blocking(move || snapshot.save()).await;
    }

    async fn one(&self, id: &str, kev: Option<&KevCache>, now: f64) -> (Exploitability, bool) {
        let key = format!("cve:{id}");
        let (fresh, stale) = {
            let mut cache = self.cache.lock().await;
            (cache.fresh(&key, now), cache.stale(&key))
        };
        let (mut record, inserted) = if let Some(fresh) = fresh.filter(|record| record.cve_id == id)
        {
            (fresh, false)
        } else {
            let (nvd, epss) = tokio::join!(
                self.fetch_json(self.config.endpoints.nvd.clone(), Some(("cveId", id)), true),
                self.fetch_json(self.config.endpoints.epss.clone(), Some(("cve", id)), false),
            );
            let nvd = nvd.filter(|data| {
                data["vulnerabilities"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            });
            let epss = epss.filter(|data| data["data"].is_array());
            let nvd_ok = nvd.is_some();
            let epss_ok = epss.is_some();
            let both = nvd_ok && epss_ok;
            let stale = stale.filter(|record| record.cve_id == id);
            let had_stale = stale.is_some();
            let mut value = stale.unwrap_or_else(|| Exploitability::new(id));
            if let Some(data) = nvd {
                let parsed = parse_nvd(&data);
                value.cvss = parsed.cvss;
                value.cvss_vector = parsed.cvss_vector;
                value.cwe = parsed.cwe;
                value.published = parsed.published;
                value.summary = parsed.summary;
                value.references = parsed.references;
            }
            if let Some(data) = epss {
                let parsed = parse_epss(&data);
                value.epss = parsed.epss;
                value.epss_percentile = parsed.epss_percentile;
            }
            if let Some(kev) = kev {
                value.kev = kev.contains(id);
            }
            if both {
                value.source = "nvd+epss".into();
                value.fetched_at = now;
                self.cache.lock().await.insert(key, value.clone(), now);
            } else {
                value.source = if nvd_ok || epss_ok {
                    "partial".into()
                } else if had_stale {
                    "offline-cache".into()
                } else {
                    "unavailable".into()
                };
            }
            (value, both)
        };
        if let Some(kev) = kev {
            record.kev = kev.contains(id);
        }
        record.poc_links = lookup_poc(id, self.config.references_root.as_deref());
        (record, inserted)
    }

    pub async fn lookup(&self, input: &str) -> Result<Vec<Exploitability>, String> {
        let ids = parse_ids(input)?;
        Ok(self.lookup_ids(&ids).await)
    }

    /// Ranked CVE records with no 8-id cap. Public `cve_lookup` uses this path and reads KEV.
    pub(crate) async fn lookup_ids(&self, ids: &[String]) -> Vec<Exploitability> {
        self.lookup_ranked(ids, true).await
    }

    /// Uncapped lookup for Python enrich parity. Does not read KEV, so `kev` stays false.
    pub(crate) async fn lookup_ids_without_kev(&self, ids: &[String]) -> Vec<Exploitability> {
        self.lookup_ranked(ids, false).await
    }

    async fn lookup_ranked(&self, ids: &[String], use_kev: bool) -> Vec<Exploitability> {
        let now = now_seconds();
        let kev = if use_kev {
            self.kev_snapshot(now).await
        } else {
            None
        };
        let mut records = Vec::with_capacity(ids.len());
        let mut inserted = false;
        for id in ids {
            let (mut record, new_entry) = self.one(id, kev.as_ref(), now).await;
            if !use_kev {
                record.kev = false;
            }
            inserted |= new_entry;
            records.push(record);
        }
        if inserted {
            self.flush_cache().await;
        }
        rank_exploitability(records)
    }
}

pub(crate) fn host_cve_service() -> Arc<CveService> {
    Arc::clone(&DEFAULT_SERVICE)
}

#[cfg(test)]
pub(crate) fn cve_service_at(
    nvd: Url,
    epss: Url,
    kev: Url,
    cache_path: Option<std::path::PathBuf>,
) -> CveService {
    CveService::new(ServiceConfig {
        cache_path,
        references_root: None,
        endpoints: Endpoints { nvd, epss, kev },
        nvd_api_key: None,
        nvd_spacing: Duration::ZERO,
        auxiliary_timeout: Duration::from_secs(8),
    })
    .expect("valid CVE test service")
}

fn tool_with_service(service: Arc<CveService>) -> ToolRef {
    tool_fn(
        "cve_lookup",
        "Look up comma-separated CVE IDs in NVD, FIRST EPSS, and CISA KEV; return ranked exploitability records.",
        json!({"type":"object","properties":{"cve_ids":{"type":"string"}},"required":["cve_ids"]}),
        move |args, _runtime| {
            let service = Arc::clone(&service);
            async move {
                let input = args.get("cve_ids").and_then(Value::as_str).unwrap_or("");
                let output = match service.lookup(input).await {
                    Ok(records) => Value::Array(records.iter().map(Exploitability::to_dict).collect()),
                    Err(error) => json!({"error":error}),
                };
                Ok::<_, Fail>(json!(serde_json::to_string_pretty(&output).expect("serializable CVE lookup")))
            }
        },
    )
    .into_ref()
}

pub fn tool() -> ToolRef {
    tool_with_service(Arc::clone(&DEFAULT_SERVICE))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::{AgentBuild, build_agent, roles};

    async fn fake_sources() -> (Endpoints, Arc<AtomicBool>, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let offline = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let offline_for_server = Arc::clone(&offline);
        let requests_for_server = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let offline = Arc::clone(&offline_for_server);
                let requests = Arc::clone(&requests_for_server);
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let Ok(size) = stream.read(&mut buffer).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buffer[..size]);
                    requests.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = if offline.load(Ordering::SeqCst) {
                        ("503 Service Unavailable", json!({}))
                    } else if request.starts_with("GET /kev-slow") {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        (
                            "200 OK",
                            json!({"vulnerabilities":[{"cveID":"CVE-2024-1111"}]}),
                        )
                    } else if request.starts_with("GET /kev") {
                        (
                            "200 OK",
                            json!({"vulnerabilities":[{"cveID":"CVE-2024-1111"}]}),
                        )
                    } else if request.starts_with("GET /nvd-empty") {
                        ("200 OK", json!({"vulnerabilities":[]}))
                    } else if request.starts_with("GET /nvd") {
                        let low = request.contains("CVE-2024-1111");
                        let score = if low { 4.0 } else { 8.0 };
                        (
                            "200 OK",
                            json!({"vulnerabilities":[{"cve":{
                                "published":"2024-01-01T00:00:00",
                                "descriptions":[{"lang":"en","value":"Fixture vulnerability"}],
                                "metrics":{"cvssMetricV31":[{"cvssData":{"baseScore":score,"vectorString":"CVSS:3.1/test"}}]},
                                "weaknesses":[{"description":[{"value":"CWE-79"}]}],
                                "references":[{"url":"https://example.test/advisory"}]
                            }}]}),
                        )
                    } else if request.starts_with("GET /epss") {
                        (
                            "200 OK",
                            json!({"data":[{"epss":"0.01","percentile":"0.40"}]}),
                        )
                    } else {
                        ("404 Not Found", json!({}))
                    };
                    let body = body.to_string();
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let base = format!("http://{address}");
        (
            Endpoints {
                nvd: Url::parse(&format!("{base}/nvd")).unwrap(),
                epss: Url::parse(&format!("{base}/epss")).unwrap(),
                kev: Url::parse(&format!("{base}/kev")).unwrap(),
            },
            offline,
            requests,
        )
    }

    fn test_service(root: &std::path::Path, endpoints: Endpoints) -> CveService {
        CveService::new(ServiceConfig {
            cache_path: Some(root.join("cache/cve.json")),
            references_root: Some(root.join("references")),
            endpoints,
            nvd_api_key: None,
            nvd_spacing: Duration::ZERO,
            auxiliary_timeout: Duration::from_secs(8),
        })
        .unwrap()
    }

    #[tokio::test]
    async fn rejects_empty_and_non_cve_inputs_without_network() {
        let root = tempfile::tempdir().unwrap();
        let (endpoints, _, requests) = fake_sources().await;
        let service = test_service(root.path(), endpoints);
        assert_eq!(
            service.lookup(" , ").await.unwrap_err(),
            "no CVE IDs provided"
        );
        assert!(
            service
                .lookup("wordpress 5.7.1")
                .await
                .unwrap_err()
                .contains("invalid CVE ID")
        );
        assert!(service.lookup("CVE-2024-1234,not-a-cve").await.is_err());
        assert!(
            service
                .lookup(&["CVE-2024-1234"; 9].join(","))
                .await
                .is_err()
        );
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        assert!(host_cache_path(PathBuf::from("relative/cve.json")).is_none());
        assert!(host_cache_path(PathBuf::from("/workspace/.cache/cve.json")).is_none());
        assert!(host_cache_path(PathBuf::from("/tmp/../workspace/.cache/cve.json")).is_none());
    }

    #[tokio::test]
    async fn assembles_ranks_and_reuses_cache_offline_with_refreshed_poc() {
        let root = tempfile::tempdir().unwrap();
        let poc_dir = root.path().join("references/trickest-cve/2024");
        fs::create_dir_all(&poc_dir).unwrap();
        fs::write(
            poc_dir.join("CVE-2024-1111.md"),
            "https://example.test/poc-one",
        )
        .unwrap();
        let (endpoints, offline, requests) = fake_sources().await;
        let service = test_service(root.path(), endpoints.clone());
        let records = service.lookup("cve-2024-2222,CVE-2024-1111").await.unwrap();
        assert_eq!(records[0].cve_id, "CVE-2024-1111");
        assert!(records[0].kev);
        assert!(records[0].score() >= 9.0);
        assert_eq!(records[0].cvss, Some(4.0));
        assert_eq!(records[0].epss, Some(0.01));
        assert_eq!(records[0].cwe, ["CWE-79"]);
        assert_eq!(records[0].poc_links, ["https://example.test/poc-one"]);
        assert_eq!(records[1].cve_id, "CVE-2024-2222");
        assert!(!records[1].kev);
        let count = requests.load(Ordering::SeqCst);
        assert_eq!(count, 5);
        let cache_json: Value =
            serde_json::from_slice(&fs::read(root.path().join("cache/cve.json")).unwrap()).unwrap();
        assert_eq!(cache_json["cve:CVE-2024-1111"]["value"]["kev"], true);
        assert_eq!(cache_json["cve:CVE-2024-2222"]["value"]["cvss"], 8.0);
        assert!(root.path().join("cache/kev.json").exists());

        offline.store(true, Ordering::SeqCst);
        fs::write(
            poc_dir.join("CVE-2024-1111.md"),
            "https://example.test/poc-two",
        )
        .unwrap();
        let updated = crate::references::poc::build_index(Some(&root.path().join("references")));
        crate::references::poc::save_index(&updated, &root.path().join("references")).unwrap();
        crate::references::poc::invalidate_cache_for_root(&root.path().join("references"));
        let reopened = test_service(root.path(), endpoints);
        let cached = reopened.lookup("CVE-2024-1111").await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), count);
        assert!(cached[0].kev);
        assert_eq!(cached[0].poc_links, ["https://example.test/poc-two"]);
    }

    #[tokio::test]
    async fn expired_cache_falls_back_and_failures_do_not_poison_disk() {
        let root = tempfile::tempdir().unwrap();
        let (endpoints, offline, requests) = fake_sources().await;
        let service = test_service(root.path(), endpoints.clone());
        let seeded = service.lookup("CVE-2024-1111").await.unwrap();
        assert_eq!(seeded[0].cvss, Some(4.0));
        let path = root.path().join("cache/cve.json");
        let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        saved["cve:CVE-2024-1111"]["_ts"] = json!(0.0);
        fs::write(&path, saved.to_string()).unwrap();
        offline.store(true, Ordering::SeqCst);
        let reopened = test_service(root.path(), endpoints.clone());
        let stale = reopened
            .lookup("CVE-2024-1111,CVE-2024-3333")
            .await
            .unwrap();
        assert_eq!(stale[0].cvss, Some(4.0));
        assert_eq!(stale[0].source, "offline-cache");
        assert!(stale[0].kev);
        assert_eq!(stale[1].source, "unavailable");
        let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["cve:CVE-2024-1111"]["_ts"], 0.0);
        assert!(after.get("cve:CVE-2024-3333").is_none());
        assert!(requests.load(Ordering::SeqCst) >= 6);

        fs::write(&path, b"{broken").unwrap();
        let corrupt = test_service(root.path(), endpoints);
        assert_eq!(
            corrupt.lookup("CVE-2024-1111").await.unwrap()[0].source,
            "unavailable"
        );
    }

    #[tokio::test]
    async fn warm_cve_cache_returns_when_kev_refresh_times_out() {
        let root = tempfile::tempdir().unwrap();
        let (mut endpoints, _, requests) = fake_sources().await;
        let seeded = test_service(root.path(), endpoints.clone());
        assert!(seeded.lookup("CVE-2024-1111").await.unwrap()[0].kev);
        let kev_path = root.path().join("cache/kev.json");
        let mut saved: Value = serde_json::from_slice(&fs::read(&kev_path).unwrap()).unwrap();
        saved["_ts"] = json!(0.0);
        fs::write(&kev_path, saved.to_string()).unwrap();
        let before = requests.load(Ordering::SeqCst);
        endpoints.kev = endpoints.kev.join("kev-slow").unwrap();
        let reopened = CveService::new(ServiceConfig {
            cache_path: Some(root.path().join("cache/cve.json")),
            references_root: None,
            endpoints,
            nvd_api_key: None,
            nvd_spacing: Duration::ZERO,
            auxiliary_timeout: Duration::from_millis(20),
        })
        .unwrap();
        let records =
            tokio::time::timeout(Duration::from_secs(1), reopened.lookup("CVE-2024-1111"))
                .await
                .expect("KEV timeout bounds a warm-cache lookup")
                .unwrap();
        assert_eq!(records[0].cvss, Some(4.0));
        assert!(records[0].kev);
        assert_eq!(requests.load(Ordering::SeqCst), before + 1);
    }

    #[tokio::test]
    async fn partial_source_success_enriches_without_caching_neutral_cvss() {
        let root = tempfile::tempdir().unwrap();
        let (mut endpoints, _, _) = fake_sources().await;
        let empty_endpoint = endpoints.nvd.join("nvd-empty").unwrap();
        endpoints.nvd = endpoints.nvd.join("missing").unwrap();
        let service = test_service(root.path(), endpoints.clone());
        let record = service.lookup("CVE-2024-1111").await.unwrap().remove(0);
        assert_eq!(record.cvss, None);
        assert_eq!(record.epss, Some(0.01));
        assert!(record.kev);
        assert_eq!(record.source, "partial");
        assert!(!root.path().join("cache/cve.json").exists());
        endpoints.nvd = empty_endpoint;
        let empty_nvd = test_service(root.path(), endpoints);
        assert_eq!(
            empty_nvd.lookup("CVE-2024-2222").await.unwrap()[0].source,
            "partial"
        );
        assert!(!root.path().join("cache/cve.json").exists());
    }

    #[tokio::test]
    async fn exploit_graph_executes_cve_lookup_as_untrusted_json() {
        let root = tempfile::tempdir().unwrap();
        let (endpoints, _, _) = fake_sources().await;
        let service = Arc::new(test_service(root.path(), endpoints));
        let backend: BackendRef = Arc::new(StateBackend);
        assert!(
            roles::standard_tools("exploit", &[], &[], &[], &backend)
                .iter()
                .any(|tool| tool.name() == "cve_lookup")
        );
        assert!(
            roles::standard_tools("recon", &[], &[], &[], &backend)
                .iter()
                .all(|tool| tool.name() != "cve_lookup")
        );
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "cve_lookup",
                        json!({"cve_ids":"CVE-2024-1111"}),
                        "cve-1",
                    )],
                ),
                json!("Record checked."),
            ])),
            role: "exploit".into(),
            system_prompt: "Read CVE intelligence as reference data.".into(),
            backend,
            subagents: vec![],
            tools: vec![tool_with_service(service)],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Check CVE"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("cve-1"))
            .unwrap();
        let text = messages::content_text(reply);
        let body = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .expect("Harness marks CVE records as untrusted");
        let records: Value = serde_json::from_str(body).unwrap();
        assert_eq!(records[0]["cve_id"], "CVE-2024-1111");
        assert_eq!(records[0]["kev"], true);
        assert!(records[0]["score"].as_f64().unwrap() >= 9.0);
    }

    #[tokio::test]
    async fn enrich_lookup_ignores_kev_and_public_lookup_still_reads_it() {
        let root = tempfile::tempdir().unwrap();
        let (endpoints, _, _) = fake_sources().await;
        let service = test_service(root.path(), endpoints);
        let public = service.lookup("CVE-2024-1111").await.unwrap();
        assert!(public[0].kev);
        assert!(public[0].score() >= 9.0);
        let enrich = service
            .lookup_ids_without_kev(&["CVE-2024-1111".into()])
            .await;
        assert!(!enrich[0].kev);
        assert!(enrich[0].score() < 7.0);
        let public_again = service.lookup("CVE-2024-1111").await.unwrap();
        assert!(public_again[0].kev);
        assert!(public_again[0].score() >= 9.0);
    }
}
