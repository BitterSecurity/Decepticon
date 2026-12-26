//! Keys of the form fields.

use super::FieldPosition;
use crate::internal::ui::tea::Key;
use crate::internal::ui::widget::binding::Binding;

/// Moves between fields. Every field has these.
#[derive(Clone, Debug, Default)]
pub struct Moves {
    pub prev: Binding,
    pub next: Binding,
    pub submit: Binding,
}

impl Moves {
    fn new(next_text: &str) -> Self {
        Moves {
            prev: Binding::new(&["shift+tab"], "shift+tab", "back"),
            next: Binding::new(&["enter", "tab"], "enter", next_text),
            submit: Binding::new(&["enter"], "enter", "submit"),
        }
    }

    pub fn set_position(&mut self, position: FieldPosition) {
        self.prev.set_enabled(!position.is_first);
        self.next.set_enabled(!position.is_last);
        self.submit.set_enabled(position.is_last);
    }
}

/// Keys that move through a list of options and filter it.
#[derive(Clone, Debug, Default)]
pub struct Browse {
    pub up: Binding,
    pub down: Binding,
    pub half_page_up: Binding,
    pub half_page_down: Binding,
    pub goto_top: Binding,
    pub goto_bottom: Binding,
    pub filter: Binding,
    pub set_filter: Binding,
    pub clear_filter: Binding,
}

impl Browse {
    fn new(up: &[&'static str], down: &[&'static str], set_filter: &[&'static str]) -> Self {
        Browse {
            up: Binding::new(up, "↑", "up"),
            down: Binding::new(down, "↓", "down"),
            half_page_up: Binding::new(&["ctrl+u"], "ctrl+u", "½ page up"),
            half_page_down: Binding::new(&["ctrl+d"], "ctrl+d", "½ page down"),
            goto_top: Binding::new(&["home", "g"], "g/home", "go to start"),
            goto_bottom: Binding::new(&["end", "G"], "G/end", "go to end"),
            filter: Binding::new(&["/"], "/", "filter"),
            set_filter: Binding::new(set_filter, "esc", "set filter").disabled(),
            clear_filter: Binding::new(&["esc"], "esc", "clear filter").disabled(),
        }
    }
}

/// What a key does to a list of options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowseAction {
    Filter,
    SetFilter,
    ClearFilter,
    Up,
    Down,
    Top,
    Bottom,
    HalfPageUp,
    HalfPageDown,
}

impl Browse {
    pub fn action(&self, key: &Key) -> Option<BrowseAction> {
        let bindings = [
            (&self.filter, BrowseAction::Filter),
            (&self.set_filter, BrowseAction::SetFilter),
            (&self.clear_filter, BrowseAction::ClearFilter),
            (&self.up, BrowseAction::Up),
            (&self.down, BrowseAction::Down),
            (&self.goto_top, BrowseAction::Top),
            (&self.goto_bottom, BrowseAction::Bottom),
            (&self.half_page_up, BrowseAction::HalfPageUp),
            (&self.half_page_down, BrowseAction::HalfPageDown),
        ];
        let found = bindings.iter().find(|(binding, _)| binding.matches(key));
        found.map(|(_, action)| *action)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConfirmKeys {
    pub moves: Moves,
    pub toggle: Binding,
    pub accept: Binding,
    pub reject: Binding,
}

#[derive(Clone, Debug, Default)]
pub struct SelectKeys {
    pub moves: Moves,
    pub browse: Browse,
}

#[derive(Clone, Debug, Default)]
pub struct MultiSelectKeys {
    pub moves: Moves,
    pub browse: Browse,
    pub toggle: Binding,
    pub select_all: Binding,
    pub select_none: Binding,
}

pub struct KeyMap {
    pub quit: Binding,
    pub input: Moves,
    pub note: Moves,
    pub confirm: ConfirmKeys,
    pub select: SelectKeys,
    pub multi_select: MultiSelectKeys,
}

impl Default for KeyMap {
    fn default() -> Self {
        KeyMap {
            quit: Binding::new(&["ctrl+c"], "", ""),
            input: Moves::new("next"),
            note: Moves::new("next"),
            confirm: ConfirmKeys {
                moves: Moves::new("next"),
                toggle: Binding::new(&["h", "l", "right", "left"], "←/→", "toggle"),
                accept: Binding::new(&["y", "Y"], "y", "Yes"),
                reject: Binding::new(&["n", "N"], "n", "No"),
            },
            select: SelectKeys {
                moves: Moves::new("select"),
                browse: Browse::new(
                    &["up", "k", "ctrl+k", "ctrl+p"],
                    &["down", "j", "ctrl+j", "ctrl+n"],
                    &["esc"],
                ),
            },
            multi_select: MultiSelectKeys {
                moves: Moves::new("confirm"),
                browse: Browse::new(
                    &["up", "k", "ctrl+p"],
                    &["down", "j", "ctrl+n"],
                    &["enter", "esc"],
                ),
                toggle: Binding::new(&["space", "x"], "x", "toggle"),
                select_all: Binding::new(&["ctrl+a"], "ctrl+a", "select all"),
                select_none: Binding::new(&["ctrl+a"], "ctrl+a", "select none").disabled(),
            },
        }
    }
}
