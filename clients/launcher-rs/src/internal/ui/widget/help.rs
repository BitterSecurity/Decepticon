//! Lists key bindings below a form or picker.

use super::binding::Binding;
use crate::internal::ui::style::{Position, Style, join_horizontal, width};

const SHORT_SEPARATOR: &str = " • ";
const FULL_SEPARATOR: &str = "    ";
const ELLIPSIS: &str = "…";

#[derive(Clone, Debug)]
pub struct Help {
    pub show_all: bool,
    /// Zero means unlimited.
    pub width: i64,
    key: Style,
    text: Style,
    separator: Style,
}

impl Default for Help {
    fn default() -> Self {
        Help {
            show_all: false,
            width: 0,
            key: Style::new().foreground("#626262"),
            text: Style::new().foreground("#4A4A4A"),
            separator: Style::new().foreground("#3C3C3C"),
        }
    }
}

impl Help {
    /// One line with as many bindings as fit.
    pub fn short_view(&self, bindings: &[Binding]) -> String {
        let separator = inline(&self.separator, SHORT_SEPARATOR);
        let mut out = String::new();
        let mut total = 0;
        for binding in bindings.iter().filter(|binding| binding.enabled()) {
            let item = format!(
                "{}{} {}",
                if total > 0 { &separator } else { "" },
                inline(&self.key, &binding.help_key),
                inline(&self.text, &binding.help_text)
            );
            let columns = width(&item) as i64;
            if let Some(tail) = self.overflow(total, columns) {
                out.push_str(&tail);
                break;
            }
            total += columns;
            out.push_str(&item);
        }
        out
    }

    /// One column per group of bindings.
    pub fn full_view(&self, groups: &[Vec<Binding>]) -> String {
        let separator = inline(&self.separator, FULL_SEPARATOR);
        let mut columns = Vec::new();
        let mut total = 0;
        for group in groups {
            let enabled: Vec<&Binding> = group.iter().filter(|b| b.enabled()).collect();
            if enabled.is_empty() {
                continue;
            }
            let keys: Vec<&str> = enabled.iter().map(|b| b.help_key.as_str()).collect();
            let texts: Vec<&str> = enabled.iter().map(|b| b.help_text.as_str()).collect();
            let column = join_horizontal(
                Position::Start,
                &[
                    if total > 0 { &separator } else { "" },
                    &self.key.render(&keys.join("\n")),
                    " ",
                    &self.text.render(&texts.join("\n")),
                ],
            );
            let size = width(&column) as i64;
            if let Some(tail) = self.overflow(total, size) {
                columns.push(tail);
                break;
            }
            total += size;
            columns.push(column);
        }
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        join_horizontal(Position::Start, &columns)
    }

    /// What to show in place of an item that does not fit. An item that is too
    /// wide still shows when not even the ellipsis fits.
    fn overflow(&self, total: i64, item: i64) -> Option<String> {
        if self.width <= 0 || total + item <= self.width {
            return None;
        }
        let tail = format!(" {}", inline(&self.separator, ELLIPSIS));
        (total + (width(&tail) as i64) < self.width).then_some(tail)
    }
}

fn inline(style: &Style, text: &str) -> String {
    style.clone().inline(true).render(text)
}
