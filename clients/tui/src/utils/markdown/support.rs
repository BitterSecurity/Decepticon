//! What the terminal shows. The original asks four libraries, each with its
//! own idea of which terminals have color and links.

use crate::env::Env;
use crate::ui::{Level, leading_number};

/// The terminal as the Markdown libraries see it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Columns of the terminal, if known.
    pub columns: Option<usize>,
    /// Italic, bold and gray text.
    pub styles: bool,
    /// Bold headings.
    pub headings: bool,
    /// Colored table borders.
    pub tables: bool,
    /// Clickable links.
    pub links: bool,
    /// Whether links must be passed through tmux.
    pub tmux: bool,
}

const PLAIN_FLAGS: &[&str] = &["no-color", "no-colors", "color=false"];
const COLOR_FLAGS: &[&str] = &["color", "colors", "color=true", "color=always"];
const LEVEL_FLAGS: &[&str] = &["color=16m", "color=full", "color=truecolor", "color=256"];
const PLAIN_LINK_FLAGS: &[&str] = &[
    "no-hyperlink",
    "no-hyperlinks",
    "hyperlink=false",
    "hyperlink=never",
];
const LINK_FLAGS: &[&str] = &["hyperlink=true", "hyperlink=always"];
/// Build services whose logs Node colors.
const CI: &[&str] = &[
    "APPVEYOR",
    "BUILDKITE",
    "CIRCLECI",
    "DRONE",
    "GITEA_ACTIONS",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "TRAVIS",
];
const TERMS: &[&str] = &[
    "eterm",
    "cons25",
    "console",
    "cygwin",
    "dtterm",
    "gnome",
    "hurd",
    "jfbterm",
    "konsole",
    "kterm",
    "mlterm",
    "mosh",
    "putty",
    "st",
    "rxvt-unicode-24bit",
    "terminator",
    "xterm-kitty",
];

fn has_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .filter_map(|arg| arg.strip_prefix("--"))
        .any(|arg| flags.contains(&arg))
}

fn starts_with_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| text.starts_with(prefix))
}

fn contains_any(text: &str, names: &[&str]) -> bool {
    names.iter().any(|name| text.contains(name))
}

/// `/^con[0-9]*x[0-9]/`, a console named by its size.
fn is_sized_console(term: &str) -> bool {
    let Some(size) = term.strip_prefix("con") else {
        return false;
    };
    let size = size.trim_start_matches(|ch: char| ch.is_ascii_digit());
    size.strip_prefix('x')
        .is_some_and(|rows| rows.starts_with(|ch: char| ch.is_ascii_digit()))
}

/// Whether Node's `util.styleText` writes codes.
fn node_colors(env: &Env, is_terminal: bool) -> bool {
    if let Some(force) = env.get("FORCE_COLOR") {
        return matches!(force.as_str(), "" | "1" | "true" | "2" | "3");
    }
    let has = |name: &str| env.get(name).is_some();
    let term = env.get("TERM").unwrap_or_default();
    if !is_terminal || has("NODE_DISABLE_COLORS") || has("NO_COLOR") || term == "dumb" {
        return false;
    }
    if cfg!(windows) || env.non_empty("TMUX").is_some() || (has("TF_BUILD") && has("AGENT_NAME")) {
        return true;
    }
    if has("CI") {
        return CI.iter().any(|name| has(name))
            || env.get("CI_NAME").as_deref() == Some("codeship");
    }
    if let Some(version) = env.get("TEAMCITY_VERSION") {
        return crate::ui::teamcity(&version);
    }
    let program = env.get("TERM_PROGRAM").unwrap_or_default();
    let term = term.to_lowercase();
    matches!(
        program.as_str(),
        "iTerm.app" | "HyperTerm" | "MacTerm" | "Apple_Terminal"
    ) || env.non_empty("COLORTERM").is_some()
        || TERMS.contains(&term.as_str())
        || contains_any(&term, &["ansi", "color", "linux", "direct"])
        || starts_with_any(&term, &["rxvt", "screen", "xterm", "vt100", "vt220"])
        || is_sized_console(&term)
}

