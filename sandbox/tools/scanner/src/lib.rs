//! Deterministic source-code prefilter for the sandbox executable.

mod c_sinks;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

const MAX_FILE_BYTES: u64 = 512 * 1024;
const DEFAULT_EXTENSIONS: &[&str] = &[
    ".py", ".js", ".jsx", ".ts", ".tsx", ".go", ".rs", ".java", ".kt", ".php", ".rb", ".c", ".cc",
    ".cpp", ".cxx", ".h", ".hh", ".hpp", ".hxx", ".cs", ".sol", ".swift", ".m", ".mm", ".sh",
];
const HOT_DIRS: &[&str] = &[
    "routes",
    "views",
    "handlers",
    "controllers",
    "api",
    "endpoints",
    "resolvers",
    "server",
    "backend",
    "auth",
    "login",
    "admin",
];
const NOISE_DIRS: &[&str] = &[
    "test",
    "tests",
    "__tests__",
    "spec",
    "specs",
    "fixtures",
    "vendor",
    "node_modules",
    "dist",
    "build",
    "__pycache__",
    "target",
    ".git",
    "site-packages",
    "third_party",
];

struct Pattern {
    key: &'static str,
    regex: Regex,
    weight: f64,
}

struct SourcePattern {
    key: &'static str,
    regex: Regex,
}

fn source_pattern(key: &'static str, expression: &str) -> SourcePattern {
    SourcePattern {
        key,
        regex: Regex::new(expression).expect("valid scanner pattern"),
    }
}

fn pattern(key: &'static str, expression: &str, weight: f64) -> Pattern {
    Pattern {
        key,
        regex: Regex::new(expression).expect("valid scanner pattern"),
        weight,
    }
}

static SOURCES: LazyLock<Vec<SourcePattern>> = LazyLock::new(|| {
    vec![
        source_pattern(
            "http_param",
            r"\b(request\.(args|form|values|json|data|GET|POST|body|params|query|cookies)|req\.(body|params|query|cookies|headers)|\$_(GET|POST|REQUEST|COOKIE|SERVER)|params\[|query_params|HttpServletRequest)\b",
        ),
        source_pattern(
            "env",
            r"\b(os\.environ|getenv|System\.getenv|process\.env)\b",
        ),
        source_pattern("cli", r"\b(sys\.argv|os\.args|Process\.argv|argv\[)\b"),
        source_pattern("stdin", r"\b(sys\.stdin|input\(|readLine|fgets)\b"),
        source_pattern(
            "file_read",
            r"\b(open\(|read_text|readFileSync|ioutil\.ReadFile|fs\.readFile)\b",
        ),
        source_pattern("network", r"\b(recv|recvfrom|socket\.recv|ws\.onmessage)\b"),
    ]
});

