//! Argument-aware C/C++ call checks.
//!
//! Twin of `packages/decepticon/decepticon/tools/research/c_sinks.py`, which
//! explains the checks. Both must reproduce `fixtures/c_family_cases.json`.
//! Input is attacker-controlled, so every search is bounded.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

pub const EXTENSIONS: &[&str] = &["c", "cc", "cpp", "cxx", "h", "hh", "hpp", "hxx", "m", "mm"];

const MEM_COPY: &str = "mem_copy";
const FORMAT_STRING: &str = "format_string";
const ALLOC_SIZE: &str = "alloc_size";
const OS_EXEC: &str = "os_exec";

const MAX_CALL_CHARS: usize = 1000;
const MAX_UNCLOSED_RAW_STRINGS: usize = 16;
const MAX_DECLARATION_CHARS: usize = 200;
const WS: &[char] = &[' ', '\t', '\n', '\r', '\u{c}', '\u{b}'];

/// What a call is checked for; the number is the argument the check reads.
#[derive(Clone, Copy)]
enum Check {
    Gets,
    VariadicPrint,
    StringCopy(usize),
    SizedCopy(usize),
    Format(usize),
    UnsizedPrint(usize),
    Scan(usize),
    Alloc(usize),
    StackAlloc,
    Command,
}

const CHECKS: &[(&str, Check)] = &[
    ("gets", Check::Gets),
    ("vsprintf", Check::VariadicPrint),
    ("strcpy", Check::StringCopy(1)),
    ("strcat", Check::StringCopy(1)),
    ("stpcpy", Check::StringCopy(1)),
    ("wcscpy", Check::StringCopy(1)),
    ("wcscat", Check::StringCopy(1)),
    ("lstrcpyA", Check::StringCopy(1)),
    ("lstrcpyW", Check::StringCopy(1)),
    ("lstrcatA", Check::StringCopy(1)),
    ("lstrcatW", Check::StringCopy(1)),
    ("memcpy", Check::SizedCopy(2)),
    ("memmove", Check::SizedCopy(2)),
    ("wmemcpy", Check::SizedCopy(2)),
    ("strncpy", Check::SizedCopy(2)),
    ("strncat", Check::SizedCopy(2)),
    ("CopyMemory", Check::SizedCopy(2)),
    ("RtlCopyMemory", Check::SizedCopy(2)),
    ("copy_from_user", Check::SizedCopy(2)),
    ("__copy_from_user", Check::SizedCopy(2)),
    ("printf", Check::Format(0)),
    ("wprintf", Check::Format(0)),
    ("printk", Check::Format(0)),
    ("fprintf", Check::Format(1)),
    ("fwprintf", Check::Format(1)),
    ("dprintf", Check::Format(1)),
    ("syslog", Check::Format(1)),
    ("asprintf", Check::Format(1)),
    ("snprintf", Check::Format(2)),
    ("swprintf", Check::Format(2)),
    ("sprintf", Check::UnsizedPrint(1)),
    ("wsprintfA", Check::UnsizedPrint(1)),
    ("wsprintfW", Check::UnsizedPrint(1)),
    ("scanf", Check::Scan(0)),
    ("fscanf", Check::Scan(1)),
    ("sscanf", Check::Scan(1)),
    ("malloc", Check::Alloc(0)),
    ("xmalloc", Check::Alloc(0)),
    ("g_malloc", Check::Alloc(0)),
    ("kmalloc", Check::Alloc(0)),
    ("kzalloc", Check::Alloc(0)),
    ("vmalloc", Check::Alloc(0)),
    ("kvmalloc", Check::Alloc(0)),
    ("realloc", Check::Alloc(1)),
    ("xrealloc", Check::Alloc(1)),
    ("LocalAlloc", Check::Alloc(1)),
    ("GlobalAlloc", Check::Alloc(1)),
    ("ExAllocatePoolWithTag", Check::Alloc(1)),
    ("ExAllocatePool2", Check::Alloc(1)),
    ("HeapAlloc", Check::Alloc(2)),
    ("HeapReAlloc", Check::Alloc(3)),
    ("alloca", Check::StackAlloc),
    ("_alloca", Check::StackAlloc),
    ("__builtin_alloca", Check::StackAlloc),
    ("system", Check::Command),
    ("popen", Check::Command),
    ("_popen", Check::Command),
    ("_wsystem", Check::Command),
    ("_wpopen", Check::Command),
    ("WinExec", Check::Command),
];

/// A call can follow these words; after any other word it is a declaration.
const STATEMENT_WORDS: &[&str] = &[
    "return",
    "else",
    "do",
    "case",
    "throw",
    "and",
    "or",
    "not",
    "co_return",
    "co_yield",
];

