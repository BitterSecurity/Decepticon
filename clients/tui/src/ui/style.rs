//! Text styling with the escape codes chalk writes, at the terminal's color level.

use ratatui::style::Color;

use crate::env::Env;

/// How many colors the terminal shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    #[default]
    None,
    Basic,
    Ansi256,
    TrueColor,
}

impl Level {
    fn from_number(level: f64) -> Self {
        if level >= 3.0 {
            Self::TrueColor
        } else if level >= 2.0 {
            Self::Ansi256
        } else if level >= 1.0 {
            Self::Basic
        } else {
            Self::None
        }
    }

    /// The level chalk picks for standard output.
    pub fn detect(env: &Env, args: &[String], is_terminal: bool) -> Self {
        let force = forced(env).or_else(|| flag_level(args));
        if force == Some(0.0) {
            return Self::None;
        }
        if let Some(level) = explicit_flag(args) {
            return level;
        }
        if env.get("TF_BUILD").is_some() && env.get("AGENT_NAME").is_some() {
            return Self::Basic;
        }
        if !is_terminal && force.is_none() {
            return Self::None;
        }
        let minimum = Self::from_number(force.unwrap_or(0.0));
        terminal_level(env, minimum)
    }
}

fn has_flag(args: &[String], flag: &str) -> bool {
    let flag = format!("--{flag}");
    args.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| *arg == flag)
}

fn flag_level(args: &[String]) -> Option<f64> {
    let any = |flags: &[&str]| flags.iter().any(|flag| has_flag(args, flag));
    if any(&["no-color", "no-colors", "color=false", "color=never"]) {
        Some(0.0)
    } else if any(&["color", "colors", "color=true", "color=always"]) {
        Some(1.0)
    } else {
        None
    }
}

fn explicit_flag(args: &[String]) -> Option<Level> {
    if ["color=16m", "color=full", "color=truecolor"]
        .iter()
        .any(|flag| has_flag(args, flag))
    {
        Some(Level::TrueColor)
    } else {
        has_flag(args, "color=256").then_some(Level::Ansi256)
    }
}

/// `FORCE_COLOR`. An unreadable number still colors output that is not a
/// terminal, like JavaScript's `NaN`.
fn forced(env: &Env) -> Option<f64> {
    let value = env.get("FORCE_COLOR")?;
    Some(match value.as_str() {
        "true" | "" => 1.0,
        "false" => 0.0,
        number => super::ansi::leading_number(crate::js::trim_start(number))
            .map_or(f64::NAN, |level| f64::from(level.min(3))),
    })
}

fn terminal_level(env: &Env, minimum: Level) -> Level {
    let has = |name: &str| env.get(name).is_some();
    let term = env.get("TERM").unwrap_or_default();
    if term == "dumb" {
        return minimum;
    }
    if cfg!(windows) {
        // Every Windows version that Rust supports shows true color.
        return Level::TrueColor;
    }
    if has("CI") {
        return ci_level(env, minimum);
    }
    if let Some(version) = env.get("TEAMCITY_VERSION") {
        return if teamcity(&version) {
            Level::Basic
        } else {
            Level::None
        };
    }
    if env.get("COLORTERM").as_deref() == Some("truecolor")
        || matches!(term.as_str(), "xterm-kitty" | "xterm-ghostty" | "wezterm")
    {
        return Level::TrueColor;
    }
    program_level(env)
        .or_else(|| term_level(&term))
        .unwrap_or(if has("COLORTERM") {
            Level::Basic
        } else {
            minimum
        })
}

fn ci_level(env: &Env, minimum: Level) -> Level {
    let any = |names: &[&str]| names.iter().any(|name| env.get(name).is_some());
    if any(&["GITHUB_ACTIONS", "GITEA_ACTIONS", "CIRCLECI"]) {
        Level::TrueColor
    } else if any(&["TRAVIS", "APPVEYOR", "GITLAB_CI", "BUILDKITE", "DRONE"])
        || env.get("CI_NAME").as_deref() == Some("codeship")
    {
        Level::Basic
    } else {
        minimum
    }
}

/// `9.1` and later, or two-digit major versions.
pub fn teamcity(version: &str) -> bool {
    let mut parts = version.split('.');
    let (major, minor) = (parts.next().unwrap_or_default(), parts.next());
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(major) || minor.is_none() {
        return false;
    }
    let minor = minor.unwrap_or_default();
    major.len() >= 2
        || (major == "9"
            && parts.next().is_some()
            && digits(minor)
            && minor.bytes().any(|byte| byte != b'0'))
}

fn program_level(env: &Env) -> Option<Level> {
    match env.get("TERM_PROGRAM")?.as_str() {
        "iTerm.app" => {
            let version = env.get("TERM_PROGRAM_VERSION").unwrap_or_default();
            let new = super::ansi::leading_number(&version).is_some_and(|major| major >= 3);
            Some(if new {
                Level::TrueColor
            } else {
                Level::Ansi256
            })
        }
        "Apple_Terminal" => Some(Level::Ansi256),
        _ => None,
    }
}