static SINKS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    vec![
        pattern(
            "code_exec",
            r#"\b(eval|exec|Function\(|setTimeout\(\s*['"]|new\s+Function)\b"#,
            0.70,
        ),
        pattern(
            "os_exec",
            r"\b(os\.system|os\.popen|subprocess\.(call|run|Popen|check_output)|Runtime\.getRuntime\(\)\.exec|shell_exec|passthru|proc_open|child_process\.exec|execSync|spawn\b)",
            0.85,
        ),
        pattern(
            "sql",
            r#"(?xi)
            (?:execute|executemany|query|raw)\s*\(\s*(?:f?['"][^'"\n]*\b
                (?:SELECT|INSERT|UPDATE|DELETE|UNION|DROP)\b)
            | cursor\.execute\s*\([^)]*%\s*
            | ["']SELECT\s+.+\s+FROM\s+.+["']\s*\+\s*
        "#,
            0.80,
        ),
        pattern(
            "ssrf",
            r"\b(requests\.(get|post|put|delete|head|request)|urllib\.request\.urlopen|urlopen\(|http\.Get|axios\.(get|post)|fetch\(|HttpClient|curl_exec)\b",
            0.55,
        ),
        pattern(
            "deserialize",
            r"\b(pickle\.loads|marshal\.loads|yaml\.load\b|ObjectInputStream|unserialize|Marshal\.load|deserialize)\b",
            0.90,
        ),
        pattern(
            "xss",
            r"\b(innerHTML|outerHTML|document\.write|dangerouslySetInnerHTML|v-html|\.html\(|Markup\(|mark_safe|render_template_string)\b",
            0.65,
        ),
        pattern(
            "path",
            r"\b(open\s*\([^,)]*\+|os\.path\.join\s*\([^,)]*request|fs\.readFile\s*\([^,)]*req\.|send_file\s*\([^)]*request)\b",
            0.70,
        ),
        pattern(
            "ssti",
            r"\b(render_template_string|Template\(|Jinja2Templates|Handlebars\.compile)\b",
            0.70,
        ),
        pattern(
            "crypto",
            r"\b(MD5|SHA1|DES|RC4|ECB|PKCS1|math\.random|Math\.random|rand\(\))\b",
            0.35,
        ),
        pattern(
            "auth",
            r"\b(verify\s*=\s*False|rejectUnauthorized\s*:\s*false|InsecureSkipVerify|check_hostname\s*=\s*False)\b",
            0.60,
        ),
        pattern(
            "secret_hardcode",
            r#"(?xi)
            \b(api[_-]?key|secret[_-]?key|password|token|private[_-]?key)\s*
            [=:]\s*['"][A-Za-z0-9+/_\-]{16,}['"]
        "#,
            0.75,
        ),
        pattern(
            "xxe",
            r"(?i)(?:etree\.parse|etree\.fromstring|etree\.iterparse|xml\.sax\.parse|xml\.sax\.parseString|xml\.dom\.minidom\.parse|xml\.dom\.minidom\.parseString|DocumentBuilderFactory|SAXParserFactory|XMLReader|XMLInputFactory|TransformerFactory|simplexml_load_string|simplexml_load_file|DOMDocument\b.*loadXML|SimpleXMLElement)",
            0.75,
        ),
    ]
});

const SUPPRESSION_KIND: &str = "suppressed_finding";
const SUPPRESSION_WEIGHT: f64 = 0.30;
/// Comments silencing an analyzer: someone saw a warning there.
static SUPPRESSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:(?:nosemgrep|nosem|nosec|NOSONAR|NOLINT(?:NEXTLINE|BEGIN)?|cppcheck-suppress)\b",
        r"|(?:coverity|lgtm|codeql)\[",
        r"|[Ff]lawfinder:\s*ignore\b)"
    ))
    .expect("valid suppression pattern")
});

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub root: PathBuf,
    pub shard_idx: i64,
    pub shard_total: i64,
    pub extensions: String,
    pub max_files: i64,
    pub max_hits: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hit {
    pub path: String,
    pub line: usize,
    pub sink_kind: String,
    pub source_hits: Vec<String>,
    pub score: f64,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScanResponse {
    pub shard_idx: i64,
    pub shard_total: i64,
    pub files_scanned: usize,
    pub hits_returned: usize,
    pub hits: Vec<Hit>,
}

fn extensions(raw: &str) -> HashSet<String> {
    if raw.is_empty() {
        return DEFAULT_EXTENSIONS
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
    }
    raw.split(',')
        .filter_map(|value| {
            let value = value.trim();
            (!value.is_empty())
                .then(|| format!(".{}", value.trim_start_matches('.').to_lowercase()))
        })
        .collect()
}

fn source_file(path: &Path, exts: &HashSet<String>) -> bool {
    path.extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .is_some_and(|ext| exts.contains(&ext))
}

fn walk_files(root: &Path, exts: &HashSet<String>, limit: usize) -> Vec<PathBuf> {
    fn visit(dir: &Path, exts: &HashSet<String>, limit: usize, out: &mut Vec<PathBuf>) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !NOISE_DIRS.iter().any(|noise| entry.file_name() == *noise) {
                    dirs.push(path);
                }
            } else if !kind.is_symlink() || !path.metadata().is_ok_and(|metadata| metadata.is_dir())
            {
                files.push(path);
            }
        }
        dirs.sort();
        files.sort();
        for file in files {
            if source_file(&file, exts) {
                out.push(file);
                if out.len() >= limit {
                    return true;
                }
            }
        }
        for child in dirs {
            if visit(&child, exts, limit, out) {
                return true;
            }
        }
        false
    }
    let mut out = Vec::new();
    if !visit(root, exts, limit, &mut out) {
        out.sort();
    }
    out
}

