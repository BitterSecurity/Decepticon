//! Bundled and locally cached payload reference search.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{confined_repo, default_cache_root, selected_len};

const REPO_SLUG: &str = "payloads-all-the-things";
const PER_FILE_LIMIT: usize = 40;
const PER_CLASS_LIMIT: usize = 200;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PayloadBundle {
    pub vuln_class: String,
    pub title: String,
    pub payload: String,
    pub notes: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PayloadClassCount {
    pub vuln_class: String,
    pub count: usize,
}

#[derive(Deserialize)]
struct Catalog {
    bundled: Vec<PayloadBundle>,
    directory_classes: HashMap<String, String>,
    skip_directories: HashSet<String>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../assets/payloads.json"))
        .expect("recorded payload catalog is valid JSON")
});

#[derive(Default)]
struct PayloadCache {
    entries: HashMap<PathBuf, (String, Arc<Vec<PayloadBundle>>)>,
}

static CACHE: LazyLock<Mutex<PayloadCache>> = LazyLock::new(|| Mutex::new(PayloadCache::default()));

fn classify_dir(name: &str) -> Option<String> {
    let key = name.trim().to_lowercase();
    if CATALOG.skip_directories.contains(&key) {
        return None;
    }
    if let Some(class) = CATALOG.directory_classes.get(&key) {
        return Some(class.clone());
    }
    let mut slug = String::new();
    for character in key.chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    Some(slug.trim_end_matches('-').to_owned())
}

fn sorted_entries(path: &Path) -> Vec<DirEntry> {
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(DirEntry::file_name);
    entries
}

fn regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

fn intruder_rows(path: &Path, vuln_class: &str) -> Vec<PayloadBundle> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let file_label = path
        .file_stem()
        .map(|name| name.to_string_lossy().replace(['_', '-'], " "))
        .unwrap_or_default();
    let mut rows = Vec::new();
    for raw in text.split(|character| {
        matches!(
            character,
            '\n' | '\r'
                | '\u{000b}'
                | '\u{000c}'
                | '\u{001c}'
                | '\u{001d}'
                | '\u{001e}'
                | '\u{0085}'
                | '\u{2028}'
                | '\u{2029}'
        )
    }) {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("//")
            || line.starts_with("<!--")
            || line.chars().count() > 400
        {
            continue;
        }
        let title = if line.chars().count() > 60 {
            format!(
                "{} — {}",
                file_label,
                line.chars().take(60).collect::<String>()
            )
        } else {
            file_label.clone()
        };
        rows.push(PayloadBundle {
            vuln_class: vuln_class.to_owned(),
            title,
            payload: line.to_owned(),
            notes: format!("Ingested from Intruder/{file_name}"),
            source: "PayloadsAllTheThings".into(),
        });
        if rows.len() >= PER_FILE_LIMIT {
            break;
        }
    }
    rows
}

fn ingested_payloads(repo: &Path) -> Vec<PayloadBundle> {
    let mut rows = Vec::new();
    for child in sorted_entries(repo) {
        let path = child.path();
        if !regular_dir(&path) {
            continue;
        }
        let name = child.file_name().to_string_lossy().into_owned();
        let Some(vuln_class) = classify_dir(&name) else {
            continue;
        };
        let mut class_count = 0;
        let intruder = path.join("Intruder");
        if regular_dir(&intruder) {
            for file in sorted_entries(&intruder) {
                let file_path = file.path();
                if file_path
                    .extension()
                    .is_none_or(|extension| extension != "txt")
                    || !regular_file(&file_path)
                {
                    continue;
                }
                let new_rows = intruder_rows(&file_path, &vuln_class);
                let take = new_rows
                    .len()
                    .min(PER_CLASS_LIMIT.saturating_sub(class_count));
                rows.extend(new_rows.into_iter().take(take));
                class_count += take;
                if class_count >= PER_CLASS_LIMIT {
                    break;
                }
            }
        }
        if class_count < PER_CLASS_LIMIT && regular_file(&path.join("README.md")) {
            rows.push(PayloadBundle {
                vuln_class,
                title: format!("{name} — methodology"),
                payload: format!("{name}/README.md"),
                notes: "See full README.md chapter in the cached repo".into(),
                source: "PayloadsAllTheThings".into(),
            });
        }
    }
    rows
}

