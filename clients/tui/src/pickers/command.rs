//! The searchable list that commands open.

use std::rc::Rc;

use super::stepped;
use crate::commands::types::{Picker, PickerOption};
use crate::components::tinted;
use crate::terminal::{Key, MouseEvent, MouseKind};
use crate::ui::{BoxNode, Slot, column};
use crate::utils::theme::{FOCUS, MUTED, RAISED, TEXT};

const MAX_ROWS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    Close,
    /// Close and run the picker's action with this value.
    Choose(String),
}

pub struct CommandPicker {
    request: Rc<Picker>,
    query: String,
    selected: usize,
    root: Slot,
    entries: [Slot; MAX_ROWS],
}

fn page_size(rows: usize) -> usize {
    (rows.saturating_sub(14) / 2).clamp(2, MAX_ROWS)
}

impl CommandPicker {
    pub fn new(request: Rc<Picker>) -> Self {
        Self {
            request,
            query: String::new(),
            selected: 0,
            root: Slot::default(),
            entries: Default::default(),
        }
    }

    pub fn request(&self) -> &Rc<Picker> {
        &self.request
    }

    fn options(&self) -> Vec<&PickerOption> {
        let query = self.query.to_lowercase();
        let matches = |option: &&PickerOption| {
            let description = option.description.as_deref().unwrap_or_default();
            let text = format!("{} {description}", option.label);
            text.to_lowercase().contains(&query)
        };
        self.request.options.iter().filter(matches).collect()
    }

    fn choose(&self, index: usize) -> Option<PickerAction> {
        let options = self.options();
        let option = options.get(index)?;
        Some(PickerAction::Choose(option.value.clone()))
    }

    pub fn key(&mut self, input: &str, key: Key, rows: usize) -> Option<PickerAction> {
        let last = self.options().len().saturating_sub(1);
        let page = page_size(rows);
        if key.escape {
            return Some(PickerAction::Close);
        } else if key.up {
            self.selected = self.selected.saturating_sub(1);
        } else if key.down {
            self.selected = (self.selected + 1).min(last);
        } else if key.page_up {
            self.selected = self.selected.saturating_sub(page);
        } else if key.page_down {
            self.selected = (self.selected + page).min(last);
        } else if key.enter {
            return self.choose(self.selected);
        } else if key.backspace || key.delete {
            self.query.pop();
            self.selected = 0;
        } else if !input.is_empty() && !key.ctrl && !key.meta {
            self.query.push_str(input);
            self.selected = 0;
        }
        None
    }

    pub fn mouse(&mut self, event: &MouseEvent, rows: usize) -> Option<PickerAction> {
        let options = self.options().len();
        let offset = self.offset(rows);
        if event.kind == MouseKind::Wheel && event.inside(&self.root).is_some() {
            self.selected = stepped(self.selected, event, options);
        }
        let shown = options.saturating_sub(offset).min(page_size(rows));
        let clicked = self.entries[..shown]
            .iter()
            .position(|entry| event.is_click() && event.inside(entry).is_some());
        self.choose(offset + clicked?)
    }

    fn offset(&self, rows: usize) -> usize {
        (self.selected + 1).saturating_sub(page_size(rows))
    }

    pub fn node(&self, rows: usize) -> BoxNode {
        let options = self.options();
        let query = match self.query.as_str() {
            "" => "type to filter",
            query => query,
        };
        let offset = self.offset(rows);
        let shown = options.iter().enumerate().skip(offset);
        let entries = shown
            .zip(&self.entries[..page_size(rows)])
            .map(|((index, option), slot)| entry(option, index == self.selected).slot(slot));
        let position = match options.len() {
            0 => String::new(),
            count => format!("{}/{count} · ", self.selected + 1),
        };
        let hint = format!("{position}↑/↓ or wheel · Enter / click select · Esc back");
        column()
            .margin_top(1)
            .slot(&self.root)
            .child(tinted(&*self.request.title, FOCUS).bold().truncate())
            .child(tinted(format!("Search: {query}"), MUTED))
            .children(entries)
            .children(
                options
                    .is_empty()
                    .then(|| tinted("No matching entries.", MUTED)),
            )
            .child(tinted(hint, MUTED))
    }
}

fn entry(option: &PickerOption, selected: bool) -> BoxNode {
    let marker = if selected { "› " } else { "  " };
    let color = if selected { FOCUS } else { TEXT };
    let description = match option.description.as_deref() {
        None | Some("") => " ",
        Some(description) => description,
    };
    let mut node = column();
    node.background = selected.then_some(RAISED);
    node.child(
        tinted(format!("{marker}{}", option.label), color)
            .when(selected, |text| text.bold())
            .truncate(),
    )
    .child(tinted(format!("  {description}"), MUTED).truncate())
}
