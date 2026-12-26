//! How many colours the terminal shows, and the writer that reduces styled
//! output to them.

mod terminfo;

use std::collections::HashMap;

use super::ansi::color::Color;
use super::ansi::{sgr, strip_bytes};
use crate::internal::platform::go;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Profile {
    /// Not a terminal: no escape sequences at all.
    NoTty,
    /// Bold and the like, but no colours.
    Ascii,
    Ansi,
    Ansi256,
    TrueColor,
}

pub struct Environ(HashMap<String, String>);

impl Environ {
    pub fn current() -> Self {
        Self::new(&go::environ())
    }

    /// `entries` have the form `NAME=value`.
    pub fn new(entries: &[String]) -> Self {
        let pairs = entries.iter().map(|entry| {
            let (name, value) = entry.split_once('=').unwrap_or((entry, ""));
            (name.to_string(), value.to_string())
        });
        Self(pairs.collect())
    }

    fn lookup(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    fn get(&self, name: &str) -> &str {
        self.lookup(name).unwrap_or_default()
    }

    fn is_true(&self, name: &str) -> bool {
        go::parse_bool(self.get(name))
    }
}

impl Profile {
    /// The profile for output that is or is not a terminal.
    pub fn detect(terminal: bool, env: &Environ) -> Profile {
        let terminal = terminal || env.is_true("TTY_FORCE");
        let term = env.lookup("TERM");
        let from_env = Self::from_env(terminal, env);
        if from_env == Profile::TrueColor || env.is_true("NO_COLOR") {
            return from_env;
        }
        match term {
            Some(term) if terminal && term != "dumb" => {
                from_env.max(terminfo::profile(term)).max(tmux(env))
            }
            _ => from_env,
        }
    }

    fn from_env(terminal: bool, env: &Environ) -> Profile {
        let term = env.lookup("TERM");
        let dumb = (term.is_none() && !cfg!(windows)) || term == Some("dumb");
        let advertised = advertised(env);
        let profile = if !terminal || dumb {
            Profile::NoTty
        } else {
            advertised
        };
        if env.is_true("NO_COLOR") && terminal {
            return profile.min(Profile::Ascii);
        }
        if env.is_true("CLICOLOR_FORCE") {
            return profile.max(Profile::Ansi).max(advertised);
        }
        if env.is_true("CLICOLOR") && terminal && !dumb {
            return profile.max(Profile::Ansi);
        }
        profile
    }

    fn convert(self, color: Color) -> Color {
        match self {
            Profile::Ansi => color.to_16(),
            Profile::Ansi256 => color.to_256(),
            _ => color,
        }
    }

    /// Reduces styled output to what the profile can show.
    pub fn apply(self, output: &[u8]) -> Vec<u8> {
        match self {
            Profile::TrueColor => output.to_vec(),
            Profile::NoTty => strip_bytes(output),
            _ => self.downsample(output),
        }
    }

    fn downsample(self, output: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(output.len());
        let mut index = 0;
        while index < output.len() {
            match sgr::read_sgr(&output[index..]) {
                Some((params, length)) => {
                    out.extend_from_slice(self.convert_sgr(&params).as_bytes());
                    index += length;
                }
                None => {
                    out.push(output[index]);
                    index += 1;
                }
            }
        }
        out
    }

    fn convert_sgr(self, params: &[sgr::Param]) -> String {
        let mut codes = Vec::new();
        let mut index = 0;
        while index < params.len() {
            let code = params[index].or_zero();
            let mut color = None;
            match code {
                38 | 48 | 58 => {
                    if let Some((found, used)) = sgr::read_color(&params[index..]) {
                        color = found;
                        index += used - 1;
                    }
                }
                30..=37 | 40..=47 => color = Some(Color::Basic((code % 10) as u8)),
                90..=97 | 100..=107 => color = Some(Color::Basic((code % 10 + 8) as u8)),
                _ => {}
            }
            index += 1;
            let color = color.map(|color| self.convert(color));
            codes.extend(self.convert_code(code, color));
        }
        sgr::sequence(&codes)
    }

