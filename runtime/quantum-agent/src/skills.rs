//! Decepticon's role-specific skill catalog and full-body loader over Harness skills state.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use quantum_agent_harness::agents::{
    Fut, HookOut, Middleware, ModelCall, ModelResult, Next, append_to_system,
};
use quantum_agent_harness::backends::{BackendCx, CompositeBackend, FilesystemBackend};
use quantum_agent_harness::middleware::SkillsMiddleware;
use quantum_agent_harness::middleware::skills::{SkillSource, derive_source_label};
use quantum_agent_harness::prelude::{BackendRef, Fail, NodeCtx, StateKey, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::pycompat::py_repr;
use serde::Deserialize;
use serde_json::{Map, Value, json};

const PROMPT: &str = include_str!("../decepticon_skills_prompt.txt");
const TOOL_DESCRIPTION: &str = "Load a Decepticon skill file (full body, no line-limit truncation). Use this for skill markdown instead of read_file. skill_path may be an exact /skills/.../*.md path, a relative path under /skills/, or a unique skill slug. include_siblings lists sibling markdown files.";

#[derive(Deserialize)]
struct SourceContract {
    source_commit: String,
    roles: BTreeMap<String, Vec<String>>,
    benchmark_roles: Vec<String>,
}

fn source_contract() -> SourceContract {
    serde_json::from_str(include_str!("../skill_sources.json")).expect("skill source contract")
}

fn truthy(value: Option<&str>) -> bool {
    let value = value.unwrap_or("").trim().to_ascii_lowercase();
    !matches!(value.as_str(), "" | "0" | "false" | "no" | "off")
}

pub fn sources_for_role(role: &str) -> Result<Vec<String>, Fail> {
    let contract = source_contract();
    if contract.source_commit != crate::slots::builtin_slot_contract().source_commit {
        return Err(Fail::Py(
            "ValueError",
            "skill sources and middleware slots came from different Python baselines".into(),
        ));
    }
    let mut sources = contract
        .roles
        .get(role)
        .cloned()
        .ok_or_else(|| Fail::Py("ValueError", format!("no skill sources for role: {role}")))?;
    if contract.benchmark_roles.iter().any(|item| item == role)
        && truthy(std::env::var("BENCHMARK_MODE").ok().as_deref())
    {
        sources.push("/skills/benchmark/".into());
    }
    Ok(sources)
}

fn default_root() -> PathBuf {
    std::env::var_os("DECEPTICON_SKILLS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packages/decepticon/decepticon/skills")
        })
}

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn parse_comma_field(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(text)) => text
            .replace(',', " ")
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => py_repr(other),
            })
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect(),
        _ => vec![],
    }
}

fn format_catalog(skills: &[Value], sources: &[String]) -> String {
    if skills.is_empty() {
        let paths = sources
            .iter()
            .map(|source| format!("`{source}`"))
            .collect::<Vec<_>>()
            .join(", ");
        return format!("(No skills loaded. Skill sources: {paths})");
    }
    let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for skill in skills {
        let group = skill
            .pointer("/metadata/subdomain")
            .and_then(Value::as_str)
            .unwrap_or("general");
        groups.entry(group.to_string()).or_default().push(skill);
    }
    let mut lines = Vec::new();
    for (subdomain, mut group) in groups {
        let header = subdomain
            .replace('-', " ")
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |first| {
                    first
                        .to_uppercase()
                        .chain(chars.flat_map(char::to_lowercase))
                        .collect()
                })
            })
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("#### {header}"));
        group.sort_by_key(|skill| str_field(skill, "name"));
        for skill in group {
            let mitre = parse_comma_field(skill.pointer("/metadata/mitre_attack"));
            let tags = if mitre.is_empty() {
                String::new()
            } else {
                format!(" [{}]", mitre.join(", "))
            };
            lines.push(format!(
                "- **{}**: {}{tags}",
                str_field(skill, "name"),
                str_field(skill, "description")
            ));
            let when = str_field(&skill["metadata"], "when_to_use");
            if !when.is_empty() {
                lines.push(format!("  triggers: {when}"));
            }
            lines.push(format!("  `load_skill(\"{}\")`", str_field(skill, "path")));
        }
        lines.push(String::new());
    }
    lines.join("\n")
}