fn term_level(term: &str) -> Option<Level> {
    let term = term.to_ascii_lowercase();
    if term.ends_with("-256") || term.ends_with("-256color") {
        return Some(Level::Ansi256);
    }
    let prefixed = ["screen", "xterm", "vt100", "vt220", "rxvt"]
        .iter()
        .any(|prefix| term.starts_with(prefix));
    let named = ["color", "ansi", "cygwin", "linux"]
        .iter()
        .any(|name| term.contains(name));
    (prefixed || named).then_some(Level::Basic)
}

fn rgb_to_256(red: u8, green: u8, blue: u8) -> u8 {
    let round = |value: f64| (value + 0.5).floor() as u8;
    if red == green && green == blue {
        return match red {
            0..=7 => 16,
            249.. => 231,
            _ => round((f64::from(red) - 8.0) / 247.0 * 24.0) + 232,
        };
    }
    let step = |value: u8| round(f64::from(value) / 255.0 * 5.0);
    16 + 36 * step(red) + 6 * step(green) + step(blue)
}

fn ansi256_to_basic(code: u8) -> u32 {
    let code = u32::from(code);
    let (red, green, blue) = match code {
        0..8 => return 30 + code,
        8..16 => return 90 + (code - 8),
        232.. => {
            let gray = f64::from((code - 232) * 10 + 8) / 255.0;
            (gray, gray, gray)
        }
        _ => {
            let part = |value: u32| f64::from(value) / 5.0;
            let code = code - 16;
            (part(code / 36), part(code % 36 / 6), part(code % 36 % 6))
        }
    };
    let value = red.max(green).max(blue) * 2.0;
    if value == 0.0 {
        return 30;
    }
    let bit = |value: f64| (value + 0.5).floor() as u32;
    let bright = if value == 2.0 { 60 } else { 0 };
    30 + (bit(blue) << 2 | bit(green) << 1 | bit(red)) + bright
}

fn basic_code(color: Color) -> Option<u32> {
    Some(match color {
        Color::Black => 30,
        Color::Red => 31,
        Color::Green => 32,
        Color::Yellow => 33,
        Color::Blue => 34,
        Color::Magenta => 35,
        Color::Cyan => 36,
        Color::Gray => 37,
        Color::DarkGray => 90,
        Color::LightRed => 91,
        Color::LightGreen => 92,
        Color::LightYellow => 93,
        Color::LightBlue => 94,
        Color::LightMagenta => 95,
        Color::LightCyan => 96,
        Color::White => 97,
        _ => return None,
    })
}

/// Parameters that select a color; `offset` is 10 for backgrounds.
fn color_code(color: Color, offset: u32, level: Level) -> Option<String> {
    if let Some(code) = basic_code(color) {
        return Some((code + offset).to_string());
    }
    let base = 38 + offset;
    let indexed = |index: u8| match level {
        Level::Basic => (ansi256_to_basic(index) + offset).to_string(),
        _ => format!("{base};5;{index}"),
    };
    match color {
        Color::Rgb(red, green, blue) if level == Level::TrueColor => {
            Some(format!("{base};2;{red};{green};{blue}"))
        }
        Color::Rgb(red, green, blue) => Some(indexed(rgb_to_256(red, green, blue))),
        // chalk passes 256-color codes through at every level.
        Color::Indexed(index) => Some(format!("{base};5;{index}")),
        _ => None,
    }
}

/// Encase text the way chalk does: reopen after a nested end code and around
/// line breaks.
pub fn encase(text: String, open: &str, close: u32) -> String {
    if text.is_empty() {
        return text;
    }
    let open = format!("\x1b[{open}m");
    let close = super::ansi::sgr(close);
    let mut text = text;
    if text.contains('\x1b') {
        text = text.replace(&close, &format!("{close}{open}"));
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut output = open.clone();
    for (index, line) in lines.iter().enumerate() {
        match line.strip_suffix('\r') {
            _ if index + 1 == lines.len() => output.push_str(line),
            Some(line) => output.push_str(&format!("{line}{close}\r\n{open}")),
            None => output.push_str(&format!("{line}{close}\n{open}")),
        }
    }
    output + &close
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub color: Option<Color>,
    pub background: Option<Color>,
    pub dim: bool,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub inverse: bool,
}

impl Style {
    /// Apply the styles from the innermost to the outermost in Ink's order.
    pub fn paint(&self, text: String, level: Level) -> String {
        if level == Level::None {
            return text;
        }
        let color = |color: Option<Color>, offset| color_code(color?, offset, level);
        let flag = |on: bool, code: &str| on.then(|| code.to_owned());
        [
            (flag(self.dim, "2"), 22),
            (color(self.color, 0), 39),
            (color(self.background, 10), 49),
            (flag(self.bold, "1"), 22),
            (flag(self.italic, "3"), 23),
            (flag(self.underline, "4"), 24),
            (flag(self.strikethrough, "9"), 29),
            (flag(self.inverse, "7"), 27),
        ]
        .into_iter()
        .filter_map(|(open, close)| Some((open?, close)))
        .fold(text, |text, (open, close)| encase(text, &open, close))
    }
}