fn regex(expression: &str) -> Regex {
    Regex::new(expression).expect("valid C pattern")
}

static CALL: LazyLock<Regex> = LazyLock::new(|| {
    let names: Vec<&str> = CHECKS.iter().map(|(name, _)| *name).collect();
    regex(&format!(
        r"(?-u:\b)({})(?-u:\b)[ \t\n\r\x0c\x0b]*\(",
        names.join("|")
    ))
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| regex(r#"//|/\*|(?-u:\b)(?:u8|u|U|L)?R"|"|'"#));
static RAW_DELIMITER: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"^[^()\\ \t\n\r\x0c\x0b"]{0,16}\("#));
static STRING_REST: LazyLock<Regex> = LazyLock::new(|| regex(r#"^(?s:\\.|[^"\\\n])*"?"#));
static CHAR_REST: LazyLock<Regex> = LazyLock::new(|| regex(r"^(?s:\\.|[^'\\\n])*'?"));
static DIRECTIVE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?m)^[ \t]*#[ \t]*([a-z]*)(?:[^\n]*\\\n)*[^\n]*"));
static SIZEOF: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?-u:\b)sizeof(?-u:\b)[ \t\n\r\x0c\x0b]*(\()?"));
static OPERAND: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z0-9_.*>\[\]-]*"));
static CONST_STRING: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?-u:\b)(?:const[ \t\n\r\x0c\x0b]+char|char[ \t\n\r\x0c\x0b]+const)",
        r"[ \t\n\r\x0c\x0b]+([A-Za-z0-9_]+)[ \t\n\r\x0c\x0b]*",
        r"\[[^\]\n]*\][ \t\n\r\x0c\x0b]*="
    ))
});
static CAST: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"\([ \t\n\r\x0c\x0b]*[A-Za-z_][A-Za-z0-9_ \t\n\r\x0c\x0b]*",
        r"(?:\*[ \t\n\r\x0c\x0b*]*)?\)([ \t\n\r\x0c\x0b]*[A-Za-z0-9_(])"
    ))
});
static PRINT_SPEC: LazyLock<Regex> =
    LazyLock::new(|| regex(r"%[-+ #0']*(?:[0-9]+|\*)?(\.(?:[0-9]+|\*)?)?[hlLqjztw]*((?s:.))"));
static SCAN_SPEC: LazyLock<Regex> =
    LazyLock::new(|| regex(r"%(\*)?([0-9]+)?(m)?[hlLqjzt]*((?s:.))"));

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CHit {
    pub kind: &'static str,
    pub weight: f64,
    pub offset: usize,
}

/// Appends `text` as spaces, byte for byte, keeping newlines.
fn push_blank(out: &mut String, text: &str) {
    out.extend(
        text.bytes()
            .map(|byte| if byte == b'\n' { '\n' } else { ' ' }),
    );
}

/// `text` with comments, literal contents and directives blanked. Byte
/// offsets are unchanged. `#define` bodies stay, and the newline ending one
/// becomes `;` so it closes the statement.
fn mask(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut pos = 0;
    let mut unclosed = 0;
    while let Some(token) = TOKEN.find_at(text, pos) {
        let (start, body) = (token.start(), token.end());
        masked.push_str(&text[pos..start]);
        let rest = &text[body..];
        pos = match token.as_str() {
            "//" => {
                let end = rest.find('\n').map_or(text.len(), |at| body + at);
                push_blank(&mut masked, &text[start..end]);
                end
            }
            "/*" => {
                let end = rest.find("*/").map_or(text.len(), |at| body + at + 2);
                push_blank(&mut masked, &text[start..end]);
                end
            }
            "'" if text[..start].ends_with(|ch: char| ch.is_ascii_hexdigit()) => {
                masked.push(' '); // C++ digit separator: 1'000
                body
            }
            "'" => {
                let end = body + CHAR_REST.find(rest).map_or(0, |found| found.end());
                masked.push('\'');
                push_blank(&mut masked, &text[body..end]);
                end
            }
            kind => {
                let mut raw = None;
                // Each unclosed raw string costs a search to the end of the file.
                if kind.ends_with("R\"") && unclosed < MAX_UNCLOSED_RAW_STRINGS {
                    raw = raw_string_end(rest);
                    unclosed += usize::from(raw.is_none());
                }
                let end = body
                    + raw.unwrap_or_else(|| STRING_REST.find(rest).map_or(0, |found| found.end()));
                let closed = end > body && text[..end].ends_with('"');
                masked.push_str(kind);
                push_blank(&mut masked, &text[body..end - usize::from(closed)]);
                if closed {
                    masked.push('"');
                }
                end
            }
        };
    }
    masked.push_str(&text[pos..]);

    let mut out = String::with_capacity(masked.len());
    let mut pos = 0;
    for directive in DIRECTIVE.captures_iter(&masked) {
        let whole = directive.get(0).expect("whole match");
        if whole.start() < pos {
            continue;
        }
        out.push_str(&masked[pos..whole.start()]);
        pos = whole.end();
        if &directive[1] == "define" {
            out.push_str(whole.as_str());
            if pos < masked.len() {
                out.push(';');
                pos += 1;
            }
        } else {
            push_blank(&mut out, whole.as_str());
        }
    }
    out.push_str(&masked[pos..]);
    out
}