fn format_locations(sources: &[String]) -> String {
    let last = sources.len().saturating_sub(1);
    sources
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let label = derive_source_label(&SkillSource {
                path: path.clone(),
                label: None,
            });
            let priority = if index == last {
                " (higher priority)"
            } else {
                ""
            };
            format!("**{label} Skills**: `{path}`{priority}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_prompt(skills: &[Value], sources: &[String]) -> String {
    // Python `str.format` substitutes the two placeholders once. Catalog text
    // is inserted afterward, so literal braces inside skill metadata remain data.
    PROMPT
        .replace("{skills_locations}", &format_locations(sources))
        .replace("{skills_list}", &format_catalog(skills, sources))
}

#[derive(Clone, Debug)]
struct SkillRecord {
    id: String,
    slug: String,
    name: String,
}

fn yaml_scalar_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::Null => Some(String::new()),
        serde_yaml::Value::Bool(flag) => Some(flag.to_string()),
        serde_yaml::Value::Number(number) => Some(number.to_string()),
        serde_yaml::Value::String(text) => Some(text.clone()),
        _ => None,
    }
}

fn frontmatter_fields(text: &str) -> HashMap<String, String> {
    let Ok((mapping, _)) = crate::skill_audit::parse_frontmatter(text) else {
        return HashMap::new();
    };
    mapping
        .into_iter()
        .filter_map(|(key, value)| {
            let serde_yaml::Value::String(key) = key else {
                return None;
            };
            Some((key, yaml_scalar_string(&value)?))
        })
        .collect()
}

fn registry(root: &Path) -> std::io::Result<Vec<SkillRecord>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<SkillRecord>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                walk(root, &path, out)?;
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let rel = path.strip_prefix(root).expect("root prefix");
                let id = format!("/skills/{}", rel.to_string_lossy().replace('\\', "/"));
                let slug = if path.file_name().is_some_and(|name| name == "SKILL.md") {
                    path.parent()
                        .and_then(Path::file_name)
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    path.file_stem()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                let fields = frontmatter_fields(&text);
                let name = fields
                    .get("name")
                    .filter(|n| !n.is_empty())
                    .cloned()
                    .unwrap_or_else(|| slug.clone());
                out.push(SkillRecord { id, slug, name });
            }
        }
        Ok(())
    }
    let mut records = Vec::new();
    walk(root, root, &mut records)?;
    records.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(records)
}

fn normalize_slug(text: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in text.trim().to_lowercase().chars() {
        if ch.is_whitespace() || ch == '_' {
            if !dash {
                out.push('-');
                dash = true;
            }
        } else {
            out.push(ch);
            dash = false;
        }
    }
    out.trim_matches('-').to_string()
}

// `difflib.SequenceMatcher.ratio` for short skill slugs. Its autojunk rule
// does not apply below 200 characters, and the registry slugs are shorter.
fn similarity(left: &str, right: &str) -> f64 {
    fn matching(a: &[char], b: &[char]) -> usize {
        let mut best = (0, 0, 0);
        for i in 0..a.len() {
            for j in 0..b.len() {
                let mut length = 0;
                while i + length < a.len() && j + length < b.len() && a[i + length] == b[j + length]
                {
                    length += 1;
                }
                if length > best.2 {
                    best = (i, j, length);
                }
            }
        }
        let (i, j, length) = best;
        if length == 0 {
            return 0;
        }
        matching(&a[..i], &b[..j]) + length + matching(&a[i + length..], &b[j + length..])
    }
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    2.0 * matching(&a, &b) as f64 / (a.len() + b.len()) as f64
}

fn allowed(path: &str, sources: &[String]) -> bool {
    sources.is_empty()
        || sources
            .iter()
            .any(|source| path.starts_with(source.trim_end_matches('/')))
}

fn valid_path(path: &str, sources: &[String]) -> Result<(), String> {
    let repr = py_repr(&json!(path));
    if !path.starts_with("/skills/") {
        return Err(format!(
            "[load_skill error] Path must start with /skills/. For non-skill files use read_file. Got: {repr}"
        ));
    }
    if !path.ends_with(".md") {
        return Err(format!(
            "[load_skill error] Skill files must be markdown (.md). Got: {repr}"
        ));
    }
    if path.split('/').any(|part| part == "..") {
        return Err(format!(
            "[load_skill error] Path traversal not allowed: {repr}"
        ));
    }
    if !allowed(path, sources) {
        return Err(format!(
            "[load_skill error] This agent may only load skills from: {}. Got: {repr}",
            sources.join(", ")
        ));
    }
    Ok(())
}

fn ambiguous(query: &str, records: &[&SkillRecord]) -> String {
    let mut lines = vec![format!(
        "[load_skill error] Ambiguous skill query {}. Use one of these exact paths:",
        py_repr(&json!(query))
    )];
    lines.extend(records.iter().map(|record| format!("- {}", record.id)));
    lines.join("\n")
}