fn merge_payload_rows(repo: &Path) -> Arc<Vec<PayloadBundle>> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for row in CATALOG
        .bundled
        .iter()
        .cloned()
        .chain(ingested_payloads(repo))
    {
        if seen.insert((row.vuln_class.clone(), row.payload.clone())) {
            rows.push(row);
        }
    }
    Arc::new(rows)
}

fn payload_stamp(repo: &Path) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
    let mut files = Vec::new();
    for class in sorted_entries(repo) {
        let path = class.path();
        if !regular_dir(&path) {
            continue;
        }
        let intruder = path.join("Intruder");
        if regular_dir(&intruder) {
            for file in sorted_entries(&intruder) {
                files.push(file.path());
            }
        }
        files.push(path.join("README.md"));
    }
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let metadata = fs::metadata(&path).ok();
            let modified = metadata.as_ref().and_then(|item| item.modified().ok());
            let len = metadata.map(|item| item.len()).unwrap_or(0);
            (path, modified, len)
        })
        .collect()
}

pub fn merged_payloads(root: Option<&Path>) -> Arc<Vec<PayloadBundle>> {
    let root = root.map(Path::to_path_buf).or_else(default_cache_root);
    let Some(root) = root else {
        return Arc::new(CATALOG.bundled.clone());
    };
    loop {
        if let Some(repo) = confined_repo(Some(&root), REPO_SLUG) {
            let generation = super::generation::current(&root, REPO_SLUG);
            let cache = CACHE.lock().expect("payload cache mutex");
            if let Some((_, rows)) = cache
                .entries
                .get(&repo)
                .filter(|(cached_generation, _)| *cached_generation == generation)
            {
                return rows.clone();
            }
        }
        let stamp_before = confined_repo(Some(&root), REPO_SLUG).map(|repo| payload_stamp(&repo));
        let Some((repo, generation, rows)) =
            super::generation::stable_snapshot(Some(&root), REPO_SLUG, merge_payload_rows)
        else {
            return Arc::new(CATALOG.bundled.clone());
        };
        let read_stamp = payload_stamp(&repo);
        if stamp_before.as_ref() != Some(&read_stamp) {
            continue;
        }
        if super::generation::current(&root, REPO_SLUG) != generation {
            continue;
        }
        super::pause_reference_insert(Some(&root));
        let mut cache = CACHE.lock().expect("payload cache mutex");
        if super::generation::current(&root, REPO_SLUG) != generation {
            continue;
        }
        super::pause_reference_commit(Some(&root));
        if super::generation::current(&root, REPO_SLUG) != generation
            || payload_stamp(&repo) != read_stamp
        {
            continue;
        }
        cache
            .entries
            .insert(repo.clone(), (generation.clone(), Arc::clone(&rows)));
        if super::generation::current(&root, REPO_SLUG) != generation
            || payload_stamp(&repo) != read_stamp
        {
            cache.entries.remove(&repo);
            continue;
        }
        let fresh = merge_payload_rows(&repo);
        if fresh != rows
            || payload_stamp(&repo) != read_stamp
            || super::generation::current(&root, REPO_SLUG) != generation
        {
            cache.entries.remove(&repo);
            continue;
        }
        cache
            .entries
            .insert(repo.clone(), (generation.clone(), Arc::clone(&fresh)));
        drop(cache);
        super::pause_reference_return(Some(&root));
        if payload_stamp(&repo) != read_stamp
            || super::generation::current(&root, REPO_SLUG) != generation
        {
            CACHE
                .lock()
                .expect("payload cache mutex")
                .entries
                .remove(&repo);
            continue;
        }
        return merge_payload_rows(&repo);
    }
}

