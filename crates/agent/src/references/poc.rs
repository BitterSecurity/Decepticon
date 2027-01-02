//! Local CVE to proof-of-concept reference index.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{confined_repo, default_cache_root};

const TRICKEST: &str = "trickest-cve";
const MRXN: &str = "penetration-testing-poc";
const INDEX_FILE: &str = "poc_index.json";
const INDEX_GENERATION: &str = "poc_index.generation";
const MAX_MRXN_BYTES: u64 = 512 * 1024;

static CVE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)CVE-[0-9]{4}-[0-9]{4,19}").expect("CVE ID regex"));
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s)>\]"'`]+"#).expect("reference URL regex"));

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct UrlBucket {
    ordered: Vec<String>,
    seen: HashSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PoCIndex {
    entries: BTreeMap<String, UrlBucket>,
}

impl PoCIndex {
    pub fn add(&mut self, cve_id: &str, url: &str) {
        let bucket = self.entries.entry(cve_id.to_ascii_uppercase()).or_default();
        if bucket.seen.insert(url.to_owned()) {
            bucket.ordered.push(url.to_owned());
        }
    }

    pub fn lookup(&self, cve_id: &str) -> Vec<String> {
        self.entries
            .get(&cve_id.to_ascii_uppercase())
            .map(|bucket| bucket.ordered.clone())
            .unwrap_or_default()
    }

    pub fn size(&self) -> usize {
        self.entries.len()
    }

    fn persisted(&self) -> Value {
        let entries: BTreeMap<&str, &[String]> = self
            .entries
            .iter()
            .map(|(id, bucket)| (id.as_str(), bucket.ordered.as_slice()))
            .collect();
        json!({"count":self.size(),"entries":entries})
    }
}

fn sorted_entries(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

fn regular_file(path: &Path, root: &Path, max_bytes: Option<u64>) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    metadata.is_file()
        && max_bytes.is_none_or(|limit| metadata.len() <= limit)
        && path.canonicalize().is_ok_and(|real| real.starts_with(root))
}

fn regular_dir(path: &Path, root: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        && path.canonicalize().is_ok_and(|real| real.starts_with(root))
}

fn urls(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    URL.find_iter(text)
        .map(|hit| hit.as_str().trim_end_matches(['.', ',', ';']))
        .filter(|url| seen.insert((*url).to_owned()))
        .map(str::to_owned)
        .collect()
}

fn cve_ids(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    CVE_ID
        .find_iter(text)
        .map(|hit| hit.as_str().to_ascii_uppercase())
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

fn ingest_trickest(repo: &Path, index: &mut PoCIndex) {
    for year in sorted_entries(repo) {
        let year_name = year.file_name().unwrap_or_default().to_string_lossy();
        if year_name.len() != 4
            || !year_name.bytes().all(|byte| byte.is_ascii_digit())
            || !regular_dir(&year, repo)
        {
            continue;
        }
        for path in sorted_entries(&year) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !name.starts_with("CVE-")
                || path.extension().is_none_or(|extension| extension != "md")
                || !regular_file(&path, repo, None)
            {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let id = if CVE_ID
                .find(&stem)
                .is_some_and(|hit| hit.start() == 0 && hit.end() == stem.len())
            {
                Some(stem.to_ascii_uppercase())
            } else {
                cve_ids(&text).into_iter().next()
            };
            if let Some(id) = id {
                for url in urls(&text) {
                    index.add(&id, &url);
                }
            }
        }
    }
}

fn ingest_mrxn(repo: &Path, index: &mut PoCIndex) {
    let mut directories = vec![repo.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for path in sorted_entries(&directory) {
            if regular_dir(&path, repo) {
                directories.push(path);
            } else if regular_file(&path, repo, Some(MAX_MRXN_BYTES))
                && path.extension().is_some_and(|extension| {
                    matches!(
                        extension
                            .to_str()
                            .unwrap_or("")
                            .to_ascii_lowercase()
                            .as_str(),
                        "md" | "txt" | "py"
                    )
                })
            {
                files.push(path);
            }
        }
    }
    files.sort();
    for path in files {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut ids = cve_ids(&name);
        for id in cve_ids(&text) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let Ok(relative) = path.strip_prefix(repo) else {
            continue;
        };
        let marker = format!("file://{}", relative.to_string_lossy().replace('\\', "/"));
        let links = urls(&text);
        for id in ids {
            index.add(&id, &marker);
            for url in &links {
                index.add(&id, url);
            }
        }
    }
}

fn absorb(index: &mut PoCIndex, part: PoCIndex) {
    for (id, bucket) in part.entries {
        for url in bucket.ordered {
            index.add(&id, &url);
        }
    }
}

fn published_checkout(root: &Path, slug: &str) -> (Option<PathBuf>, String) {
    (
        confined_repo(Some(root), slug),
        super::generation::current(root, slug),
    )
}

fn snapshot_identity(root: &Path, slug: &str) -> (Option<PathBuf>, String) {
    if fs::symlink_metadata(root.join(slug)).is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        (None, super::generation::current(root, slug))
    } else {
        published_checkout(root, slug)
    }
}

fn snapshot_index(
    root: &Path,
    slug: &str,
    ingest: fn(&Path, &mut PoCIndex),
) -> (PoCIndex, (Option<PathBuf>, String)) {
    match super::generation::stable_snapshot(Some(root), slug, |repo| {
        let mut part = PoCIndex::default();
        ingest(repo, &mut part);
        part
    }) {
        Some((repo, generation, part)) => (part, (Some(repo), generation)),
        None => {
            let published = published_checkout(root, slug);
            if published.0.is_some() {
                (PoCIndex::default(), (None, published.1))
            } else {
                (PoCIndex::default(), published)
            }
        }
    }
}

pub fn build_index(root: Option<&Path>) -> PoCIndex {
    let Some(root) = root.map(Path::to_path_buf).or_else(default_cache_root) else {
        return PoCIndex::default();
    };
    loop {
        let mut index = PoCIndex::default();
        let (trickest, trickest_published) = snapshot_index(&root, TRICKEST, ingest_trickest);
        absorb(&mut index, trickest);
        let mirror_is_symlink = fs::symlink_metadata(root.join(MRXN))
            .is_ok_and(|metadata| metadata.file_type().is_symlink());
        let mrxn_published = if mirror_is_symlink {
            published_checkout(&root, MRXN)
        } else {
            let (mrxn, published) = snapshot_index(&root, MRXN, ingest_mrxn);
            absorb(&mut index, mrxn);
            published
        };
        if snapshot_identity(&root, TRICKEST) != trickest_published
            || published_checkout(&root, MRXN) != mrxn_published
            || fs::symlink_metadata(root.join(MRXN))
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
                != mirror_is_symlink
        {
            continue;
        }
        return index;
    }
}

fn index_file(root: &Path) -> PathBuf {
    root.join(INDEX_FILE)
}

pub fn load_index(root: &Path) -> PoCIndex {
    let Ok(root) = root.canonicalize() else {
        return PoCIndex::default();
    };
    let path = index_file(&root);
    if !regular_file(&path, &root, None) {
        return PoCIndex::default();
    }
    let Ok(bytes) = fs::read(path) else {
        return PoCIndex::default();
    };
    let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
        return PoCIndex::default();
    };
    let Some(entries) = data.get("entries").and_then(Value::as_object) else {
        return PoCIndex::default();
    };
    let mut index = PoCIndex::default();
    for (id, values) in entries {
        if let Some(values) = values.as_array() {
            for url in values.iter().filter_map(Value::as_str) {
                index.add(id, url);
            }
        }
    }
    index
}

