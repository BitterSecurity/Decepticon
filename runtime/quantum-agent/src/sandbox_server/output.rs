//! Cleaning and shortening of terminal text. Lengths and offsets count
//! characters, as Python strings do.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::python_text::{python_regex, splitlines};
use crate::python_tool::strip;

const MAX_OUTPUT_CHARS: usize = 30_000;
const HEAD_CHARS: usize = 18_000;
pub(super) const MARKER_PATTERN: &str = r"\[DCPTN:(\d+):([^\]\n]+)\]";

static MARKER: LazyLock<Regex> = LazyLock::new(|| pattern(MARKER_PATTERN));
/// OSC, CSI and other escape sequences, in the order they are removed.
static ESCAPES: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        pattern(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"),
        pattern(r"\x1b\[[0-9;?]*[ -/]*[@-~]"),
        pattern(r"\x1b[@-Z\\-_]"),
    ]
});
static CONTROLS: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]"));
/// The last line of a shell, a REPL or a security tool that waits for input.
static PROMPT: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    python_regex(concat!(
        r"(?:[\$#>:?]\s*$)",
        r"|(?:^(?:msf\d*|meterpreter|sliver(?:\s*\([^)]+\))?|mysql|ftp)\s*>\s*$)",
        r"|(?:^\(Pdb\)\s*$)",
        r"|(?:^>>>\s*$)",
    ))
});

pub(super) fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("valid built-in pattern")
}

pub(super) fn count_markers(screen: &str) -> usize {
    MARKER.find_iter(screen).count()
}

/// Removes terminal control sequences but keeps text that looks like a prompt.
pub(super) fn strip_terminal_noise(text: &str) -> String {
    let mut text = text.to_owned();
    for escape in ESCAPES.iter() {
        text = escape.replace_all(&text, "").into_owned();
    }
    let text = text.replace("\r\n", "\n").replace('\r', "");
    CONTROLS.replace_all(&text, "").into_owned()
}

/// Python `text.rstrip()`.
pub(super) fn rstrip(text: &str) -> &str {
    let kept = strip(text);
    let start = text.find(kept).unwrap_or(0);
    &text[..start + kept.len()]
}

pub(super) fn looks_like_prompt(screen: &str) -> bool {
    splitlines(screen)
        .into_iter()
        .rev()
        .map(rstrip)
        .find(|line| !line.is_empty())
        .is_some_and(|line| PROMPT.is_match(line).unwrap_or(false))
}

fn skip_chars(text: &str, count: usize) -> &str {
    text.char_indices()
        .nth(count)
        .map_or("", |(at, _)| &text[at..])
}

/// The last `count` characters.
pub(super) fn tail(text: &str, count: usize) -> &str {
    skip_chars(text, text.chars().count().saturating_sub(count))
}

/// What `screen` shows beyond `baseline`: the text after the baseline's last
/// prompt, or else the lines that the baseline does not have.
pub(super) fn new_output(screen: &str, baseline: &str) -> String {
    let whole = strip(screen);
    if let Some(last) = MARKER.find_iter(baseline).last() {
        let shown = baseline[..last.end()].chars().count();
        let new = strip(skip_chars(screen, shown));
        return if new.is_empty() { whole } else { new }.into();
    }
    let known: HashSet<_> = strip(baseline).split('\n').collect();
    let new: Vec<_> = whole
        .split('\n')
        .filter(|line| !known.contains(line))
        .collect();
    if new.is_empty() {
        whole.into()
    } else {
        new.join("\n")
    }
}

/// Keeps the start and the end of a long text and says what was left out.
pub(super) fn truncate(text: &str) -> String {
    let length = text.chars().count();
    if length <= MAX_OUTPUT_CHARS {
        return text.into();
    }
    let rest = skip_chars(text, HEAD_CHARS);
    let head = &text[..text.len() - rest.len()];
    let end = tail(rest, MAX_OUTPUT_CHARS - HEAD_CHARS);
    let middle = &rest[..rest.len() - end.len()];
    format!(
        "{head}\n\n[... {} lines / {} chars truncated — save full output to file with -oN or redirect to a workspace file to preserve complete results ...]\n\n{end}",
        middle.matches('\n').count(),
        length - MAX_OUTPUT_CHARS,
    )
}

fn exit_hint(code: i32) -> String {
    let known = match code {
        0 => return String::new(),
        1 => "general error",
        2 => "misuse of shell builtin",
        126 => "permission denied (not executable)",
        127 => "command not found — tool may not be installed (try: apt-get install -y <pkg>)",
        128 => "invalid exit argument",
        130 => "interrupted by Ctrl+C (SIGINT)",
        137 => "killed (SIGKILL) — likely OOM or size limit exceeded",
        139 => "segmentation fault (SIGSEGV)",
        143 => "terminated (SIGTERM)",
        code if code > 128 => return format!(" — killed by signal {}", code - 128),
        _ => return String::new(),
    };
    format!(" — {known}")
}

/// The reply for a finished command.
pub(super) fn completed(output: &str, code: i32, cwd: &str) -> String {
    let hint = exit_hint(code);
    let output = truncate(output);
    let mut reply = match strip(&output) {
        "" => format!("[Command completed with no output. Exit code: {code}{hint}]"),
        shown if code == 0 => shown.into(),
        shown => format!("{shown}\n[Exit code: {code}{hint}]"),
    };
    if !cwd.is_empty() {
        reply.push_str(&format!("\n[cwd: {cwd}]"));
    }
    format!("{reply}\n[DCPTN_COMPLETE exit={code}]")
}
