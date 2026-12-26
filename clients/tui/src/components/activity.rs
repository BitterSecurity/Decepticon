//! The animated line above the prompt while a run is active.

use ratatui::style::Color;

use super::{dim, plain, tinted};
use crate::hooks::agent::{RunState, StreamStats};
use crate::js;
use crate::ui::{BoxNode, row};
use crate::utils::format::to_fixed_1;
use crate::utils::theme::{FOCUS, GLYPH_DOT, GLYPH_SEP, INFO, MUTED, SUCCESS, TEXT, WARNING};

const SHIMMER: [Color; 10] = [
    MUTED, INFO, SUCCESS, TEXT, WARNING, FOCUS, WARNING, TEXT, SUCCESS, INFO,
];

fn elapsed(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

fn tokens(count: f64) -> String {
    if count >= 1000.0 {
        format!("{}k", to_fixed_1(count / 1000.0))
    } else {
        js::number(count)
    }
}

/// Remembers the counted-up token total between frames.
#[derive(Debug, Default)]
pub struct Activity {
    shown: f64,
    last: Option<(usize, f64)>,
}

impl Activity {
    /// Ease towards the real total, once per animation frame.
    fn count_up(&mut self, tick: usize, target: f64) {
        if self.last == Some((tick, target)) {
            return;
        }
        self.last = Some((tick, target));
        if self.shown < target {
            let step = ((target - self.shown) * 0.15).ceil().max(1.0);
            self.shown = target.min(self.shown + step);
        }
    }

    /// Always one line high, so that the layout does not move.
    pub fn node(
        &mut self,
        state: RunState,
        assistant: &str,
        stats: Option<StreamStats>,
        tick: usize,
        now: i64,
    ) -> BoxNode {
        let line = row().margin_top(1).height(1);
        if !state.is_active() {
            *self = Self::default();
            let paused = "Paused — /resume to continue, or type a new message";
            let text = tinted(format!("{GLYPH_DOT} {paused}"), WARNING);
            return line.children((state == RunState::Paused).then_some(text));
        }
        self.count_up(tick, stats.map_or(0.0, |stats| stats.total_tokens));
        let time = stats.map(|stats| elapsed(now - stats.start_time));
        let total = (self.shown > 0.0).then(|| format!("\u{2191} {} tokens", tokens(self.shown)));
        let meta: Vec<String> = time.into_iter().chain(total).collect();
        let meta = if meta.is_empty() {
            String::new()
        } else {
            format!(" ({})", meta.join(GLYPH_SEP))
        };
        let label = match assistant {
            "soundwave" => "Planning...",
            "autobot" => "Investigating...",
            _ => "Working...",
        };
        let shimmer = label.chars().enumerate().fold(
            crate::ui::Text::default().color(TEXT),
            |text, (index, ch)| {
                let color = SHIMMER[(index + tick / 2) % SHIMMER.len()];
                text.span(tinted(String::from(ch), color))
            },
        );
        let pulse = SHIMMER[SHIMMER.len() - 1 - tick / 3 % SHIMMER.len()];
        let text = plain(tinted(GLYPH_DOT, pulse))
            .span(plain(" "))
            .span(shimmer)
            .span(dim(meta));
        line.child(text)
    }
}
