//! No-Site-Name rule: flags brands and hosts hardcoded in the web engine.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

const BRANDS: [&str; 20] = [
    "coupang",
    "11st",
    "11번가",
    "musinsa",
    "무신사",
    "fmkorea",
    "에펨코리아",
    "dcinside",
    "디시인사이드",
    "ohou",
    "오늘의집",
    "kurly",
    "마켓컬리",
    "daangn",
    "당근",
    "naver.com",
    "blog.naver",
    "shopping.naver",
    "daum.net",
    "kakao.com",
];

/// Neutral hosts that say nothing about a target site.
const ALLOWED_HOSTS: [&str; 12] = [
    "example.com",
    "example.org",
    "example.net",
    "localhost",
    "127.0.0.1",
    "curl.se",
    "playwright.dev",
    "nodejs.org",
    "npmjs.com",
    "www.google.com",
    "google.com",
    "httpbin.org",
];

/// Python looks here by default, a directory that does not exist in this
/// repository; see [`run`].
const DEFAULT_SCAN_ROOT: &str = "sandbox_web";
const SKIPPED_DIRECTORIES: [&str; 7] = [
    "node_modules",
    "__pycache__",
    ".git",
    ".venv",
    "dist",
    "build",
    "tests",
];
const EXTENSIONS: [&str; 7] = ["py", "js", "yaml", "yml", "md", "ts", "mjs"];
/// The router for official public endpoints is allowed to name them.
const ALLOWED_FILES: [&str; 3] = [
    "insane-search/engine/phase0.py",
    "sandbox_web/phase0.py",
    "decepticon_sandbox/web/phase0.py",
];

/// Scans `root`, or without one the default engine directory below `package`.
/// Returns the report and the exit code. As in Python the default directory is
/// missing, so a run without `root` scans nothing and reports a clean tree.
pub fn run(root: Option<&Path>, package: &Path) -> (String, u8) {
    let skill_root = plain(root.unwrap_or(package));
    let scan_root = match root {
        Some(_) => skill_root.clone(),
        None => skill_root.join(DEFAULT_SCAN_ROOT),
    };
    let mut files = Vec::new();
    walk(&scan_root, &mut files);
    let violations: Vec<String> = files
        .iter()
        .flat_map(|file| scan_file(file, &skill_root))
        .collect();
    let mut report = format!(
        "[bias-check] scanned {} files under {}\n",
        files.len(),
        shown(&skill_root)
    );
    if violations.is_empty() {
        report.push_str("[bias-check] ✅ clean\n");
        return (report, 0);
    }
    report.push_str(&format!(
        "[bias-check] ❌ {} violation(s):\n",
        violations.len()
    ));
    for violation in &violations {
        report.push_str(&format!("  - {violation}\n"));
    }
    report.push_str(
        "\nFix options:\n  1) Remove the brand name (preferred)\n  \
         2) If genuinely explanatory, add '# NOTE-BIAS-OK' on the same line\n  \
         3) If this is a Phase 0 official API reference, move it to references/*.md \
         and rerun without --strict\n",
    );
    (report, 1)
}

/// `pathlib` drops `.` components; an empty path stands for `.`.
fn plain(path: &Path) -> PathBuf {
    path.components()
        .filter(|part| *part != Component::CurDir)
        .collect()
}

fn shown(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        path.display().to_string()
    }
}

/// Files of a directory first, then its subdirectories, both sorted. Links to
/// directories are not followed and unreadable directories are skipped.
fn walk(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(or_current(directory)) else {
        return;
    };
    let mut names: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
    names.sort();
    let (directories, others): (Vec<_>, Vec<_>) = names
        .into_iter()
        .map(|name| directory.join(name))
        .partition(|path| path.is_dir());
    files.extend(others.into_iter().filter(|path| scanned(path)));
    for path in directories {
        let skipped = path
            .file_name()
            .is_some_and(|name| SKIPPED_DIRECTORIES.iter().any(|skip| name == *skip));
        if !skipped && !path.is_symlink() {
            walk(&path, files);
        }
    }
}

fn or_current(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

fn scanned(path: &Path) -> bool {
    extension(path).is_some_and(|extension| EXTENSIONS.contains(&extension.as_str()))
        && path.file_name().is_some_and(|name| name != "bias_check.py")
}

fn extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_string_lossy().to_lowercase())
}

fn scan_file(path: &Path, root: &Path) -> Vec<String> {
    let parent = root.parent().unwrap_or(root);
    let name = path
        .strip_prefix(parent)
        .unwrap_or(path)
        .display()
        .to_string();
    if ALLOWED_FILES.contains(&name.as_str()) {
        return Vec::new();
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return vec![format!("{name}:0 — read error: {}", os_error(&error, path))],
    };
    // Python ignores the bytes that are not UTF-8.
    let text: String = bytes.utf8_chunks().map(|chunk| chunk.valid()).collect();
    let markers = exempt_markers(extension(path).as_deref());
    lines(&text)
        .enumerate()
        .filter(|(_, line)| !markers.iter().any(|marker| line.contains(marker)))
        .filter_map(|(index, line)| {
            let finding = violation(line)?;
            let excerpt: String = line.trim_matches(space).chars().take(120).collect();
            Some(format!("{name}:{} — {finding} in: {excerpt}", index + 1))
        })
        .collect()
}

fn os_error(error: &io::Error, path: &Path) -> String {
    let (number, text) = match error.kind() {
        io::ErrorKind::NotFound => (2, "No such file or directory"),
        io::ErrorKind::PermissionDenied => (13, "Permission denied"),
        _ => return error.to_string(),
    };
    format!("[Errno {number}] {text}: '{}'", path.display())
}

fn exempt_markers(extension: Option<&str>) -> &'static [&'static str] {
    match extension {
        Some("py" | "yaml" | "yml") => &["# NOTE-BIAS-OK", "# EXAMPLE-ONLY"],
        Some("js") => &["// NOTE-BIAS-OK", "// EXAMPLE-ONLY"],
        Some("md") => &["<!-- NOTE-BIAS-OK -->", "<!-- EXAMPLE-ONLY -->"],
        _ => &[],
    }
}

/// `str.splitlines()`; a final line break adds no empty line, which could not
/// hold a violation anyway.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    static BREAK: OnceLock<Regex> = OnceLock::new();
    BREAK
        .get_or_init(|| {
            Regex::new(r"\r\n|[\n\r\x0b\x0c\x1c-\x1e\u{85}\u{2028}\u{2029}]")
                .expect("static line break regex")
        })
        .split(text)
}

/// `str.isspace()` also covers the four information separators.
fn space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

fn violation(line: &str) -> Option<String> {
    static HOST: OnceLock<Regex> = OnceLock::new();
    let lowered = line.to_lowercase();
    if let Some(brand) = BRANDS.iter().find(|brand| lowered.contains(*brand)) {
        return Some(format!("brand `{brand}`"));
    }
    HOST.get_or_init(|| {
        Regex::new(
            r"(?i)https?://[\p{L}\p{N}_.-]+|[\p{L}\p{N}_-]+\.(?:com|net|org|co\.kr|kr|[iİı]o)\b",
        )
        .expect("static host regex")
    })
    .find_iter(line)
    .map(|found| {
        let host = found.as_str().to_lowercase();
        host.split_once("//")
            .map_or(host.as_str(), |(_, rest)| rest)
            .to_owned()
    })
    .find(|host| {
        !ALLOWED_HOSTS.contains(&host.as_str())
            && !host.ends_with(".example.com")
            && !host.ends_with(".example.org")
    })
    .map(|host| format!("hardcoded host `{host}`"))
}