/// Where the raw string whose delimiter starts `rest` ends.
fn raw_string_end(rest: &str) -> Option<usize> {
    let opening = RAW_DELIMITER.find(rest)?.end();
    let close = format!("){}\"", &rest[..opening - 1]);
    let found = rest[opening..].find(&close)?;
    Some(opening + found + close.len())
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_space(byte: u8) -> bool {
    WS.contains(&char::from(byte))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .filter(|word| !word.is_empty())
}

/// Whether the name at `start` is called, not declared or a member.
fn is_plain_call(masked: &str, start: usize) -> bool {
    let bytes = &masked.as_bytes()[start.saturating_sub(MAX_DECLARATION_CHARS)..start];
    let before = trim_end(bytes);
    if before.ends_with(b".") || before.ends_with(b"->") {
        return false;
    }
    if let Some(scoped) = before.strip_suffix(b"::") {
        let scope = trailing(trim_end(scoped), is_word);
        return scope.is_empty() || scope == b"std";
    }
    let prefix = trailing(before, |byte| {
        is_word(byte) || is_space(byte) || byte == b'*'
    });
    let prefix = std::str::from_utf8(prefix).expect("ASCII prefix");
    let mut names = words(prefix).peekable();
    names.peek().is_none() || names.any(|name| STATEMENT_WORDS.contains(&name))
}

fn trim_end(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.len() - trailing(bytes, is_space).len()]
}

fn trailing(bytes: &[u8], keep: impl Fn(u8) -> bool) -> &[u8] {
    let kept = bytes.iter().rev().take_while(|byte| keep(**byte)).count();
    &bytes[bytes.len() - kept..]
}

/// Spans of the arguments after the `(` at `opening`.
fn arguments(masked: &str, opening: usize) -> Option<Vec<(usize, usize)>> {
    let mut spans = Vec::new();
    let mut depth = 0_usize;
    let mut start = opening + 1;
    for (index, ch) in masked[opening..]
        .char_indices()
        .take(MAX_CALL_CHARS)
        .map(|(at, ch)| (opening + at, ch))
    {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    if !spans.is_empty() || !masked[start..index].trim_matches(WS).is_empty() {
                        spans.push((start, index));
                    }
                    return Some(spans);
                }
            }
            ',' if depth == 1 => {
                spans.push((start, index));
                start = index + 1;
            }
            _ => {}
        }
    }
    None
}