    fn convert_code(self, code: u32, color: Option<Color>) -> Option<String> {
        let converted = match code {
            0 => return Some(String::new()),
            30..=39 | 90..=97 => color.map_or("39".into(), Color::foreground_code),
            40..=49 | 100..=107 => color.map_or("49".into(), Color::background_code),
            58 | 59 => color.map_or("59".into(), Color::underline_code),
            _ => return Some(code.to_string()),
        };
        (self >= Profile::Ansi).then_some(converted)
    }
}

const TRUE_COLOR_TERMINALS: [&str; 8] = [
    "alacritty",
    "contour",
    "foot",
    "ghostty",
    "kitty",
    "rio",
    "st",
    "wezterm",
];

/// What the environment says about the terminal, whether or not output goes
/// to one.
fn advertised(env: &Environ) -> Profile {
    let term = env.get("TERM");
    let mut profile = if term.is_empty() || term == "dumb" {
        without_term(env)
    } else {
        Profile::Ansi
    };
    if TRUE_COLOR_TERMINALS.iter().any(|name| term.contains(name)) {
        return Profile::TrueColor;
    }
    let multiplexer = term.starts_with("tmux") || term.starts_with("screen");
    if multiplexer {
        profile = profile.max(Profile::Ansi256);
    } else if term.starts_with("xterm") {
        profile = profile.max(Profile::Ansi);
    }
    if !env.get("WT_SESSION").is_empty() || env.is_true("GOOGLE_CLOUD_SHELL") {
        return Profile::TrueColor;
    }
    let color_term = env.get("COLORTERM").to_lowercase();
    if ["truecolor", "24bit", "yes", "true"].contains(&color_term.as_str()) && !multiplexer {
        return Profile::TrueColor;
    }
    if term.ends_with("256color") {
        profile = profile.max(Profile::Ansi256);
    }
    if term.ends_with("direct") {
        return Profile::TrueColor;
    }
    profile
}

#[cfg(not(windows))]
fn without_term(_env: &Environ) -> Profile {
    Profile::NoTty
}

/// Windows Terminal and cmd.exe do not set TERM; the system version tells what
/// the console can do.
#[cfg(windows)]
fn without_term(env: &Environ) -> Profile {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetNtVersionNumbers(major: *mut u32, minor: *mut u32, build: *mut u32);
    }
    if env.get("ConEmuANSI") == "ON" {
        return Profile::TrueColor;
    }
    let (mut major, mut minor, mut build) = (0, 0, 0);
    // SAFETY: the function writes one integer through each valid pointer.
    unsafe { RtlGetNtVersionNumbers(&mut major, &mut minor, &mut build) };
    let build = build & 0xffff;
    if build < 10586 || major < 10 {
        if env.get("ANSICON").is_empty() {
            return Profile::NoTty;
        }
        return match env.get("ANSICON_VER").parse::<i64>() {
            Ok(version) if version >= 181 => Profile::Ansi256,
            _ => Profile::Ansi,
        };
    }
    if build < 14931 {
        return Profile::Ansi256;
    }
    Profile::TrueColor
}

/// Asks a surrounding tmux whether it passes true colours on.
fn tmux(env: &Environ) -> Profile {
    if env.get("TMUX").is_empty() {
        return Profile::NoTty;
    }
    let output = go::Command::new("tmux", &["info"]).output(&go::Context::background());
    if output.result.is_err() {
        return Profile::Ansi256;
    }
    let info = String::from_utf8_lossy(&output.stdout);
    let true_color = info
        .split('\n')
        .any(|line| (line.contains("Tc") || line.contains("RGB")) && line.contains("true"));
    if true_color {
        Profile::TrueColor
    } else {
        Profile::Ansi256
    }
}