pub(super) fn invalidate_cache_for_root(root: &Path) {
    let mut cache = CACHE.lock().expect("payload cache mutex");
    let _ = super::generation::publish(root, REPO_SLUG);
    if let Some(repo) = confined_repo(Some(root), REPO_SLUG) {
        cache.entries.remove(&repo);
    }
}

pub fn search(
    vuln_class: &str,
    keyword: &str,
    limit: i64,
    root: Option<&Path>,
) -> Vec<PayloadBundle> {
    let rows = merged_payloads(root);
    if vuln_class.is_empty() && keyword.is_empty() {
        return rows
            .iter()
            .take(selected_len(rows.len(), limit))
            .cloned()
            .collect();
    }
    let class = vuln_class.to_lowercase();
    let needle = keyword.to_lowercase();
    let matches = |row: &PayloadBundle| {
        (class.is_empty() || row.vuln_class.to_lowercase() == class)
            && (needle.is_empty()
                || format!("{}{}{}", row.title, row.payload, row.notes)
                    .to_lowercase()
                    .contains(&needle))
    };
    let mut selected = Vec::new();
    for row in rows.iter().filter(|row| matches(row)) {
        selected.push(row.clone());
        if selected.len() as i64 >= limit {
            break;
        }
    }
    selected
}

pub fn classes(root: Option<&Path>) -> Vec<PayloadClassCount> {
    let mut counts = BTreeMap::<String, usize>::new();
    for row in merged_payloads(root).iter() {
        *counts.entry(row.vuln_class.clone()).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(vuln_class, count)| PayloadClassCount { vuln_class, count })
        .collect()
}

fn search_value(vuln_class: &str, keyword: &str, limit: i64, root: Option<&Path>) -> Value {
    let rows = search(vuln_class, keyword, limit, root);
    json!({"count":rows.len(),"payloads":rows})
}

fn classes_value(root: Option<&Path>) -> Value {
    let classes = classes(root);
    json!({"count":classes.len(),"classes":classes})
}

fn tool_at(root: Option<PathBuf>) -> ToolRef {
    tool_fn(
        "payload_search",
        "Search bundled and locally cached reference payloads by vulnerability class or keyword.",
        json!({"type":"object","properties":{"vuln_class":{"type":"string","default":""},"keyword":{"type":"string","default":""},"limit":{"type":"integer","default":120}}}),
        move |args, _runtime| {
            let root = root.clone();
            async move {
                let vuln_class = args.get("vuln_class").and_then(Value::as_str).unwrap_or("");
                let keyword = args.get("keyword").and_then(Value::as_str).unwrap_or("");
                let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(120);
                Ok::<_, Fail>(json!(
                    serde_json::to_string_pretty(&search_value(vuln_class, keyword, limit, root.as_deref()))
                        .expect("serializable payloads")
                ))
            }
        },
    )
    .into_ref()
}

pub fn tool() -> ToolRef {
    tool_at(None)
}

