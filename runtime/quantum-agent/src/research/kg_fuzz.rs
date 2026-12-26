//! Fuzz target classification, starter harnesses and sanitizer crash records.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use crate::python_call::Args;
use crate::python_file::{read_dir, resolve};
use crate::python_text::{prefix, splitlines};
use crate::python_tool::{pretty, python_tool, strip};
use crate::python_value::{python_repr, text};
use crate::reporting::kg::KnowledgeGraph;

const ENGINES: [&str; 8] = [
    "libfuzzer",
    "afl++",
    "honggfuzz",
    "jazzer",
    "atheris",
    "cargo-fuzz",
    "go-fuzz",
    "boofuzz",
];
const MAX_ENTRIES: usize = 2_000;

// ── Target classification ───────────────────────────────────────────────────

struct Language {
    name: &'static str,
    /// Build files at the root that settle the language.
    markers: &'static [&'static str],
    extensions: &'static [&'static str],
    engine: &'static str,
}

/// In the order build files are checked.
const LANGUAGES: [Language; 6] = [
    Language {
        name: "rust",
        markers: &["Cargo.toml"],
        extensions: &[".rs"],
        engine: "cargo-fuzz",
    },
    Language {
        name: "go",
        markers: &["go.mod"],
        extensions: &[".go"],
        engine: "go-fuzz",
    },
    Language {
        name: "java",
        markers: &["pom.xml", "build.gradle", "build.gradle.kts"],
        extensions: &[".java"],
        engine: "jazzer",
    },
    Language {
        name: "python",
        markers: &["pyproject.toml", "setup.py", "requirements.txt"],
        extensions: &[".py"],
        engine: "atheris",
    },
    Language {
        name: "javascript",
        markers: &["package.json"],
        extensions: &[".js", ".ts", ".mjs"],
        engine: "jazzer",
    },
    Language {
        name: "c_cpp",
        markers: &["CMakeLists.txt", "Makefile", "configure", "meson.build"],
        extensions: &[".c", ".cc", ".cpp", ".cxx", ".h", ".hpp"],
        engine: "libfuzzer",
    },
];

static ENTRY_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(main|parse|decode|deserialize|handle|fuzz)").expect("valid regex")
});

/// Python `(path.stem, path.suffix)`.
fn stem_and_suffix(path: &Path) -> (String, String) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => {
            (name[..dot].to_owned(), name[dot..].to_owned())
        }
        _ => (name.into_owned(), String::new()),
    }
}

/// Python `root.rglob("*")`, stopped at the limit. Unreadable directories below
/// the root are skipped, and links to directories are not entered.
fn walk(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut open = vec![root.to_owned()];
    while let Some(directory) = open.pop() {
        for path in read_dir(&directory).unwrap_or_default() {
            if found.len() == MAX_ENTRIES {
                return found;
            }
            if path.is_dir() && !path.is_symlink() {
                open.push(path.clone());
            }
            found.push(path);
        }
    }
    found
}
#[derive(Default)]
struct Survey {
    counts: IndexMap<&'static str, u64>,
    entries: Vec<PathBuf>,
}

impl Survey {
    fn add(&mut self, path: PathBuf) {
        let (stem, suffix) = stem_and_suffix(&path);
        let suffix = suffix.to_lowercase();
        for language in &LANGUAGES {
            if language.extensions.contains(&suffix.as_str()) {
                *self.counts.entry(language.name).or_default() += 1;
            }
        }
        if ENTRY_NAME.is_match(&stem) {
            self.entries.push(path);
        }
    }

    /// The most common language; the first one seen wins a tie.
    fn most_common(&self) -> Option<&'static str> {
        let best = self.counts.values().max()?;
        let found = self.counts.iter().find(|(_, count)| *count == best);
        found.map(|(name, _)| *name)
    }
}

fn classify(root: &Path) -> Result<Value, Fail> {
    let mut survey = Survey::default();
    let mut language = None;
    if root.exists() {
        let files: Vec<_> = read_dir(root)?
            .into_iter()
            .filter(|path| path.is_file())
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect();
        let marked = |language: &&Language| {
            let markers = language.markers;
            files.iter().any(|name| markers.contains(&name.as_str()))
        };
        language = LANGUAGES.iter().find(marked).map(|language| language.name);
        for path in walk(root).into_iter().filter(|path| path.is_file()) {
            survey.add(path);
        }
        language = language.or_else(|| survey.most_common());
    }
    survey.entries.sort();
    survey.entries.truncate(20);
    let known = LANGUAGES.iter().find(|known| Some(known.name) == language);
    let notes = if survey.counts.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "source counts: {}",
            python_repr(&json!(survey.counts))
        )]
    };
    Ok(json!({
        "root": root.to_string_lossy(),
        "language": language,
        "engine": known.map(|known| known.engine),
        "entry_candidates": survey.entries.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>(),
        "notes": notes,
    }))
}

fn classify_body(
    tool: &str,
    _: Option<&Path>,
    values: &Map<String, Value>,
) -> Result<String, Fail> {
    let root = Args::new(tool, values).required("root")?;
    classify(&resolve(root)?).map(|report| pretty(&report))
}

// ── Crashes ─────────────────────────────────────────────────────────────────

static ASAN_REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)AddressSanitizer:\s+([\w\-]+).*?\n(SUMMARY:.*)").expect("valid regex")
});
static UBSAN_REPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"runtime error:\s+(.+)").expect("valid regex"));
static STACK_FRAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\d+\s+0x[0-9a-fA-F]+\s+in\s+([^\n]+)").expect("valid regex"));
static SOURCE_PLACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([/A-Za-z0-9_.\-]+\.(?:c|cc|cpp|h|hpp|rs|go|java|py)):([0-9]+)")
        .expect("valid regex")
});

