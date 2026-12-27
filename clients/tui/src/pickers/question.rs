//! Answers a question from the agent: one or several options, or free text.

use std::collections::BTreeSet;

use serde_json::Value;

use super::stepped;
use super::text_input::TextInput;
use crate::components::{dim, plain, tinted};
use crate::js;
use crate::terminal::{Key, MouseEvent, MouseKind};
use crate::types::{ActiveQuestion, AskUserOption};
use crate::ui::{BoxNode, Slot, Text, column, row};
use crate::utils::theme::{FOCUS, INFO, MUTED, TEXT};

const OTHER_LABEL: &str = "Other (type your answer)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionAction {
    /// A label, the typed text, or a list of labels.
    Answer(Value),
    Cancel,
}

pub struct QuestionPicker {
    question: ActiveQuestion,
    cursor: usize,
    checked: BTreeSet<usize>,
    /// Open while the user types another answer.
    other: Option<TextInput>,
    list: Slot,
    confirm: Slot,
}

fn page_size(rows: usize) -> usize {
    rows.saturating_sub(17).clamp(2, 6)
}

impl QuestionPicker {
    pub fn new(question: ActiveQuestion) -> Self {
        Self {
            question,
            cursor: 0,
            checked: BTreeSet::new(),
            other: None,
            list: Slot::default(),
            confirm: Slot::default(),
        }
    }

    pub fn question(&self) -> &ActiveQuestion {
        &self.question
    }

    /// Options and the entry for another answer.
    fn total(&self) -> usize {
        self.question.options.len() + usize::from(self.question.allow_other)
    }

    fn is_other(&self, index: usize) -> bool {
        self.question.allow_other && index == self.question.options.len()
    }

    fn offset(&self, rows: usize) -> usize {
        (self.cursor + 1).saturating_sub(page_size(rows))
    }

    fn label(&self, index: usize) -> Option<QuestionAction> {
        let label = &self.question.options.get(index)?.label;
        (!label.is_empty()).then(|| QuestionAction::Answer(label.as_str().into()))
    }

    fn toggle(&mut self, index: usize) {
        if !self.checked.remove(&index) {
            self.checked.insert(index);
        }
    }

    /// Number keys and clicks: open, tick or answer with an entry.
    fn activate(&mut self, index: usize) -> Option<QuestionAction> {
        if self.is_other(index) {
            self.cursor = index;
            self.other = Some(TextInput::default());
        } else if self.question.multi_select {
            self.cursor = index;
            self.toggle(index);
        } else {
            return self.label(index);
        }
        None
    }

    /// All ticked labels; nothing without at least one.
    fn answer_checked(&self) -> Option<QuestionAction> {
        let options = &self.question.options;
        let labels = self.checked.iter().filter_map(|index| options.get(*index));
        let labels: Vec<&str> = labels
            .map(|option| option.label.as_str())
            .filter(|label| !label.is_empty())
            .collect();
        (!labels.is_empty()).then(|| QuestionAction::Answer(labels.into()))
    }

    pub fn key(&mut self, input: &str, key: Key) -> Option<QuestionAction> {
        if self.other.is_some() {
            return self.typing(input, key);
        }
        let total = self.total();
        if key.escape {
            return Some(QuestionAction::Cancel);
        }
        if total == 0 {
            return None;
        }
        if key.up {
            self.cursor = (self.cursor + total - 1) % total;
            return None;
        }
        if key.down {
            self.cursor = (self.cursor + 1) % total;
            return None;
        }
        if let Some(index) = entry_number(input, total) {
            return self.activate(index);
        }
        let other = self.is_other(self.cursor);
        if key.enter {
            if other {
                self.other = Some(TextInput::default());
                return None;
            }
            return if self.question.multi_select {
                self.answer_checked()
            } else {
                self.label(self.cursor)
            };
        }
        if self.question.multi_select && input == " " && !other {
            self.toggle(self.cursor);
        }
        None
    }

    fn typing(&mut self, input: &str, key: Key) -> Option<QuestionAction> {
        if key.escape {
            self.other = None;
            return None;
        }
        let value = self.other.as_mut()?.key(input, key)?;
        let answer = js::trim(&value);
        if answer.is_empty() {
            self.other = None;
            return None;
        }
        Some(QuestionAction::Answer(answer.into()))
    }