pub fn classes_tool() -> ToolRef {
    tool_fn(
        "payload_classes",
        "List vulnerability classes with bundled or locally cached reference payloads.",
        json!({"type":"object","properties":{}}),
        move |_args, _runtime| async move {
            Ok::<_, Fail>(json!(
                serde_json::to_string_pretty(&classes_value(None))
                    .expect("serializable payload classes")
            ))
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    fn cached_fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join(REPO_SLUG);
        for (path, text) in [
            (
                "SQL Injection/Intruder/mysql.txt",
                "' UNION SELECT 1,2,3-- -\n' OR 1=1-- -\n",
            ),
            ("SQL Injection/README.md", "# SQL Injection\n"),
            (
                "SSRF/Intruder/bypass.txt",
                "http://127.0.0.1/\nhttp://localhost/admin\n",
            ),
            ("Novel Class/Intruder/a.txt", "payload-xyz\n"),
            (
                "Methodology and Resources/Intruder/ignored.txt",
                "skip-this-row\n",
            ),
        ] {
            let path = repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        root
    }

    #[test]
    fn publish_window_does_not_return_bundled_only_payloads() {
        let root = cached_fixture();
        let before = merged_payloads(Some(root.path()));
        assert_eq!(before.len(), 66);
        let repo = root.path().join(REPO_SLUG);
        let staging = root.path().join("staging");
        crate::references::generation::copy_checkout(&repo, &staging).unwrap();
        let _pause = crate::references::generation::install_publish_window_pause(root.path());
        let swap_root = root.path().to_path_buf();
        let swap = std::thread::spawn(move || {
            crate::references::generation::swap_published(&swap_root, REPO_SLUG, &staging).unwrap();
        });
        crate::references::generation::wait_for_publish_window_pause(root.path());
        assert!(!repo.exists());
        let load_root = root.path().to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel();
        let loader = std::thread::spawn(move || {
            let rows = merged_payloads(Some(&load_root));
            sender.send(rows.len()).unwrap();
            rows
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "payloads load returned during the publish window"
        );
        crate::references::generation::release_publish_window_pause(root.path());
        swap.join().expect("publish swap");
        let rows = loader.join().expect("payloads load");
        assert_eq!(rows.len(), 66);
        assert_ne!(rows.len(), CATALOG.bundled.len());
        assert!(rows.iter().any(|row| row.payload == "payload-xyz"));
    }

    #[test]
    fn load_racing_hydration_retries_instead_of_reinserting_stale_payloads() {
        let root = cached_fixture();
        let payload_file = root
            .path()
            .join(REPO_SLUG)
            .join("Novel Class/Intruder/a.txt");
        let _pause = crate::references::install_reference_read_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || merged_payloads(Some(&loader_root)));
        crate::references::wait_for_reference_read_pause();
        fs::write(&payload_file, "payload-after\n").unwrap();
        invalidate_cache_for_root(root.path());
        crate::references::release_reference_read_pause();
        let rows = loader.join().expect("racing payloads load");
        assert!(rows.iter().any(|row| row.payload == "payload-after"));
        assert!(!rows.iter().any(|row| row.payload == "payload-xyz"));
        let cached = merged_payloads(Some(root.path()));
        assert!(cached.iter().any(|row| row.payload == "payload-after"));
        assert!(!cached.iter().any(|row| row.payload == "payload-xyz"));
    }

    #[test]
    fn load_racing_hydration_after_generation_recheck_retries_stale_payloads() {
        let root = cached_fixture();
        let payload_file = root
            .path()
            .join(REPO_SLUG)
            .join("Novel Class/Intruder/a.txt");
        let _pause = crate::references::install_reference_insert_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || merged_payloads(Some(&loader_root)));
        crate::references::wait_for_reference_insert_pause();
        fs::write(&payload_file, "payload-after\n").unwrap();
        invalidate_cache_for_root(root.path());
        crate::references::release_reference_insert_pause();
        let rows = loader.join().expect("racing payloads load");
        assert!(rows.iter().any(|row| row.payload == "payload-after"));
        assert!(!rows.iter().any(|row| row.payload == "payload-xyz"));
        let cached = merged_payloads(Some(root.path()));
        assert!(cached.iter().any(|row| row.payload == "payload-after"));
        assert!(!cached.iter().any(|row| row.payload == "payload-xyz"));
    }

    #[test]
    fn load_racing_hydration_after_locked_match_retries_stale_payloads() {
        let root = cached_fixture();
        let payload_file = root
            .path()
            .join(REPO_SLUG)
            .join("Novel Class/Intruder/a.txt");
        let _pause = crate::references::install_reference_commit_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || merged_payloads(Some(&loader_root)));
        crate::references::wait_for_reference_commit_pause();
        fs::write(&payload_file, "payload-after\n").unwrap();
        let invalidate_root = root.path().to_path_buf();
        let invalidator = std::thread::spawn(move || invalidate_cache_for_root(&invalidate_root));
        crate::references::release_reference_commit_pause();
        let rows = loader.join().expect("racing payloads load");
        invalidator.join().expect("payloads invalidation");
        assert!(rows.iter().any(|row| row.payload == "payload-after"));
        assert!(!rows.iter().any(|row| row.payload == "payload-xyz"));
        let cached = merged_payloads(Some(root.path()));
        assert!(cached.iter().any(|row| row.payload == "payload-after"));
        assert!(!cached.iter().any(|row| row.payload == "payload-xyz"));
    }

    #[test]
    fn load_racing_hydration_after_final_reread_retries_stale_payloads() {
        let root = cached_fixture();
        let payload_file = root
            .path()
            .join(REPO_SLUG)
            .join("Novel Class/Intruder/a.txt");
        let _pause = crate::references::install_reference_return_pause(root.path());
        let loader_root = root.path().to_path_buf();
        let loader = std::thread::spawn(move || merged_payloads(Some(&loader_root)));
        crate::references::wait_for_reference_return_pause();
        fs::write(&payload_file, "payload-after\n").unwrap();
        let invalidate_root = root.path().to_path_buf();
        let invalidator = std::thread::spawn(move || invalidate_cache_for_root(&invalidate_root));
        crate::references::release_reference_return_pause();
        let rows = loader.join().expect("racing payloads load");
        invalidator.join().expect("payloads invalidation");
        assert!(rows.iter().any(|row| row.payload == "payload-after"));
        assert!(!rows.iter().any(|row| row.payload == "payload-xyz"));
        let cached = merged_payloads(Some(root.path()));
        assert!(cached.iter().any(|row| row.payload == "payload-after"));
        assert!(!cached.iter().any(|row| row.payload == "payload-xyz"));
    }

    #[test]
    fn python_recorded_search_and_class_counts_match() {
        let expected: Value =
            serde_json::from_str(include_str!("../../fixtures/payload_search_cases.json")).unwrap();
        let root = cached_fixture();
        let path = Some(root.path());
        assert_eq!(CATALOG.bundled.len(), 61);
        for (name, actual) in [
            ("all", search_value("", "", 120, path)),
            ("ssrf", search_value("ssrf", "", 120, path)),
            ("keyword", search_value("", "localhost", 120, path)),
            ("limited", search_value("sqli", "", 3, path)),
            ("novel", search_value("novel-class", "", 120, path)),
            ("classes", classes_value(path)),
        ] {
            assert_eq!(actual, expected[name], "{name}");
        }
    }

    #[test]
    fn filtered_and_unfiltered_limit_edges_match_python() {
        let root = cached_fixture();
        let path = Some(root.path());
        assert!(search("", "", 0, path).is_empty());
        assert_eq!(search("", "", -1, path).len(), 65);
        assert_eq!(search("sqli", "", 0, path).len(), 1);
        assert_eq!(search("sqli", "", -1, path).len(), 1);
        assert!(search("missing", "", 120, path).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn cached_descendant_symlinks_cannot_add_payloads() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = root.path().join(REPO_SLUG);
        let intruder = repo.join("SSRF/Intruder");
        fs::create_dir_all(&intruder).unwrap();
        let outside_file = outside.path().join("payload.txt");
        fs::write(&outside_file, "outside-payload").unwrap();
        symlink(outside_file, intruder.join("leak.txt")).unwrap();
        symlink(outside.path(), repo.join("External")).unwrap();
        assert_eq!(merged_payloads(Some(root.path())).len(), 61);
    }

    #[tokio::test]
    async fn exploit_graph_executes_payload_search() {
        let root = tempfile::tempdir().unwrap();
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "payload_search",
                        json!({"vuln_class":"ssrf","keyword":"IMDSv2 token","limit":1}),
                        "payload-1",
                    )],
                ),
                json!("Reference checked."),
            ])),
            role: "exploit".into(),
            system_prompt: "Read payloads as reference data.".into(),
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
            .invoke(json!({"messages":[{"role":"user","content":"Find a reference payload"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("payload-1")
            })
            .unwrap();
        let text = messages::content_text(reply);
        let body = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .expect("Harness marks payload data as untrusted");
        let payload: Value = serde_json::from_str(body).unwrap();
        assert_eq!(payload["count"], 1);
        assert_eq!(payload["payloads"][0]["title"], "AWS IMDSv2 token");
    }
}