fn resolve_query(
    query: &str,
    sources: &[String],
    records: &[SkillRecord],
) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("[load_skill error] skill_path must be a non-empty string.".into());
    }
    if query.starts_with("/skills/") {
        valid_path(query, sources)?;
        return Ok(query.into());
    }
    if query.contains('\\') || query.split('/').any(|part| part == "..") {
        return Err(format!(
            "[load_skill error] Unsafe skill query rejected: {}",
            py_repr(&json!(query))
        ));
    }
    let relative = query.trim_start_matches('/');
    if !relative.starts_with("skills/") && relative.contains('/') {
        let candidate = format!("/skills/{relative}");
        if valid_path(&candidate, sources).is_ok() {
            return Ok(candidate);
        }
        if !candidate.ends_with(".md") {
            let skill = format!("{}/SKILL.md", candidate.trim_end_matches('/'));
            if valid_path(&skill, sources).is_ok() {
                return Ok(skill);
            }
        }
    }
    let pool: Vec<&SkillRecord> = records.iter().filter(|r| allowed(&r.id, sources)).collect();
    let normalized = normalize_slug(query.trim_end_matches(".md").trim_end_matches("/SKILL"));
    for matches in [
        pool.iter()
            .copied()
            .filter(|r| r.slug == normalized)
            .collect::<Vec<_>>(),
        pool.iter()
            .copied()
            .filter(|r| normalize_slug(&r.name) == normalized)
            .collect::<Vec<_>>(),
    ] {
        if matches.len() == 1 {
            return Ok(matches[0].id.clone());
        }
        if matches.len() > 1 {
            return Err(ambiguous(query, &matches));
        }
    }
    let mut by_slug = BTreeMap::new();
    for record in pool {
        by_slug.insert(record.slug.as_str(), record);
    }
    let mut fuzzy = by_slug
        .into_iter()
        .filter_map(|(slug, record)| {
            let score = similarity(&normalized, slug);
            (score >= 0.7).then_some((score, slug, record))
        })
        .collect::<Vec<_>>();
    fuzzy.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(a.1)));
    let matches = fuzzy
        .into_iter()
        .take(5)
        .map(|(_, _, record)| record)
        .collect::<Vec<_>>();
    if matches.len() == 1 {
        return Ok(matches[0].id.clone());
    }
    if !matches.is_empty() {
        return Err(ambiguous(query, &matches));
    }
    Err(format!(
        "[load_skill error] Skill not found for query: {}",
        py_repr(&json!(query))
    ))
}

fn skill_body(path: &str, raw: &str) -> (Vec<String>, String, String) {
    let (body, fields) = match crate::skill_audit::parse_frontmatter(raw) {
        Ok((_, body)) => (body, frontmatter_fields(raw)),
        Err(_) => (raw.to_owned(), HashMap::new()),
    };
    let (base, filename) = path.rsplit_once('/').unwrap_or(("/", path));
    let stem = filename.strip_suffix(".md").unwrap_or(filename);
    let name = fields
        .get("name")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(stem);
    let description = fields
        .get("description")
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    let header = if description.is_empty() {
        format!("Base directory for this skill: {base}\nSkill: {name}")
    } else {
        format!("Base directory for this skill: {base}\nSkill: {name} — {description}")
    };
    (
        vec![
            header,
            String::new(),
            body.trim_end().to_string(),
            String::new(),
        ],
        base.to_string(),
        filename.to_string(),
    )
}

async fn markdown_names(backend: &BackendRef, cx: &mut BackendCx, directory: &str) -> Vec<String> {
    let Ok(result) = backend.ls(cx, directory).await else {
        return Vec::new();
    };
    let mut names = result
        .entries
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| !entry.is_dir)
        .filter_map(|entry| entry.path.rsplit('/').next().map(str::to_string))
        .filter(|name| name.ends_with(".md"))
        .collect::<Vec<_>>();
    names.sort();
    names
}

