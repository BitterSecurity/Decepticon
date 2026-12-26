//! Local kill-chain reference tool ported from the OSS reference catalog.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{default_cache_root, selected_len};

const FALLBACK: &str = include_str!("../../assets/references/killchain.yaml");
static FALLBACK_ENTRIES: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let mut entries: Vec<Entry> = serde_yaml::from_str(FALLBACK).expect("bundled kill-chain YAML");
    for entry in &mut entries {
        entry.phase = normalize_phase(&entry.phase);
        entry.source = "fallback".into();
    }
    entries
});
static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(#{1,6})\s+(.*?)\s*#*\s*$").expect("markdown heading expression")
});
static MARKDOWN_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").expect("markdown link expression"));

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub phase: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub source: String,
}

const CANONICAL: [&str; 15] = [
    "recon",
    "weaponization",
    "delivery",
    "exploitation",
    "persistence",
    "privilege-escalation",
    "defense-evasion",
    "credential-access",
    "discovery",
    "lateral-movement",
    "collection",
    "command-and-control",
    "exfiltration",
    "impact",
    "misc",
];

const ALIASES: &[(&str, &str)] = &[
    ("reconnaissance", "recon"),
    ("recon", "recon"),
    ("osint", "recon"),
    ("scanning", "recon"),
    ("enumeration", "recon"),
    ("weaponization", "weaponization"),
    ("initial access", "delivery"),
    ("delivery", "delivery"),
    ("exploitation", "exploitation"),
    ("exploit", "exploitation"),
    ("persistence", "persistence"),
    ("privilege escalation", "privilege-escalation"),
    ("priv esc", "privilege-escalation"),
    ("privesc", "privilege-escalation"),
    ("defense evasion", "defense-evasion"),
    ("evasion", "defense-evasion"),
    ("credential access", "credential-access"),
    ("credential dumping", "credential-access"),
    ("password cracking", "credential-access"),
    ("credentials", "credential-access"),
    ("discovery", "discovery"),
    ("internal recon", "discovery"),
    ("lateral movement", "lateral-movement"),
    ("lateral", "lateral-movement"),
    ("pivoting", "lateral-movement"),
    ("collection", "collection"),
    ("command and control", "command-and-control"),
    ("c2", "command-and-control"),
    ("command & control", "command-and-control"),
    ("exfiltration", "exfiltration"),
    ("exfil", "exfiltration"),
    ("impact", "impact"),
    ("post exploitation", "persistence"),
];

pub fn normalize_phase(raw: &str) -> String {
    if CANONICAL.contains(&raw) {
        return raw.into();
    }
    let lowered = raw.trim().to_lowercase();
    if CANONICAL.contains(&lowered.as_str()) {
        return lowered;
    }
    let spaced = lowered.replace('-', " ");
    if let Some((_, canonical)) = ALIASES.iter().find(|(alias, _)| *alias == spaced) {
        return (*canonical).into();
    }
    let key = lowered
        .chars()
        .filter(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, ' ' | '&')
        })
        .collect::<String>();
    let key = key.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((_, canonical)) = ALIASES.iter().find(|(alias, _)| *alias == key) {
        return (*canonical).into();
    }
    if let Some((_, canonical)) = ALIASES.iter().find(|(alias, _)| key.contains(alias)) {
        return (*canonical).into();
    }
    let slug = key
        .split(|character: char| !character.is_ascii_lowercase() && !character.is_ascii_digit())
        .filter(|chunk| !chunk.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() { "misc".into() } else { slug }
}