/// Whether the table library colors its borders. It does not check that the
/// output is a terminal.
fn table_colors(env: &Env, args: &[String]) -> bool {
    let force = match env.get("FORCE_COLOR") {
        Some(value) => {
            let number = crate::js::trim_start(&value).trim_start_matches(['+', '-']);
            Some(value.is_empty() || leading_number(number) != Some(0))
        }
        None if has_flag(args, PLAIN_FLAGS) => Some(false),
        None => has_flag(args, COLOR_FLAGS).then_some(true),
    };
    if force == Some(false) {
        return false;
    }
    if has_flag(args, LEVEL_FLAGS) {
        return true;
    }
    if cfg!(windows) {
        return true;
    }
    let has = |name: &str| env.get(name).is_some();
    if has("CI") {
        let known = ["TRAVIS", "CIRCLECI", "APPVEYOR", "GITLAB_CI"];
        return known.iter().any(|name| has(name))
            || env.get("CI_NAME").as_deref() == Some("codeship")
            || force.is_some();
    }
    if let Some(version) = env.get("TEAMCITY_VERSION") {
        return crate::ui::teamcity(&version);
    }
    let program = env.get("TERM_PROGRAM").unwrap_or_default();
    let term = env.get("TERM").unwrap_or_default().to_lowercase();
    matches!(program.as_str(), "iTerm.app" | "Hyper" | "Apple_Terminal")
        || term.ends_with("-256")
        || starts_with_any(&term, &["screen", "xterm", "vt100", "rxvt"])
        || contains_any(&term, &["color", "ansi", "cygwin", "linux"])
        || has("COLORTERM")
        || force.is_some()
}

/// The major and minor version; `4601` means 0.46.1.
fn version(text: &str) -> (Option<u32>, Option<u32>) {
    if matches!(text.len(), 3 | 4) && text.bytes().all(|byte| byte.is_ascii_digit()) {
        return (Some(0), text[..text.len() - 2].parse().ok());
    }
    let mut parts = text.split('.').map(leading_number);
    (parts.next().flatten(), parts.next().flatten())
}

fn program_links(env: &Env) -> Option<bool> {
    let program = env.non_empty("TERM_PROGRAM")?;
    let (major, minor) = version(&env.get("TERM_PROGRAM_VERSION").unwrap_or_default());
    let at_least = |wanted: (u32, u32)| {
        major.is_some_and(|major| {
            major > wanted.0 || (major == wanted.0 && minor.is_some_and(|minor| minor >= wanted.1))
        })
    };
    match program.as_str() {
        "iTerm.app" => Some(at_least((3, 1))),
        "WezTerm" => Some(major.is_some_and(|major| major >= 20_200_620)),
        "vscode" => Some(at_least((1, 72))),
        "ghostty" => Some(true),
        _ => None,
    }
}

/// Whether text can be a link.
fn links(env: &Env, args: &[String], is_terminal: bool) -> bool {
    if let Some(force) = env.non_empty("FORCE_HYPERLINK") {
        let number = crate::js::trim_start(&force).trim_start_matches(['+', '-']);
        return leading_number(number) != Some(0);
    }
    if has_flag(args, PLAIN_LINK_FLAGS) {
        return false;
    }
    if has_flag(args, LINK_FLAGS) || env.non_empty("NETLIFY").is_some() {
        return true;
    }
    if !is_terminal || Level::detect(env, args, is_terminal) == Level::None {
        return false;
    }
    if env.get("WT_SESSION").is_some() {
        return true;
    }
    let is_set = |name: &str| env.non_empty(name).is_some();
    if cfg!(windows) || is_set("CI") || is_set("TEAMCITY_VERSION") {
        return false;
    }
    if let Some(links) = program_links(env) {
        return links;
    }
    if let Some(vte) = env.non_empty("VTE_VERSION") {
        let (major, minor) = version(&vte);
        return vte != "0.50.0"
            && (major.is_some_and(|major| major > 0) || minor.is_some_and(|minor| minor >= 50));
    }
    env.get("TERM").as_deref() == Some("alacritty")
}

impl Options {
    pub fn detect(env: &Env, args: &[String], is_terminal: bool) -> Self {
        let term = env.get("TERM").unwrap_or_default();
        Self {
            columns: None,
            styles: Level::detect(env, args, is_terminal) != Level::None,
            headings: node_colors(env, is_terminal),
            tables: table_colors(env, args),
            links: links(env, args, is_terminal),
            tmux: starts_with_any(&term, &["screen", "tmux"]) || env.get("TMUX").is_some(),
        }
    }

    /// The width that text is wrapped to.
    pub(super) fn width(&self) -> usize {
        let columns = self.columns.filter(|columns| *columns > 0);
        columns.unwrap_or(80).saturating_sub(4).max(20)
    }
}