/// `size` with each `sizeof` replaced by `1` and casts removed.
fn size_expression(size: &str) -> String {
    let mut out = String::with_capacity(size.len());
    let mut pos = 0;
    while let Some(found) = SIZEOF.captures_at(size, pos) {
        let whole = found.get(0).expect("whole match");
        out.push_str(&size[pos..whole.start()]);
        out.push('1');
        let rest = &size[whole.end()..];
        pos = whole.end()
            + if found.get(1).is_some() {
                let mut depth = 1;
                rest.bytes()
                    .take_while(|byte| {
                        let inside = depth > 0;
                        match byte {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        inside
                    })
                    .count()
            } else {
                OPERAND.find(rest).map_or(0, |operand| operand.end())
            };
    }
    out.push_str(&size[pos..]);
    CAST.replace_all(&out, " $1").into_owned()
}

/// Only numbers and CAPITALIZED macro names.
fn is_constant(expression: &str) -> bool {
    words(expression).all(|word| {
        word.as_bytes()[0].is_ascii_digit() || !word.bytes().any(|byte| byte.is_ascii_lowercase())
    })
}

fn is_fixed(arg: &str) -> bool {
    arg.contains('"') || is_constant(arg)
}

fn has_binary(expression: &str, operator: char) -> bool {
    expression.match_indices(operator).any(|(at, _)| {
        let before = expression[..at].trim_end_matches(WS).chars().next_back();
        let after = expression[at + 1..].trim_start_matches(WS).chars().next();
        before.is_some_and(|ch| ch.is_alphanumeric() || "_)]".contains(ch))
            && after.is_some_and(|ch| !")>-".contains(ch))
    })
}

fn has_unbounded_string(format: &str) -> bool {
    PRINT_SPEC
        .captures_iter(format)
        .any(|spec| matches!(&spec[2], "s" | "S") && spec.get(1).is_none())
}

fn has_unbounded_input(format: &str) -> bool {
    SCAN_SPEC.captures_iter(format).any(|spec| {
        matches!(&spec[4], "s" | "S" | "[") && (1..=3).all(|group| spec.get(group).is_none())
    })
}

fn squeeze(text: &str) -> String {
    text.replace(WS, "")
}

fn check_format(args: &[&str], index: usize) -> Option<(&'static str, f64)> {
    // Extra arguments mean a format was intended, usually a logging wrapper.
    let weight = if args.len() == index + 1 { 0.80 } else { 0.60 };
    (!is_fixed(args[index])).then_some((FORMAT_STRING, weight))
}

fn check_sized_copy(name: &str, args: &[&str]) -> Option<(&'static str, f64)> {
    let target = squeeze(args[0]);
    let size = squeeze(args[2]);
    if name == "strncat"
        && (size == format!("sizeof({target})") || size == format!("sizeof{target}"))
    {
        return Some((MEM_COPY, 0.70)); // the limit is the space left, not the whole buffer
    }
    let expression = size_expression(args[2]);
    if is_constant(&expression) {
        return None;
    }
    let weight = if size.contains(&format!("strlen({})", squeeze(args[1])))
        || has_binary(&expression, '*')
    {
        0.50
    } else if has_binary(&expression, '-') {
        0.45
    } else {
        0.40
    };
    Some((MEM_COPY, weight))
}

/// The sink kind and weight for a call, or `None` if it looks safe. `args`
/// have literal contents blanked; `original` are as written.
fn judge(
    name: &str,
    check: Check,
    args: &[&str],
    original: &[&str],
) -> Option<(&'static str, f64)> {
    let has = |index: usize| args.len() > index;
    match check {
        Check::Gets => (args.len() == 1).then_some((MEM_COPY, 0.95)),
        Check::VariadicPrint => has(1).then_some((MEM_COPY, 0.60)),
        Check::StringCopy(index) => {
            (has(index) && !is_fixed(args[index])).then_some((MEM_COPY, 0.75))
        }
        Check::SizedCopy(index) => has(index).then(|| check_sized_copy(name, args)).flatten(),
        Check::Scan(index) | Check::UnsizedPrint(index) | Check::Format(index) if !has(index) => {
            None
        }
        Check::Scan(index) if args[index].contains('"') => {
            has_unbounded_input(original[index]).then_some((MEM_COPY, 0.75))
        }
        Check::UnsizedPrint(index) if args[index].contains('"') => {
            has_unbounded_string(original[index]).then_some((MEM_COPY, 0.65))
        }
        Check::Scan(index) | Check::UnsizedPrint(index) | Check::Format(index) => {
            check_format(args, index)
        }
        Check::Command => (has(0) && !is_fixed(args[0])).then_some((OS_EXEC, 0.85)),
        Check::StackAlloc => {
            (has(0) && !is_constant(&size_expression(args[0]))).then_some((ALLOC_SIZE, 0.60))
        }
        Check::Alloc(index) => {
            let expression = size_expression(args.get(index)?);
            (!is_constant(&expression) && has_binary(&expression, '*'))
                .then_some((ALLOC_SIZE, 0.45))
        }
    }
}

/// Suspicious C/C++ calls in `text`, in source order.
pub fn find_c_sinks(text: &str) -> Vec<CHit> {
    let masked = mask(text);
    let constants: HashSet<&str> = CONST_STRING
        .captures_iter(&masked)
        .filter_map(|found| Some(found.get(1)?.as_str()))
        .collect();
    CALL.captures_iter(&masked)
        .filter_map(|call| {
            let name = call.get(1)?;
            if !is_plain_call(&masked, name.start()) {
                return None;
            }
            let spans = arguments(&masked, call.get(0)?.end() - 1)?;
            let args: Vec<&str> = spans
                .iter()
                .map(|(start, end)| masked[*start..*end].trim_matches(WS))
                // A constant string's name is as safe as the literal it holds.
                .map(|arg| if constants.contains(arg) { "\"\"" } else { arg })
                .collect();
            let original: Vec<&str> = spans
                .iter()
                .map(|(start, end)| &text[*start..*end])
                .collect();
            let (_, check) = CHECKS.iter().find(|(known, _)| *known == name.as_str())?;
            let (kind, weight) = judge(name.as_str(), *check, &args, &original)?;
            Some(CHit {
                kind,
                weight,
                offset: name.start(),
            })
        })
        .collect()
}