pub fn save_index(index: &PoCIndex, root: &Path) -> std::io::Result<()> {
    fs::create_dir_all(root)?;
    let root = root.canonicalize()?;
    let path = index_file(&root);
    let temp = root.join(format!("poc_index.{}.tmp", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let written = serde_json::to_writer(&mut file, &index.persisted())
        .map_err(std::io::Error::other)
        .and_then(|()| file.flush());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CacheStamp {
    index: Option<SystemTime>,
    trickest: Option<SystemTime>,
    mrxn: Option<SystemTime>,
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

fn stamp(root: &Path) -> CacheStamp {
    CacheStamp {
        index: modified(&index_file(root)),
        trickest: modified(&root.join(TRICKEST)),
        mrxn: modified(&root.join(MRXN)),
    }
}

type CachedIndexes = HashMap<PathBuf, (CacheStamp, Arc<PoCIndex>)>;

#[derive(Default)]
struct IndexCache {
    entries: CachedIndexes,
}

static CACHE: LazyLock<Mutex<IndexCache>> = LazyLock::new(|| Mutex::new(IndexCache::default()));

fn source_revision(root: &Path) -> (Option<SystemTime>, u64, u64) {
    let mut newest = None;
    let mut count = 0_u64;
    let mut bytes = 0_u64;
    for slug in [TRICKEST, MRXN] {
        visit_sources(&root.join(slug), &mut newest, &mut count, &mut bytes);
    }
    (newest, count, bytes)
}

fn visit_sources(path: &Path, newest: &mut Option<SystemTime>, count: &mut u64, bytes: &mut u64) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    if metadata.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            visit_sources(&entry.path(), newest, count, bytes);
        }
        return;
    }
    if metadata.is_file() {
        *count += 1;
        *bytes += metadata.len();
        if let Ok(modified) = metadata.modified() {
            *newest = Some(newest.map_or(modified, |current| current.max(modified)));
        }
    }
}

fn persisted_index_matches_generation(root: &Path) -> bool {
    let generation = poc_generation(root);
    match fs::read_to_string(root.join(INDEX_GENERATION)) {
        Ok(saved) => saved.trim() == generation,
        Err(_) => generation == ":",
    }
}

fn forget_persisted_index(root: &Path) {
    let _ = fs::remove_file(index_file(root));
    let _ = fs::remove_file(root.join(INDEX_GENERATION));
}

fn poc_generation(root: &Path) -> String {
    format!(
        "{}:{}",
        super::generation::current(root, TRICKEST),
        super::generation::current(root, MRXN)
    )
}

fn cached_index(root: Option<&Path>) -> Arc<PoCIndex> {
    let Some(root) = root
        .map(Path::to_path_buf)
        .or_else(default_cache_root)
        .and_then(|path| path.canonicalize().ok())
    else {
        return Arc::new(PoCIndex::default());
    };
    loop {
        let current = stamp(&root);
        let generation = poc_generation(&root);
        let revision = source_revision(&root);
        let previous = {
            let cache = CACHE.lock().expect("PoC cache mutex");
            let previous = cache
                .entries
                .get(&root)
                .map(|(stamp, index)| (*stamp, Arc::clone(index)));
            if let Some((stamp, index)) = &previous
                && *stamp == current
                && poc_generation(&root) == generation
            {
                return Arc::clone(index);
            }
            previous
        };
        super::generation::wait_until_idle(&root, TRICKEST);
        super::generation::wait_until_idle(&root, MRXN);
        let source_changed = previous
            .is_some_and(|(old, _)| old.trickest != current.trickest || old.mrxn != current.mrxn);
        let source_newer = source_changed
            || !persisted_index_matches_generation(&root)
            || [current.trickest, current.mrxn]
                .into_iter()
                .flatten()
                .any(|modified| current.index.is_none_or(|persisted| modified >= persisted));
        let mut rebuilt = source_newer;
        let mut index = if source_newer {
            build_index(Some(&root))
        } else {
            load_index(&root)
        };
        if index.size() == 0 {
            index = build_index(Some(&root));
            rebuilt = true;
        }
        super::pause_reference_read(Some(&root));
        if poc_generation(&root) != generation || stamp(&root) != current {
            continue;
        }
        super::pause_reference_insert(Some(&root));
        let mut cache = CACHE.lock().expect("PoC cache mutex");
        if poc_generation(&root) != generation || stamp(&root) != current {
            continue;
        }
        super::pause_reference_commit(Some(&root));
        if poc_generation(&root) != generation
            || source_revision(&root) != revision
            || modified(&root.join(TRICKEST)) != current.trickest
            || modified(&root.join(MRXN)) != current.mrxn
        {
            continue;
        }
        let index = Arc::new(index);
        if index.size() > 0 && rebuilt && save_index(&index, &root).is_ok() {
            let _ = fs::write(root.join(INDEX_GENERATION), &generation);
        }
        cache
            .entries
            .insert(root.clone(), (stamp(&root), Arc::clone(&index)));
        if poc_generation(&root) != generation
            || source_revision(&root) != revision
            || modified(&root.join(TRICKEST)) != current.trickest
            || modified(&root.join(MRXN)) != current.mrxn
        {
            cache.entries.remove(&root);
            if rebuilt {
                forget_persisted_index(&root);
            }
            continue;
        }
        if rebuilt {
            let fresh = build_index(Some(&root));
            if fresh != *index
                || source_revision(&root) != revision
                || poc_generation(&root) != generation
            {
                cache.entries.remove(&root);
                forget_persisted_index(&root);
                continue;
            }
        }
        drop(cache);
        super::pause_reference_return(Some(&root));
        if poc_generation(&root) != generation
            || source_revision(&root) != revision
            || !persisted_index_matches_generation(&root)
        {
            CACHE.lock().expect("PoC cache mutex").entries.remove(&root);
            if rebuilt {
                forget_persisted_index(&root);
            }
            continue;
        }
        if rebuilt {
            return Arc::new(build_index(Some(&root)));
        }
        return Arc::new(load_index(&root));
    }
}

pub fn lookup_poc(cve_id: &str, root: Option<&Path>) -> Vec<String> {
    cached_index(root).lookup(cve_id)
}

pub(crate) fn invalidate_cache_for_root(root: &Path) {
    let mut cache = CACHE.lock().expect("PoC cache mutex");
    let _ = super::generation::publish(root, TRICKEST);
    let _ = super::generation::publish(root, MRXN);
    if let Ok(root) = root.canonicalize() {
        cache.entries.remove(&root);
        forget_persisted_index(&root);
    } else {
        forget_persisted_index(root);
    }
}

fn tool_at(root: Option<PathBuf>) -> ToolRef {
    tool_fn(
        "cve_poc_lookup",
        "Return known public PoC URLs for a CVE from locally cached references.",
        json!({"type":"object","properties":{"cve_id":{"type":"string"}},"required":["cve_id"]}),
        move |args, _runtime| {
            let root = root.clone();
            async move {
                let cve_id = args.get("cve_id").and_then(Value::as_str).unwrap_or("");
                let poc_urls = lookup_poc(cve_id, root.as_deref());
                let output = json!({"cve_id":cve_id.to_ascii_uppercase(),"count":poc_urls.len(),"poc_urls":poc_urls});
                Ok::<_, Fail>(json!(
                    serde_json::to_string_pretty(&output).expect("serializable PoC lookup")
                ))
            }
        },
    )
    .into_ref()
}

pub fn tool() -> ToolRef {
    tool_at(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let trickest = root.path().join("trickest-cve/2024");
        let mrxn = root.path().join("penetration-testing-poc/case");
        fs::create_dir_all(&trickest).unwrap();
        fs::create_dir_all(&mrxn).unwrap();
        fs::write(
            trickest.join("CVE-2024-12345.md"),
            "https://example.test/one\nhttps://example.test/two.\nhttps://example.test/one\n",
        )
        .unwrap();
        fs::write(
            mrxn.join("CVE-2024-12345.py"),
            "# CVE-2024-12345\nhttps://example.test/three",
        )
        .unwrap();
        root
    }

    #[test]
    fn builds_python_compatible_two_cache_index() {
        let root = fixture();
        let index = build_index(Some(root.path()));
        assert_eq!(index.size(), 1);
        assert_eq!(
            index.lookup("cve-2024-12345"),
            [
                "https://example.test/one",
                "https://example.test/two",
                "file://case/CVE-2024-12345.py",
                "https://example.test/three",
            ]
        );
        assert!(index.lookup("CVE-2099-0001").is_empty());
        save_index(&index, root.path()).unwrap();
        assert_eq!(
            load_index(root.path()).lookup("CVE-2024-12345"),
            index.lookup("CVE-2024-12345")
        );
    }

    #[test]
    fn long_cve_id_in_cached_markdown_is_indexed() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("trickest-cve/2024");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("CVE-2024-1234567890123456789.md"),
            "https://example.test/long-id",
        )
        .unwrap();
        assert_eq!(
            build_index(Some(root.path())).lookup("CVE-2024-1234567890123456789"),
            ["https://example.test/long-id"]
        );
    }

    #[test]
    fn absent_then_hydrated_cache_is_observed() {
        let root = tempfile::tempdir().unwrap();
        assert!(lookup_poc("CVE-2024-12345", Some(root.path())).is_empty());
        let trickest = root.path().join("trickest-cve/2024");
        fs::create_dir_all(&trickest).unwrap();
        fs::write(
            trickest.join("CVE-2024-12345.md"),
            "https://example.test/new",
        )
        .unwrap();
        assert_eq!(
            lookup_poc("CVE-2024-12345", Some(root.path())),
            ["https://example.test/new"]
        );
        assert!(root.path().join(INDEX_FILE).is_file());
        let mirror = root.path().join("penetration-testing-poc/case");
        fs::create_dir_all(&mirror).unwrap();
        fs::write(
            mirror.join("CVE-2024-12345.py"),
            "https://example.test/mirror",
        )
        .unwrap();
        assert_eq!(
            lookup_poc("CVE-2024-12345", Some(root.path())),
            [
                "https://example.test/new",
                "file://case/CVE-2024-12345.py",
                "https://example.test/mirror",
            ]
        );
    }

    #[test]
    fn persisted_python_shape_is_read_without_source_repos() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(INDEX_FILE), r#"{"count":1,"entries":{"CVE-2024-12345":["https://one","https://one","https://two"]}}"#).unwrap();
        assert_eq!(
            lookup_poc("cve-2024-12345", Some(root.path())),
            ["https://one", "https://two"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_descendants_and_index_cannot_escape_cache() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let trickest = root.path().join("trickest-cve/2024");
        fs::create_dir_all(&trickest).unwrap();
        fs::write(
            outside.path().join("CVE-2024-12345.md"),
            "https://outside.test",
        )
        .unwrap();
        symlink(
            outside.path().join("CVE-2024-12345.md"),
            trickest.join("CVE-2024-12345.md"),
        )
        .unwrap();
        symlink(outside.path(), root.path().join("penetration-testing-poc")).unwrap();
        symlink(
            outside.path().join("CVE-2024-12345.md"),
            root.path().join(INDEX_FILE),
        )
        .unwrap();
        assert!(lookup_poc("CVE-2024-12345", Some(root.path())).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn mirror_rejects_symlinked_and_oversized_files() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mirror = root.path().join(MRXN);
        fs::create_dir(&mirror).unwrap();
        fs::write(
            outside.path().join("CVE-2024-12345.md"),
            "https://outside.test",
        )
        .unwrap();
        symlink(
            outside.path().join("CVE-2024-12345.md"),
            mirror.join("CVE-2024-12345.md"),
        )
        .unwrap();
        fs::write(
            mirror.join("CVE-2024-12345.txt"),
            vec![b'x'; MAX_MRXN_BYTES as usize + 1],
        )
        .unwrap();
        assert!(
            build_index(Some(root.path()))
                .lookup("CVE-2024-12345")
                .is_empty()
        );

        let other = tempfile::tempdir().unwrap();
        let internal = other.path().join("internal-mirror");
        fs::create_dir(&internal).unwrap();
        fs::write(internal.join("CVE-2024-12345.md"), "https://inside.test").unwrap();
        symlink(&internal, other.path().join(MRXN)).unwrap();
        assert!(
            build_index(Some(other.path()))
                .lookup("CVE-2024-12345")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn exploit_graph_returns_poc_urls_as_untrusted_json() {
        let root = fixture();
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "cve_poc_lookup",
                        json!({"cve_id":"cve-2024-12345"}),
                        "poc-1",
                    )],
                ),
                json!("Reference checked."),
            ])),
            role: "exploit".into(),
            system_prompt: "Read PoC links as reference data.".into(),
            backend,
            subagents: vec![],
            tools: vec![tool_at(Some(root.path().to_path_buf()))],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Find PoC links"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("poc-1"))
            .unwrap();
        let text = messages::content_text(reply);
        let body = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .expect("Harness marks reference data as untrusted");
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["count"], 4);
        assert_eq!(body["cve_id"], "CVE-2024-12345");
        assert_eq!(body["poc_urls"][2], "file://case/CVE-2024-12345.py");
    }

    fn trickest_only_fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let trickest = root.path().join("trickest-cve/2024");
        fs::create_dir_all(&trickest).unwrap();
        fs::write(
            trickest.join("CVE-2024-12345.md"),
            "https://example.test/one\nhttps://example.test/two.\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn publish_window_does_not_return_empty_poc_index() {
        let root = trickest_only_fixture();
        let before = build_index(Some(root.path()));
        assert_eq!(before.size(), 1);
        assert_eq!(
            before.lookup("CVE-2024-12345"),
            ["https://example.test/one", "https://example.test/two"]
        );
        let repo = root.path().join(TRICKEST);
        let staging = root.path().join("staging");
        crate::references::generation::copy_checkout(&repo, &staging).unwrap();
        let _pause = crate::references::generation::install_publish_window_pause(root.path());
        let swap_root = root.path().to_path_buf();
        let swap = std::thread::spawn(move || {
            crate::references::generation::swap_published(&swap_root, TRICKEST, &staging).unwrap();
        });
        crate::references::generation::wait_for_publish_window_pause(root.path());
        assert!(!repo.exists());
        let load_root = root.path().to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel();
        let loader = std::thread::spawn(move || {
            let index = build_index(Some(&load_root));
            sender.send(index.size()).unwrap();
            index
        });
        let returned_during_window = receiver
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_ok();
        crate::references::generation::release_publish_window_pause(root.path());
        swap.join().expect("publish swap");
        let index = loader.join().expect("poc index load");
        assert!(
            !returned_during_window,
            "direct build_index returned during the publish window"
        );
        assert_eq!(index.size(), before.size());
        assert_eq!(
            index.lookup("CVE-2024-12345"),
            before.lookup("CVE-2024-12345")
        );
    }

    #[test]
    fn load_racing_hydration_never_returns_the_pre_update_poc_index() {
        let root = trickest_only_fixture();
        let markdown = root.path().join("trickest-cve/2024/CVE-2024-12345.md");
        let _pause = crate::references::install_reference_read_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || lookup_poc("CVE-2024-12345", Some(&loader_root)));
        crate::references::wait_for_reference_read_pause();
        fs::write(&markdown, "https://example.test/after\n").unwrap();
        invalidate_cache_for_root(root.path());
        crate::references::release_reference_read_pause();
        let urls = loader.join().expect("racing poc lookup");
        assert!(urls.iter().any(|url| url == "https://example.test/after"));
        assert!(!urls.iter().any(|url| url == "https://example.test/one"));
        assert!(!urls.iter().any(|url| url == "https://example.test/two"));
        let cached = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(cached.iter().any(|url| url == "https://example.test/after"));
        assert!(!cached.iter().any(|url| url == "https://example.test/one"));
        assert!(!cached.iter().any(|url| url == "https://example.test/two"));
    }

    #[test]
    fn load_racing_hydration_after_generation_recheck_never_returns_the_pre_update_poc_index() {
        let root = trickest_only_fixture();
        let markdown = root.path().join("trickest-cve/2024/CVE-2024-12345.md");
        let _pause = crate::references::install_reference_insert_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || lookup_poc("CVE-2024-12345", Some(&loader_root)));
        crate::references::wait_for_reference_insert_pause();
        fs::write(&markdown, "https://example.test/after\n").unwrap();
        invalidate_cache_for_root(root.path());
        crate::references::release_reference_insert_pause();
        let urls = loader.join().expect("racing poc lookup");
        assert!(urls.iter().any(|url| url == "https://example.test/after"));
        assert!(!urls.iter().any(|url| url == "https://example.test/one"));
        assert!(!urls.iter().any(|url| url == "https://example.test/two"));
        let cached = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(cached.iter().any(|url| url == "https://example.test/after"));
        assert!(!cached.iter().any(|url| url == "https://example.test/one"));
        assert!(!cached.iter().any(|url| url == "https://example.test/two"));
    }

    #[test]
    fn load_racing_hydration_after_locked_match_never_returns_the_pre_update_poc_index() {
        let root = trickest_only_fixture();
        let markdown = root.path().join("trickest-cve/2024/CVE-2024-12345.md");
        let _pause = crate::references::install_reference_commit_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || lookup_poc("CVE-2024-12345", Some(&loader_root)));
        crate::references::wait_for_reference_commit_pause();
        fs::write(&markdown, "https://example.test/after\n").unwrap();
        let invalidate_root = root.path().to_path_buf();
        let invalidator = std::thread::spawn(move || invalidate_cache_for_root(&invalidate_root));
        crate::references::release_reference_commit_pause();
        let urls = loader.join().expect("racing poc lookup");
        invalidator.join().expect("poc invalidation");
        assert!(urls.iter().any(|url| url == "https://example.test/after"));
        assert!(!urls.iter().any(|url| url == "https://example.test/one"));
        assert!(!urls.iter().any(|url| url == "https://example.test/two"));
        let cached = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(cached.iter().any(|url| url == "https://example.test/after"));
        assert!(!cached.iter().any(|url| url == "https://example.test/one"));
        assert!(!cached.iter().any(|url| url == "https://example.test/two"));
    }

    #[test]
    fn load_racing_hydration_after_final_reread_never_returns_the_pre_update_poc_index() {
        let root = trickest_only_fixture();
        let markdown = root.path().join("trickest-cve/2024/CVE-2024-12345.md");
        let _pause = crate::references::install_reference_return_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || lookup_poc("CVE-2024-12345", Some(&loader_root)));
        crate::references::wait_for_reference_return_pause();
        fs::write(&markdown, "https://example.test/after\n").unwrap();
        let invalidate_root = root.path().to_path_buf();
        let invalidator = std::thread::spawn(move || invalidate_cache_for_root(&invalidate_root));
        crate::references::release_reference_return_pause();
        let urls = loader.join().expect("racing poc lookup");
        invalidator.join().expect("poc invalidation");
        assert!(urls.iter().any(|url| url == "https://example.test/after"));
        assert!(!urls.iter().any(|url| url == "https://example.test/one"));
        assert!(!urls.iter().any(|url| url == "https://example.test/two"));
        let cached = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(cached.iter().any(|url| url == "https://example.test/after"));
        assert!(!cached.iter().any(|url| url == "https://example.test/one"));
        assert!(!cached.iter().any(|url| url == "https://example.test/two"));
    }

    fn persisted_poc_urls(root: &Path) -> String {
        fs::read_to_string(root.join(INDEX_FILE)).unwrap_or_default()
    }

    #[test]
    fn published_invalidation_drops_pre_update_poc_index_before_later_lookup() {
        let root = trickest_only_fixture();
        let first = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(first.iter().any(|url| url == "https://example.test/one"));
        assert!(first.iter().any(|url| url == "https://example.test/two"));
        assert!(persisted_poc_urls(root.path()).contains("https://example.test/one"));
        fs::write(
            root.path().join("trickest-cve/2024/CVE-2024-12345.md"),
            "https://example.test/after\n",
        )
        .unwrap();
        invalidate_cache_for_root(root.path());
        let disk = persisted_poc_urls(root.path());
        let loaded = load_index(root.path()).lookup("CVE-2024-12345");
        assert!(
            !disk.contains("https://example.test/one")
                && !disk.contains("https://example.test/two"),
            "poc_index.json still held the pre-update generation: {disk}"
        );
        assert!(
            !loaded.iter().any(|url| url == "https://example.test/one")
                && !loaded.iter().any(|url| url == "https://example.test/two"),
            "load_index still returned the pre-update generation: {loaded:?}"
        );
        let later = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert_eq!(later, ["https://example.test/after"]);
        let disk_after = persisted_poc_urls(root.path());
        assert!(disk_after.contains("https://example.test/after"));
        assert!(!disk_after.contains("https://example.test/one"));
    }

    #[test]
    fn published_invalidation_during_return_pause_drops_pre_update_poc_index() {
        let root = trickest_only_fixture();
        let markdown = root.path().join("trickest-cve/2024/CVE-2024-12345.md");
        let _pause = crate::references::install_reference_return_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || lookup_poc("CVE-2024-12345", Some(&loader_root)));
        crate::references::wait_for_reference_return_pause();
        assert!(persisted_poc_urls(root.path()).contains("https://example.test/one"));
        fs::write(&markdown, "https://example.test/after\n").unwrap();
        invalidate_cache_for_root(root.path());
        let disk = persisted_poc_urls(root.path());
        let loaded = load_index(root.path()).lookup("CVE-2024-12345");
        assert!(
            !disk.contains("https://example.test/one")
                && !disk.contains("https://example.test/two"),
            "poc_index.json still held the pre-update generation during the return pause: {disk}"
        );
        assert!(
            !loaded.iter().any(|url| url == "https://example.test/one")
                && !loaded.iter().any(|url| url == "https://example.test/two"),
            "load_index still returned the pre-update generation during the return pause: {loaded:?}"
        );
        crate::references::release_reference_return_pause();
        let racing = loader.join().expect("racing poc lookup");
        assert!(
            racing == ["https://example.test/one", "https://example.test/two"]
                || racing == ["https://example.test/after"],
            "racing return mixed generations: {racing:?}"
        );
        let later = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert_eq!(later, ["https://example.test/after"]);
        let disk_after = persisted_poc_urls(root.path());
        assert!(disk_after.contains("https://example.test/after"));
        assert!(!disk_after.contains("https://example.test/one"));
        assert!(!disk_after.contains("https://example.test/two"));
    }

    #[test]
    fn published_generation_rebuilds_a_stale_poc_index() {
        let root = trickest_only_fixture();
        let first = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(first.iter().any(|url| url == "https://example.test/one"));
        fs::write(
            root.path().join("trickest-cve/2024/CVE-2024-12345.md"),
            "https://example.test/after\n",
        )
        .unwrap();
        let mut stale = PoCIndex::default();
        stale.add("CVE-2024-12345", "https://example.test/one");
        save_index(&stale, root.path()).unwrap();
        crate::references::generation::publish(root.path(), TRICKEST).unwrap();
        invalidate_cache_for_root(root.path());
        let urls = lookup_poc("CVE-2024-12345", Some(root.path()));
        assert!(urls.iter().any(|url| url == "https://example.test/after"));
        assert!(!urls.iter().any(|url| url == "https://example.test/one"));
    }

    #[test]
    fn missing_poc_checkouts_return_empty_index_without_waiting() {
        let root = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let index = build_index(Some(root.path()));
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        assert_eq!(index.size(), 0);
    }

    #[test]
    fn production_none_root_reads_hydrated_poc_cache() {
        let root = trickest_only_fixture();
        let _guard = crate::references::set_references_root(root.path());
        let index = build_index(None);
        assert_eq!(index.size(), 1);
        assert_eq!(
            index.lookup("CVE-2024-12345"),
            ["https://example.test/one", "https://example.test/two"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn idle_in_root_trickest_symlink_returns_without_hanging() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("trickest-real/2024");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("CVE-2024-12345.md"), "https://example.test/one\n").unwrap();
        symlink(
            root.path().join("trickest-real"),
            root.path().join(TRICKEST),
        )
        .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let load_root = root.path().to_path_buf();
        std::thread::spawn(move || {
            let index = build_index(Some(&load_root));
            sender
                .send((index.size(), index.lookup("CVE-2024-12345")))
                .unwrap();
        });
        let result = receiver.recv_timeout(std::time::Duration::from_secs(2));
        let (size, urls) =
            result.expect("build_index hung on an idle in-root trickest-cve symlink");
        assert_eq!(size, 0);
        assert!(urls.is_empty());
        assert!(lookup_poc("CVE-2024-12345", Some(root.path())).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn idle_in_root_mirror_symlink_returns_without_hanging() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let internal = root.path().join("internal-mirror");
        fs::create_dir(&internal).unwrap();
        fs::write(internal.join("CVE-2024-12345.md"), "https://inside.test").unwrap();
        symlink(&internal, root.path().join(MRXN)).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let load_root = root.path().to_path_buf();
        std::thread::spawn(move || {
            let index = build_index(Some(&load_root));
            sender.send(index.size()).unwrap();
        });
        let size = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("build_index hung on an idle in-root penetration-testing-poc symlink");
        assert_eq!(size, 0);
    }
}