fn parse_readme(repo: &Path) -> Vec<Entry> {
    let Ok(readme) = repo.join("README.md").canonicalize() else {
        return Vec::new();
    };
    if !readme.starts_with(repo) {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(readme) else {
        return Vec::new();
    };
    let readme = String::from_utf8_lossy(&bytes);
    let mut headings = Vec::new();
    let mut entries = Vec::new();
    for line in readme.lines() {
        if let Some(capture) = HEADING.captures(line) {
            let depth = capture[1].len();
            headings.truncate(depth - 1);
            headings.push(capture[2].trim().to_owned());
            continue;
        }
        let row = line.trim();
        let Some(link) = MARKDOWN_LINK.captures(row) else {
            continue;
        };
        let name = link[1].trim();
        let url = link[2].trim();
        if name.is_empty() || !url.starts_with("http") {
            continue;
        }
        let phase = headings
            .iter()
            .rev()
            .map(|heading| normalize_phase(heading))
            .find(|candidate| candidate != "misc" && CANONICAL.contains(&candidate.as_str()))
            .unwrap_or_else(|| "misc".into());
        let rest = &row[link.get(0).expect("matched link").end()..];
        entries.push(Entry {
            name: name.into(),
            phase,
            description: rest
                .trim_start_matches([' ', '-', ':', '|'])
                .chars()
                .take(200)
                .collect(),
            url: url.into(),
            source: "redteam-tools".into(),
        });
    }
    entries
}

pub fn load_entries(root: Option<&Path>) -> Vec<Entry> {
    let mut entries = FALLBACK_ENTRIES.clone();
    let mut seen: HashSet<_> = entries
        .iter()
        .map(|entry| (entry.name.to_lowercase(), entry.phase.clone()))
        .collect();
    let Some(root) = root.map(Path::to_path_buf).or_else(default_cache_root) else {
        return entries;
    };
    if let Some((_, _, overlay)) =
        super::generation::stable_snapshot(Some(&root), "redteam-tools", parse_readme)
    {
        for entry in overlay {
            if seen.insert((entry.name.to_lowercase(), entry.phase.clone())) {
                entries.push(entry);
            }
        }
    }
    entries
}

pub fn lookup(phase: &str, limit: i64, root: Option<&Path>) -> Vec<Entry> {
    let target = normalize_phase(phase);
    let mut entries: Vec<_> = load_entries(root)
        .into_iter()
        .filter(|entry| entry.phase == target)
        .collect();
    entries.sort_by_key(|entry| (entry.source != "fallback", entry.name.to_lowercase()));
    entries.truncate(selected_len(entries.len(), limit));
    entries
}

pub fn suggest(objective: &str, limit: i64, root: Option<&Path>) -> Vec<Entry> {
    if objective.is_empty() {
        return Vec::new();
    }
    let lowered = objective.to_lowercase();
    let terms: Vec<_> = lowered
        .split_whitespace()
        .filter(|term| term.chars().count() > 2)
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<_> = load_entries(root)
        .into_iter()
        .filter_map(|entry| {
            let haystack =
                format!("{} {} {}", entry.name, entry.description, entry.phase).to_lowercase();
            let hits = terms
                .iter()
                .filter(|term| haystack.contains(**term))
                .count();
            (hits > 0).then_some((hits, entry))
        })
        .collect();
    scored.sort_by(|(left_hits, left), (right_hits, right)| {
        right_hits
            .cmp(left_hits)
            .then_with(|| (right.source != "fallback").cmp(&(left.source != "fallback")))
    });
    scored.truncate(selected_len(scored.len(), limit));
    scored.into_iter().map(|(_, entry)| entry).collect()
}

pub fn tool() -> ToolRef {
    tool_fn(
        "killchain_lookup",
        "List red-team tools for a MITRE ATT&CK kill-chain phase from the local catalog and cached RedTeam-Tools reference.",
        json!({"type":"object","properties":{"phase":{"type":"string"},"limit":{"type":"integer","default":20}},"required":["phase"]}),
        |args, _runtime| async move {
            let phase = args.get("phase").and_then(Value::as_str).unwrap_or("");
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20);
            let entries = lookup(phase, limit, None);
            let payload = json!({"phase":phase,"count":entries.len(),"tools":entries});
            Ok::<_, Fail>(json!(serde_json::to_string_pretty(&payload).expect("serializable entries")))
        },
    )
    .into_ref()
}