async fn load_skill(
    query: &str,
    include_siblings: bool,
    sources: &[String],
    records: &[SkillRecord],
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> String {
    let path = match resolve_query(query, sources, records) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let downloaded = backend
        .download_files(cx, std::slice::from_ref(&path))
        .await;
    let Some(response) = downloaded.first() else {
        return format!("[load_skill error] Skill not found: {path} (empty backend response)");
    };
    let Some(content) = response.content.as_deref() else {
        let error = response
            .error
            .as_deref()
            .unwrap_or("empty backend response");
        return format!("[load_skill error] Skill not found: {path} ({error})");
    };
    let Ok(raw) = std::str::from_utf8(content) else {
        return format!(
            "[load_skill error] Skill not found: {path} (backend returned non-string content)"
        );
    };
    let (mut sections, base, filename) = skill_body(&path, raw);
    let refs_dir = format!("{}/references", base.trim_end_matches('/'));
    let references = markdown_names(backend, cx, &refs_dir).await;
    if !references.is_empty() {
        sections.push("---".into());
        sections.push("References (load with `load_skill` or `read_file`):".into());
        sections.extend(references.iter().map(|name| format!("- {refs_dir}/{name}")));
        sections.push(String::new());
    }
    if include_siblings {
        let siblings = markdown_names(backend, cx, &base)
            .await
            .into_iter()
            .filter(|name| name != &filename)
            .collect::<Vec<_>>();
        if !siblings.is_empty() {
            sections.push("---".into());
            sections.push("Related sub-skills in this directory (load with `load_skill`):".into());
            sections.extend(siblings.iter().map(|name| format!("- {base}/{name}")));
            sections.push(String::new());
        }
    }
    format!("{}\n", sections.join("\n").trim_end())
}

pub struct DecepticonSkillsMiddleware {
    inner: SkillsMiddleware,
    sources: Vec<String>,
    loader: ToolRef,
}

impl DecepticonSkillsMiddleware {
    pub fn for_role(backend: BackendRef, role: &str) -> Result<Self, Fail> {
        let root = default_root();
        if !root.is_dir() {
            return Err(Fail::Py(
                "FileNotFoundError",
                format!("Decepticon skills root does not exist: {}", root.display()),
            ));
        }
        let sources = sources_for_role(role)?;
        let skill_backend: BackendRef = Arc::new(CompositeBackend::new(
            backend,
            vec![(
                "/skills/".into(),
                Arc::new(FilesystemBackend::new(&root, true)),
            )],
        ));
        let records = Arc::new(registry(&root).map_err(|error| {
            Fail::Py("OSError", format!("cannot load skill registry: {error}"))
        })?);
        let tool_backend = skill_backend.clone();
        let tool_sources = sources.clone();
        let loader = tool_fn(
            "load_skill",
            TOOL_DESCRIPTION,
            json!({
                "type":"object",
                "properties":{
                    "skill_path":{"type":"string"},
                    "include_siblings":{"type":"boolean","default":false}
                },
                "required":["skill_path"]
            }),
            move |arguments, runtime| {
                let backend = tool_backend.clone();
                let sources = tool_sources.clone();
                let records = records.clone();
                async move {
                    let query = arguments
                        .get("skill_path")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let include_siblings = arguments
                        .get("include_siblings")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let mut cx = BackendCx::new(
                        &runtime.state,
                        runtime.store(),
                        runtime.ctx.context().cloned(),
                    );
                    Ok::<_, Fail>(
                        load_skill(
                            query,
                            include_siblings,
                            &sources,
                            &records,
                            &backend,
                            &mut cx,
                        )
                        .await,
                    )
                }
            },
        )
        .into_ref();
        let inner = SkillsMiddleware::new(
            skill_backend,
            sources.iter().cloned().map(SkillSource::from).collect(),
        )
        .with_system_prompt(None)?;
        Ok(Self {
            inner,
            sources,
            loader,
        })
    }
}

impl Middleware for DecepticonSkillsMiddleware {
    fn name(&self) -> String {
        "DecepticonSkillsMiddleware".into()
    }
    fn tools(&self) -> Vec<ToolRef> {
        vec![self.loader.clone()]
    }
    fn channels(&self) -> Vec<(String, StateKey)> {
        self.inner.channels()
    }
    fn private_keys(&self) -> Vec<String> {
        self.inner.private_keys()
    }
    fn omit_from_output(&self) -> Vec<String> {
        self.inner.omit_from_output()
    }
    fn skill_sources(&self) -> Option<Vec<String>> {
        self.inner.skill_sources()
    }
    fn has_before_agent(&self) -> bool {
        self.inner.has_before_agent()
    }
    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        self.inner.before_agent(state, ctx)
    }
    fn has_before_model(&self) -> bool {
        self.inner.has_before_model()
    }
    fn before_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        self.inner.before_model(state, ctx)
    }
    fn has_wrap_model_call(&self) -> bool {
        true
    }
    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        let skills = request
            .state
            .get("skills_metadata")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        request.system = Some(append_to_system(
            request.system.as_ref(),
            &render_prompt(&skills, &self.sources),
        ));
        self.inner.wrap_model_call(request, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_python_catalog_cases_match() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../skill_catalog_cases.json")).expect("cases");
        let sources = vec!["/skills/standard/recon/".into(), "/skills/shared/".into()];
        for case in cases {
            let skills = case["skills"].as_array().expect("skills");
            assert_eq!(format_catalog(skills, &sources), case["formatted"]);
        }
    }

    #[test]
    fn recorded_python_resolution_cases_match() {
        let fixture: Value = serde_json::from_str(include_str!("../skill_resolution_cases.json"))
            .expect("resolution cases");
        assert_eq!(fixture["source_commit"], source_contract().source_commit);
        let root = default_root();
        let records = registry(&root).expect("registry");
        assert!(records.len() > 300);
        let sources = sources_for_role("recon").expect("sources");
        for case in fixture["cases"].as_array().expect("cases") {
            let query = case["query"].as_str().expect("query");
            match resolve_query(query, &sources, &records) {
                Ok(path) => assert_eq!(json!(path), case["path"], "query: {query}"),
                Err(error) => assert_eq!(json!(error), case["error"], "query: {query}"),
            }
        }
    }

    #[test]
    fn load_skill_header_reads_folded_description() {
        let raw = "---\nname: osint-overview\ndescription: >\n  Use when the engagement requires passive reconnaissance only.\n  Splits off from the Recon agent.\n---\n# Body\n";
        let (sections, _, _) = skill_body("/skills/standard/osint/SKILL.md", raw);
        assert_eq!(
            sections[0],
            "Base directory for this skill: /skills/standard/osint\nSkill: osint-overview — Use when the engagement requires passive reconnaissance only. Splits off from the Recon agent."
        );
    }

    #[test]
    fn shipped_skill_name_and_description_match_yaml_parser() {
        let root = default_root();
        let mut checked = 0usize;
        let mut block_scalars = 0usize;
        for entry in walk_skill_markdown(&root) {
            let text = std::fs::read_to_string(&entry).expect("skill markdown");
            let (mapping, _) = crate::skill_audit::parse_frontmatter(&text)
                .unwrap_or_else(|error| panic!("{}: {error}", entry.display()));
            let fields = frontmatter_fields(&text);
            for key in ["name", "description"] {
                let expected = mapping
                    .get(serde_yaml::Value::String(key.to_owned()))
                    .and_then(serde_yaml::Value::as_str)
                    .unwrap_or("");
                let actual = fields.get(key).map(String::as_str).unwrap_or("");
                assert_eq!(actual, expected, "{} field {key}", entry.display());
            }
            if text.lines().any(|line| {
                line.strip_prefix("description:").is_some_and(|value| {
                    matches!(value.trim(), ">" | "|" | ">-" | "|-" | ">+" | "|+")
                })
            }) {
                block_scalars += 1;
                let description = fields.get("description").map(String::as_str).unwrap_or("");
                assert!(
                    description.len() > 1 && description != ">",
                    "{} lost its block-scalar description",
                    entry.display()
                );
            }
            checked += 1;
        }
        assert!(
            checked > 300,
            "expected the shipped skill corpus, got {checked}"
        );
        assert!(
            block_scalars >= 13,
            "expected shipped block-scalar descriptions, got {block_scalars}"
        );
    }

    fn walk_skill_markdown(root: &Path) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("skills dir") {
                let entry = entry.expect("skills entry");
                let path = entry.path();
                if entry.file_type().expect("skills type").is_dir() {
                    walk(&path, out);
                } else if path.file_name().is_some_and(|name| name == "SKILL.md") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(root, &mut files);
        files.sort();
        files
    }

    #[test]
    fn explicit_role_sources_and_python_baseline_are_recorded() {
        let contract = source_contract();
        assert_eq!(contract.roles.len(), 25);
        assert_eq!(
            contract.source_commit,
            crate::slots::builtin_slot_contract().source_commit
        );
        assert_eq!(contract.roles["forensicator"][0], "/skills/standard/dfir/");
        assert_eq!(contract.roles["detector"][0], "/skills/plugins/detector/");
        for (role, slots) in crate::slots::builtin_slot_contract().roles {
            assert_eq!(
                slots.contains(&"skills".into()),
                contract.roles.contains_key(&role),
                "role: {role}"
            );
        }
    }
}