fn has_component(path: &Path, hints: &[&str]) -> bool {
    path.components().any(|part| {
        let lower = part.as_os_str().to_string_lossy().to_lowercase();
        hints.contains(&lower.as_str())
    })
}

fn decode_utf8_ignoring_errors(bytes: &[u8]) -> String {
    let mut result = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                result.push_str(valid);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                result.push_str(std::str::from_utf8(&rest[..valid]).expect("valid prefix"));
                let skip = error.error_len().unwrap_or(rest.len() - valid);
                rest = &rest[valid + skip..];
            }
        }
    }
    result
}

fn splitlines(text: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if matches!(
            ch,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            result.push(&text[start..index]);
            start = index + ch.len_utf8();
            if ch == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
                let (next, _) = chars.next().expect("peeked LF");
                start = next + 1;
            }
        }
    }
    if start < text.len() {
        result.push(&text[start..]);
    }
    result
}

fn score(weight: f64, sink_count: usize, source: bool, hot: bool, noisy: bool) -> f64 {
    let mut value = weight;
    if source {
        value += 0.30;
    }
    if sink_count > 1 {
        value += (0.15 * (sink_count - 1) as f64).min(0.40);
    }
    if hot {
        value += 0.10;
    }
    if noisy {
        value -= 0.20;
    }
    (value.clamp(0.0, 1.0) * 1000.0).round_ties_even() / 1000.0
}

/// Line numbers by byte offset.
struct Lines(Vec<usize>);

impl Lines {
    fn new(text: &str) -> Self {
        Self(text.match_indices('\n').map(|(at, _)| at).collect())
    }

    fn at(&self, offset: usize) -> usize {
        self.0.partition_point(|newline| *newline < offset) + 1
    }
}