    pub fn mouse(&mut self, event: &MouseEvent, rows: usize) -> Option<QuestionAction> {
        if self.other.is_some() {
            return None;
        }
        if let Some((_, y)) = event.inside(&self.list) {
            let total = self.total();
            if event.kind == MouseKind::Wheel {
                self.cursor = stepped(self.cursor, event, total);
            } else if event.is_click() {
                let index = self.offset(rows) + usize::try_from(y).unwrap_or(0);
                if index >= total {
                    return None;
                }
                self.cursor = index;
                return self.activate(index);
            }
        }
        let confirmed =
            self.question.multi_select && event.is_click() && event.inside(&self.confirm).is_some();
        confirmed.then(|| self.answer_checked()).flatten()
    }

    fn option_node(&self, index: usize, option: &AskUserOption) -> BoxNode {
        let focused = index == self.cursor && self.other.is_none();
        let marker = if focused { "▸ " } else { "  " };
        let ticked = self.checked.contains(&index);
        let checkbox = match (self.question.multi_select, ticked) {
            (false, _) => "",
            (true, true) => "[x] ",
            (true, false) => "[ ] ",
        };
        let color = if focused { FOCUS } else { TEXT };
        let label = format!("{marker}{checkbox}{}. {}", index + 1, option.label);
        let description = (!option.description.is_empty())
            .then(|| tinted(format!("  — {}", option.description), MUTED).truncate());
        row()
            .child(tinted(label, color).truncate())
            .children(description)
    }

    fn list_node(&self, rows: usize) -> BoxNode {
        let options = &self.question.options;
        let (offset, page) = (self.offset(rows), page_size(rows));
        let shown = options.iter().enumerate().skip(offset).take(page);
        let has_other = self.question.allow_other && options.len() < offset + page;
        let other = has_other.then(|| {
            let focused = self.is_other(self.cursor) && self.other.is_none();
            let marker = if focused { "▸ " } else { "  " };
            let label = format!("{marker}{}. {OTHER_LABEL}", options.len() + 1);
            row().child(tinted(label, if focused { INFO } else { TEXT }))
        });
        column()
            .slot(&self.list)
            .margin_top(1)
            .margin_left(2)
            .children(shown.map(|(index, option)| self.option_node(index, option)))
            .children(other)
    }

    fn confirm_node(&self) -> Option<BoxNode> {
        if !self.question.multi_select || self.other.is_some() {
            return None;
        }
        let count = self.checked.len();
        let color = if count > 0 { FOCUS } else { MUTED };
        let text = tinted(format!("[ Submit {count} selected ]"), color).bold();
        Some(row().slot(&self.confirm).margin_left(2).child(text))
    }

    pub fn node(&self, columns: usize, rows: usize) -> BoxNode {
        let rule = || dim("─".repeat(columns));
        let title = row()
            .child(tinted(format!("[{}] ", self.question.header), INFO).bold())
            .child(plain(&*self.question.question));
        let other = self.other.as_ref().map(|input| {
            column()
                .margin_top(1)
                .margin_left(2)
                .child(dim("  enter: submit  esc: back"))
                .child(row().child(plain("› ")).child(input.node()))
        });
        column()
            .margin_top(1)
            .child(rule())
            .child(title)
            .child(self.list_node(rows))
            .children(self.confirm_node())
            .children(other)
            .child(rule())
            .child(self.hint())
    }

    fn hint(&self) -> Text {
        dim(if self.other.is_some() {
            "  enter: submit  esc: back to options"
        } else if self.question.multi_select {
            "  ↑/↓: move  space: toggle  enter: submit selected  esc: cancel"
        } else {
            "  ↑/↓: move  enter: select  esc: cancel"
        })
    }
}

/// The entry a typed number names.
fn entry_number(input: &str, total: usize) -> Option<usize> {
    let number = js::to_number(input);
    let known = number.fract() == 0.0 && number >= 1.0 && number <= total as f64;
    known.then(|| number as usize - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker() -> QuestionPicker {
        let option = |label: &str| AskUserOption {
            label: label.into(),
            ..Default::default()
        };
        QuestionPicker::new(ActiveQuestion {
            source_id: "q-1".into(),
            question: "Pick one".into(),
            header: "Q".into(),
            options: ["alpha", "beta", "gamma"].map(option).into(),
            multi_select: false,
            allow_other: true,
        })
    }

    #[test]
    fn answers_with_an_option_by_its_number() {
        let answer = picker().key("2", Key::default());
        assert_eq!(answer, Some(QuestionAction::Answer("beta".into())));
    }

    #[test]
    fn opens_the_text_field_by_its_number() {
        let mut picker = picker();
        assert_eq!(picker.key("4", Key::default()), None);
        assert!(picker.other.is_some());
    }

    #[test]
    fn ignores_numbers_past_the_last_entry() {
        let mut picker = picker();
        assert_eq!(picker.key("9", Key::default()), None);
        assert!(picker.other.is_none());
    }
}