pub fn suggest_tool() -> ToolRef {
    tool_fn(
        "killchain_suggest",
        "Suggest red-team tools for an objective from the local kill-chain catalog and cached RedTeam-Tools reference.",
        json!({"type":"object","properties":{"objective":{"type":"string"},"limit":{"type":"integer","default":10}},"required":["objective"]}),
        |args, _runtime| async move {
            let objective = args.get("objective").and_then(Value::as_str).unwrap_or("");
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(10);
            let entries = suggest(objective, limit, None);
            let payload = json!({"objective":objective,"count":entries.len(),"tools":entries});
            Ok::<_, Fail>(json!(serde_json::to_string_pretty(&payload).expect("serializable entries")))
        },
    )
    .into_ref()
}

pub fn tools_for_role(role: &str) -> Vec<ToolRef> {
    if matches!(role, "recon" | "postexploit" | "ad_operator" | "phisher") {
        vec![tool()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentBuild, build_agent, roles};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde::Deserialize;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    #[derive(Deserialize)]
    struct Normalization {
        input: String,
        expected: String,
    }

    #[derive(Deserialize)]
    struct Case {
        operation: String,
        input: String,
        limit: i64,
        overlay: bool,
        expected: Value,
    }

    #[derive(Deserialize)]
    struct Fixture {
        source_sha256: String,
        normalize: Vec<Normalization>,
        cases: Vec<Case>,
    }

    #[test]
    fn python_recorded_killchain_lookup_matches_local_and_cached_sources() {
        let fixture: Fixture =
            serde_json::from_str(include_str!("../../fixtures/killchain_cases.json")).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(FALLBACK.as_bytes())),
            fixture.source_sha256
        );
        assert_eq!(fixture.normalize.len(), 39);
        assert_eq!(fixture.cases.len(), 8);
        for case in fixture.normalize {
            assert_eq!(
                normalize_phase(&case.input),
                case.expected,
                "{}",
                case.input
            );
        }
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("redteam-tools");
        std::fs::create_dir(&repo).unwrap();
        let readme = "# RedTeam-Tools\n## Recon\n- [customreconthing](https://example.com/crt) — does recon stuff\n- [nmap](https://example.com/duplicate) — duplicate fallback\n## Privilege Escalation\n- [weirdprivesc](https://example.com/wpe) — escalates weirdly\n";
        for case in fixture.cases {
            if case.overlay {
                std::fs::write(repo.join("README.md"), readme).unwrap();
            } else {
                let _ = std::fs::remove_file(repo.join("README.md"));
            }
            let actual = if case.operation == "lookup" {
                lookup(&case.input, case.limit, Some(root.path()))
            } else {
                suggest(&case.input, case.limit, Some(root.path()))
            };
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                case.expected,
                "{} {} overlay={}",
                case.operation,
                case.input,
                case.overlay
            );
        }
    }

    #[test]
    fn only_python_default_killchain_roles_receive_the_tool() {
        for role in ["recon", "postexploit", "ad_operator", "phisher"] {
            let tools = tools_for_role(role);
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].name(), "killchain_lookup");
        }
        assert!(tools_for_role("finding_reporter").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn cached_reference_cannot_read_a_symlink_outside_its_repo() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("redteam-tools")).unwrap();
        std::fs::write(
            outside.path().join("README.md"),
            "# Recon\n- [outside](https://example.com/outside)\n",
        )
        .unwrap();
        symlink(
            outside.path().join("README.md"),
            root.path().join("redteam-tools/README.md"),
        )
        .unwrap();
        assert!(
            lookup("recon", 100, Some(root.path()))
                .iter()
                .all(|entry| entry.name != "outside")
        );
    }

    #[tokio::test]
    async fn recon_graph_executes_registered_killchain_lookup() {
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "killchain_lookup",
                        json!({"phase":"recon","limit":3}),
                        "killchain-recon",
                    )],
                ),
                json!("Reference checked."),
            ])),
            role: "recon".into(),
            system_prompt: "Use the local kill-chain catalog.".into(),
            backend: backend.clone(),
            subagents: vec![],
            tools: roles::standard_tools("recon", &[], &[], &[], &backend),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Find recon tools"}]}))
            .await
            .unwrap()
            .value;
        let reply = result["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("killchain-recon")
            })
            .unwrap();
        let text = messages::content_text(reply);
        let body = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .expect("Harness marks reference data as untrusted");
        let payload: Value = serde_json::from_str(body).unwrap();
        assert_eq!(payload["phase"], "recon");
        assert_eq!(payload["count"], 3);
        assert_eq!(payload["tools"][0]["name"], "amass");
    }

    fn overlay_fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("redteam-tools");
        std::fs::create_dir(&repo).unwrap();
        std::fs::write(
            repo.join("README.md"),
            "# RedTeam-Tools\n## Recon\n- [customreconthing](https://example.com/crt) — does recon stuff\n",
        )
        .unwrap();
        root
    }

    struct ReferencesRootGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl Drop for ReferencesRootGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe {
                    std::env::set_var("DECEPTICON_REFERENCES_ROOT", value);
                },
                None => unsafe {
                    std::env::remove_var("DECEPTICON_REFERENCES_ROOT");
                },
            }
        }
    }

    fn set_references_root(root: &Path) -> ReferencesRootGuard {
        let previous = std::env::var_os("DECEPTICON_REFERENCES_ROOT");
        unsafe {
            std::env::set_var("DECEPTICON_REFERENCES_ROOT", root);
        }
        ReferencesRootGuard { previous }
    }

    #[test]
    fn publish_window_does_not_return_fallback_only_killchain() {
        let root = overlay_fixture();
        let before = load_entries(Some(root.path()));
        assert!(before.iter().any(|entry| entry.name == "customreconthing"));
        let repo = root.path().join("redteam-tools");
        let staging = root.path().join("staging");
        crate::references::generation::copy_checkout(&repo, &staging).unwrap();
        let _pause = crate::references::generation::install_publish_window_pause(root.path());
        let swap_root = root.path().to_path_buf();
        let swap = std::thread::spawn(move || {
            crate::references::generation::swap_published(&swap_root, "redteam-tools", &staging)
                .unwrap();
        });
        crate::references::generation::wait_for_publish_window_pause(root.path());
        assert!(!repo.exists());
        let load_root = root.path().to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel();
        let loader = std::thread::spawn(move || {
            let entries = load_entries(Some(&load_root));
            sender.send(entries.len()).unwrap();
            entries
        });
        let returned_during_window = receiver
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_ok();
        crate::references::generation::release_publish_window_pause(root.path());
        swap.join().expect("publish swap");
        let entries = loader.join().expect("killchain load");
        assert!(
            !returned_during_window,
            "killchain load returned during the publish window"
        );
        assert_eq!(entries.len(), before.len());
        assert!(entries.iter().any(|entry| entry.name == "customreconthing"));
    }

    #[test]
    fn missing_redteam_tools_returns_fallback_without_waiting() {
        let root = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let entries = load_entries(Some(root.path()));
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        assert_eq!(entries.len(), FALLBACK_ENTRIES.len());
        assert!(entries.iter().all(|entry| entry.source == "fallback"));
    }

    #[test]
    fn production_none_root_reads_hydrated_killchain_cache() {
        let root = overlay_fixture();
        let _guard = set_references_root(root.path());
        let entries = load_entries(None);
        assert!(entries.iter().any(|entry| entry.name == "customreconthing"));
        assert!(
            lookup("recon", 100, None)
                .iter()
                .any(|entry| entry.name == "customreconthing")
        );
    }
}
