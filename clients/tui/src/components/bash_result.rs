//! A sandbox command and its output.

use std::sync::LazyLock;

use regex::Regex;

use super::{Look, plain};
use crate::js;
use crate::types::Status;
use crate::ui::{BoxNode, column, text};
use crate::utils::theme::{ERROR, INFO, SUCCESS};

const COLLAPSED: usize = 8;
const FULL: usize = 200;

/// The working directory the sandbox appends to its output.
static CWD: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\n?\[cwd: ([^\n\r\u2028\u2029]+?)\][\s\uFEFF]*$").ok());

fn split_cwd(output: &str) -> (&str, &str) {
    let found = CWD.as_ref().and_then(|pattern| pattern.captures(output));
    let parts = found.and_then(|found| Some((found.get(0)?.start(), found.get(1)?.as_str())));
    match parts {
        Some((start, cwd)) => (js::trim(&output[..start]), cwd),
        None => (js::trim(output), "/workspace"),
    }
}

/// The first 60% and the last 40% of a long output.
fn shorten(lines: &[&str], max: usize) -> Vec<String> {
    let owned = |lines: &[&str]| -> Vec<String> { lines.iter().map(|&s| s.into()).collect() };
    if lines.len() <= max {
        return owned(lines);
    }
    let head = max * 6 / 10;
    let mut shown = owned(&lines[..head]);
    shown.push(format!("... ({} lines omitted)", lines.len() - max));
    shown.extend(owned(&lines[lines.len() - (max - head)..]));
    shown
}

pub fn bash_result(command: &str, output: &str, status: Option<Status>, look: &Look) -> BoxNode {
    let (clean, cwd) = split_cwd(output);
    let mut lines: Vec<&str> = clean.split('\n').collect();
    // The shell echoes the command.
    if js::trim(lines[0]) == js::trim(command) {
        lines.remove(0);
    }
    let starts = |tags: &[&str]| tags.iter().any(|tag| clean.starts_with(tag));
    let color = if status == Some(Status::Error) || starts(&["[ERROR]", "[TIMEOUT]"]) {
        Some(ERROR)
    } else {
        starts(&["[IDLE]", "[RUNNING]", "[BACKGROUND]"]).then_some(INFO)
    };
    let full = look.is_transcript() || look.expanded;
    let shown = shorten(&lines, if full { FULL } else { COLLAPSED });
    let bright = |content: &str, color| text(content).color(color).bold();
    let prompt = plain(bright("┌──(", SUCCESS))
        .span(bright("root㉿sandbox", ERROR))
        .span(bright(")-[", SUCCESS))
        .span(plain(cwd).bold())
        .span(bright("]", SUCCESS));
    let typed = plain(bright("└─# ", SUCCESS)).span(plain(command).bold());
    let keep_blank = shown.len() <= 3;
    let body = shown
        .into_iter()
        .filter(|line| keep_blank || !line.is_empty())
        .map(|line| match color {
            Some(color) => text(line).color(color),
            None => text(line).dim(),
        });
    let mut node = column().child(prompt).child(typed).children(body);
    if lines.len() > if full { FULL } else { COLLAPSED } && !look.expanded {
        node = node.children(look.expand_hint());
    }
    node
}