/// C/C++ calls and silenced findings, as the strongest check per kind and
/// line. Both are routinely dense, so they stay out of the density bonus.
fn dense_sinks(path: &Path, text: &str, numbers: &Lines) -> Vec<(&'static str, f64, usize)> {
    let is_c = path.extension().is_some_and(|extension| {
        let extension = extension.to_string_lossy().to_lowercase();
        c_sinks::EXTENSIONS.contains(&extension.as_str())
    });
    let calls = if is_c {
        c_sinks::find_c_sinks(text)
    } else {
        Vec::new()
    };
    let found = calls
        .iter()
        .map(|hit| (hit.kind, hit.weight, numbers.at(hit.offset)))
        .chain(SUPPRESSION.find_iter(text).map(|comment| {
            (
                SUPPRESSION_KIND,
                SUPPRESSION_WEIGHT,
                numbers.at(comment.start()),
            )
        }));
    let mut places = HashMap::new();
    let mut sinks: Vec<(&'static str, f64, usize)> = Vec::new();
    for (kind, weight, line) in found {
        let index = *places.entry((kind, line)).or_insert(sinks.len());
        match sinks.get_mut(index) {
            Some(known) => known.1 = known.1.max(weight),
            None => sinks.push((kind, weight, line)),
        }
    }
    sinks
}

/// Keeps the `limit` highest scores; ties keep walk order.
fn keep_top(hits: &mut Vec<Hit>, limit: usize) {
    hits.sort_by(|left, right| right.score.total_cmp(&left.score));
    hits.truncate(limit);
}

fn scan_one(path: &Path) -> Vec<Hit> {
    let Ok(metadata) = path.metadata() else {
        return Vec::new();
    };
    if metadata.len() == 0 || metadata.len() > MAX_FILE_BYTES {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = decode_utf8_ignoring_errors(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if text.chars().take(2048).any(|ch| ch == '\0') {
        return Vec::new();
    }
    let source_hits: Vec<String> = SOURCES
        .iter()
        .filter(|pattern| pattern.regex.is_match(&text))
        .map(|pattern| pattern.key.to_owned())
        .collect();
    let numbers = Lines::new(&text);
    let mut sinks = Vec::new();
    for pattern in SINKS.iter() {
        for found in pattern.regex.find_iter(&text) {
            sinks.push((pattern.key, pattern.weight, numbers.at(found.start())));
        }
    }
    let dense = dense_sinks(path, &text, &numbers);
    if sinks.is_empty() && dense.is_empty() {
        return Vec::new();
    }
    let lines = splitlines(&text);
    let hot = has_component(path, HOT_DIRS);
    let noisy = has_component(path, NOISE_DIRS);
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    let candidates = sinks
        .iter()
        .map(|sink| (sink, sinks.len()))
        .chain(dense.iter().map(|sink| (sink, 1)));
    for ((kind, weight, line), sink_count) in candidates {
        if !seen.insert((*kind, *line)) {
            continue;
        }
        let lo = line.saturating_sub(2);
        let hi = (line + 1).min(lines.len());
        let snippet = if lo < hi {
            lines[lo..hi].join("\n").chars().take(400).collect()
        } else {
            String::new()
        };
        hits.push(Hit {
            path: path.to_string_lossy().into_owned(),
            line: *line,
            sink_kind: (*kind).to_owned(),
            source_hits: source_hits.clone(),
            score: score(*weight, sink_count, !source_hits.is_empty(), hot, noisy),
            snippet,
        });
    }
    hits
}

pub fn scan_shard(options: &ScanOptions) -> Result<ScanResponse, String> {
    if options.shard_total < 1 || options.shard_idx < 0 || options.shard_idx >= options.shard_total
    {
        return Err(format!(
            "bad shard: {}/{}",
            options.shard_idx, options.shard_total
        ));
    }
    if !options.root.exists() {
        return Err(format!("root not found: {}", options.root.display()));
    }
    let max_files = usize::try_from(options.max_files)
        .ok()
        .filter(|value| *value > 0)
        .ok_or("max_files must be positive")?;
    let max_hits = usize::try_from(options.max_hits)
        .ok()
        .filter(|value| *value > 0)
        .ok_or("max_hits must be positive")?;
    let shard_total =
        usize::try_from(options.shard_total).map_err(|_| "shard_total is too large")?;
    let limit = max_files
        .checked_mul(shard_total)
        .ok_or("file limit overflow")?;
    let files = walk_files(&options.root, &extensions(&options.extensions), limit);
    let shard_files: Vec<_> = files
        .into_iter()
        .enumerate()
        .filter(|(index, _)| index % shard_total == options.shard_idx as usize)
        .map(|(_, path)| path)
        .collect();
    let mut hits = Vec::new();
    for path in &shard_files {
        hits.extend(scan_one(path));
        // Trim as we go: hostile files can hold millions of hits.
        if hits.len() / 4 > max_hits {
            keep_top(&mut hits, max_hits);
        }
    }
    keep_top(&mut hits, max_hits);
    Ok(ScanResponse {
        shard_idx: options.shard_idx,
        shard_total: options.shard_total,
        files_scanned: shard_files.len(),
        hits_returned: hits.len(),
        hits,
    })
}
