//! Asks the terminal whether its background is dark, before a form takes over.
//! A terminal that does not answer counts as dark, as in the Go launcher.

use std::io::{self, IsTerminal};
use std::sync::LazyLock;
use std::time::Duration;

use regex::bytes::Regex;

#[cfg(unix)]
#[path = "background/unix.rs"]
mod query;
#[cfg(windows)]
#[path = "background/windows.rs"]
mod query;
#[cfg(all(test, unix))]
mod tests;

const TIMEOUT: Duration = Duration::from_secs(2);
/// Every terminal answers the second question, so nobody has to wait for one
/// that does not know the first.
const QUERY: &[u8] = b"\x1b]11;?\x07\x1b[c";
/// Far more than an answer needs. Only the newest input is kept.
const REPLY_LIMIT: usize = 4096;

static BACKGROUND: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?-u)(?:\x1b\]|\x9d)11;([^;\x07\x18\x1a\x1b\x9c]*)(?:\x07|\x1b\\|\x9c)")
});
static ATTRIBUTES: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)(?:\x1b\[|\x9b)\?[0-9;:]*c"));

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("the pattern is a constant")
}

/// Without a terminal on both sides the light colours apply.
pub fn is_dark() -> bool {
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    if !stdin.is_terminal() {
        return false;
    }
    if stderr.is_terminal() {
        return query::is_dark(&stdin, &stderr, TIMEOUT);
    }
    stdout.is_terminal() && query::is_dark(&stdin, &stdout, TIMEOUT)
}

/// What the terminal has sent so far.
#[derive(Default)]
struct Reply(Vec<u8>);

impl Reply {
    /// Returns the verdict once the terminal has answered both questions.
    fn add(&mut self, input: &[u8]) -> Option<bool> {
        self.0.extend_from_slice(input);
        if let Some(end) = ATTRIBUTES.find(&self.0) {
            let answers = BACKGROUND.captures_iter(&self.0[..end.start()]);
            let color = answers.last().map(|answer| {
                let text = String::from_utf8_lossy(&answer[1]).into_owned();
                is_dark_color(&text)
            });
            return Some(color.unwrap_or(true));
        }
        let surplus = self.0.len().saturating_sub(REPLY_LIMIT);
        self.0.drain(..surplus);
        None
    }
}

/// `ansi.XParseColor` and the lightness of the result. Text that is no colour
/// counts as dark.
fn is_dark_color(text: &str) -> bool {
    let channels = if let Some(hex) = text.strip_prefix('#') {
        hex_channels(hex)
    } else if let Some(parts) = text.strip_prefix("rgb:") {
        channels(&format!("{parts}/ff"))
    } else {
        text.strip_prefix("rgba:").and_then(channels)
    };
    let Some([red, green, blue, alpha]) = channels.filter(|channels| channels[3] > 0) else {
        return true;
    };
    // Colours come multiplied by their opacity.
    let color = [red, green, blue].map(|channel| channel * 0x101 * 0xffff / (alpha * 0x101));
    let [first, second, third] = color;
    let sum = first.max(second).max(third) + first.min(second).min(third);
    sum < 0xffff
}

fn hex_channels(hex: &str) -> Option<[u32; 4]> {
    let size = match hex.len() {
        3 => 1,
        6 => 2,
        _ => return None,
    };
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |index: usize| {
        let digits = hex.get(index * size..(index + 1) * size)?;
        let value = u32::from_str_radix(digits, 16).ok()?;
        Some(if size == 1 { value * 0x11 } else { value })
    };
    Some([channel(0)?, channel(1)?, channel(2)?, 0xff])
}

/// Four hexadecimal numbers of any length, reduced to eight bits each.
fn channels(text: &str) -> Option<[u32; 4]> {
    let parts: Vec<u32> = text.split('/').map(channel).collect();
    parts.try_into().ok()
}

fn channel(text: &str) -> u32 {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return 0;
    }
    // A number that is too large becomes the largest one, as in Go.
    let value = u32::from_str_radix(text, 16).unwrap_or(u32::MAX);
    if value > 0xff {
        value >> 8 & 0xff
    } else {
        value
    }
}