struct Crash {
    sanitizer: &'static str,
    kind: String,
    summary: String,
    severity: &'static str,
    stack: Vec<String>,
    file: Option<String>,
    line: Value,
}

fn asan_severity(kind: &str) -> &'static str {
    match kind {
        "heap-buffer-overflow" | "stack-buffer-overflow" | "heap-use-after-free" => "critical",
        "undefined-behaviour" | "signed-integer-overflow" | "null-pointer-dereference" => "medium",
        _ => "high",
    }
}

impl Crash {
    fn parse(log: &str) -> Option<Self> {
        let mut crash = if let Some(found) = ASAN_REPORT.captures(log) {
            let kind = found[1].to_lowercase();
            let summary = splitlines(strip(&found[2]))[0].to_owned();
            Self {
                sanitizer: "ASan",
                severity: asan_severity(&kind),
                kind,
                summary,
                stack: Vec::new(),
                file: None,
                line: Value::Null,
            }
        } else {
            let found = UBSAN_REPORT.captures(log)?;
            Self {
                sanitizer: "UBSan",
                severity: "medium",
                kind: "undefined-behaviour".into(),
                summary: found[1].to_owned(),
                stack: Vec::new(),
                file: None,
                line: Value::Null,
            }
        };
        let frames = STACK_FRAME.captures_iter(log).take(15);
        crash.stack = frames.map(|frame| strip(&frame[1]).to_owned()).collect();
        if let Some(place) = SOURCE_PLACE.captures(log) {
            crash.file = Some(place[1].to_owned());
            // Python integers have no upper limit.
            let digits = match place[2].trim_start_matches('0') {
                "" => "0",
                digits => digits,
            };
            crash.line = serde_json::from_str(digits).unwrap_or(Value::Null);
        }
        Some(crash)
    }

    fn record(&self, graph: &mut KnowledgeGraph, engine: &str) -> String {
        let (kind, line) = (&self.kind, text(&self.line));
        let file = self.file.as_deref().unwrap_or("None");
        let vuln = graph.put(
            "Vulnerability",
            &format!("[{}:{kind}] {}", self.sanitizer, prefix(&self.summary, 80)),
            &format!("crash::{engine}::{file}::{line}::{kind}"),
            json!({
                "severity": self.severity,
                "sanitizer": self.sanitizer,
                "crash_kind": kind,
                "summary": self.summary,
                "stack": self.stack,
                "engine": engine,
                "source": "fuzzer",
            }),
        );
        if self.file.is_some() {
            let label = if line == "0" {
                file.to_owned()
            } else {
                format!("{file}:{line}")
            };
            let props = json!({"file": file, "start_line": self.line});
            let place = graph.put("CodeLocation", &label, &format!("{file}::{line}"), props);
            graph.link(&vuln, &place, "DEFINED_IN", 1.0);
        }
        vuln
    }
}

fn crash_step(args: Args) -> Result<Step, Fail> {
    let log = args.required("log")?;
    let engine = args.required("engine")?.to_owned();
    if !ENGINES.contains(&engine.as_str()) {
        return Step::error(format!("unknown engine: {engine}"));
    }
    let Some(crash) = Crash::parse(log) else {
        return Step::error("no ASan/UBSan signature found in log");
    };
    Step::change(move |graph| {
        let vuln = crash.record(graph, &engine);
        Ok(json!({
            "vuln_id": vuln,
            "severity": crash.severity,
            "sanitizer": crash.sanitizer,
            "kind": crash.kind,
            "file": crash.file,
            "line": crash.line,
            "stack_depth": crash.stack.len(),
        }))
    })
}

// ── Tools ───────────────────────────────────────────────────────────────────

const CLASSIFY: &str = r"Classify a source tree and recommend a fuzzer engine.

Returns the best-guess language, the default fuzz engine for it, and
up to 20 candidate entry functions (files matching main/parse/decode/
deserialize/handle/fuzz).

Args:
    root: Absolute path to the source root (repo checkout or tarball
        extraction dir).";
const RECORD_CRASH: &str = r"Parse an ASan/UBSan log, extract the crash, and persist it as a vuln.

WHEN TO USE: Immediately after a fuzzer reports a crash. Paste the
last ~1K lines of sanitizer output as ``log``. The parser extracts
the crash kind (heap-buffer-overflow, double-free, etc.), severity,
file:line, and the first 15 stack frames, then writes a Vulnerability
+ CodeLocation pair into the graph.

Args:
    log: Raw sanitizer output from the fuzzer run.
    engine: Fuzzer engine that produced the crash.

Returns:
    JSON record of the parsed crash or an error if no crash signature
    was recognised.";

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![
        python_tool("fuzz_classify", CLASSIFY, &[("root", None)], classify_body),
        graph_tool(
            store,
            GraphTool {
                name: "fuzz_record_crash",
                description: RECORD_CRASH,
                parameters: &[("log", None), ("engine", None)],
                degrades: false,
                prepare: crash_step,
            },
        ),
    ]
}

/// Fuzzing helpers. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn fuzz_tools_match_recorded_python_calls() {
        assert_replays("kg_fuzz", tools_with_store).await;
        assert_runs_in_graph("kg_fuzz", tools_with_store).await;
    }
}
