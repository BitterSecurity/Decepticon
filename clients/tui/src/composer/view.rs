//! Draws the prompt and maps clicks back to it.

use super::Composer;
use super::completion::Completion;
use super::cursor::next_grapheme;
use super::pointer::{cursor_at_cell, draft_view};
use crate::components::{dim, plain, tinted};
use crate::js;
use crate::terminal::{MouseEvent, MouseKind};
use crate::ui::{Border, BoxNode, Text, column, row};
use crate::utils::keyboard_help::KEYBOARD_HELP;
use crate::utils::theme::{BORDER, FOCUS, MUTED, SURFACE, WARNING};

const MENU_ROWS: usize = 6;

/// The text area without border, padding and marker.
fn text_columns(columns: usize) -> usize {
    columns.saturating_sub(6).max(1)
}

fn menu_line(choice: &Completion, selected: bool) -> Text {
    let marker = if selected { "› " } else { "  " };
    let hint = choice.hint.map(|hint| format!(" [{hint}]"));
    let hint = hint.unwrap_or_default();
    let line = format!("{marker}{} — {}{hint}", choice.value, choice.description);
    tinted(line, if selected { FOCUS } else { MUTED })
        .when(selected, |text| text.bold())
        .truncate()
}

impl Composer {
    /// `waiting` is the first queued message while a run is active.
    pub fn node(&self, columns: usize, waiting: Option<&str>) -> BoxNode {
        let view = draft_view(
            self.draft.text(),
            self.draft.cursor(),
            text_columns(columns),
        );
        let (before, after) = view.text.split_at(view.cursor.min(view.text.len()));
        let glyph = &after[..next_grapheme(after, 0)];
        // A newline keeps its place after the cursor block.
        let (shown, rest) = match glyph {
            "" | "\n" => (" ", after),
            glyph => (glyph, &after[glyph.len()..]),
        };
        let text = plain(before).span(plain(shown).inverse()).span(rest);
        let input = row()
            .border(Border::Round, BORDER)
            .background(SURFACE)
            .padding_x(1)
            .slot(&self.input_box)
            .child(tinted("› ", FOCUS))
            .child(text);
        let size = (view.rows > 3).then(|| {
            let characters = js::len(self.draft.text());
            let rows = view.rows;
            dim(format!(
                "{rows} display rows · {characters} characters · Ctrl+G opens editor"
            ))
        });
        let help = if self.help { &KEYBOARD_HELP[..] } else { &[] };
        let error = &self.draft.error;
        let error = (!error.is_empty()).then(|| tinted(format!("Composer: {error}"), WARNING));
        column()
            .margin_top(1)
            .children(waiting.map(|message| dim(format!("Queued: {message}"))))
            .child(input)
            .children(size)
            .children(self.search_line())
            .child(self.menu_node())
            .children(help.iter().map(|line| dim(*line)))
            .children(error)
    }

    fn search_line(&self) -> Option<Text> {
        let search = self.search.as_ref()?;
        let matches = self.matches();
        let found = matches
            .get(search.index)
            .map_or("No match", |entry| entry.as_str());
        Some(plain(format!("History search: {} · {found}", search.query)))
    }

    fn menu_start(&self) -> usize {
        self.selected.saturating_sub(MENU_ROWS - 1)
    }

    fn menu_node(&self) -> BoxNode {
        let choices = self.choices();
        let shown = choices.iter().enumerate().skip(self.menu_start());
        let lines = shown
            .take(MENU_ROWS)
            .map(|(index, choice)| menu_line(choice, index == self.selected));
        column().slot(&self.menu_box).children(lines)
    }

    /// Move the cursor, or use the menu.
    pub fn mouse(&mut self, event: &MouseEvent, columns: usize) {
        self.change(|composer| {
            let pressed = event.is_click();
            if let Some((x, y)) = event.inside(&composer.input_box)
                && pressed
                && y >= 1
            {
                composer.place_cursor(x - 4, y - 1, text_columns(columns));
            }
            if let Some((_, y)) = event.inside(&composer.menu_box) {
                composer.menu_mouse(event, y, pressed);
            }
        });
    }

    fn place_cursor(&mut self, x: i32, y: i32, columns: usize) {
        let view = draft_view(self.draft.text(), self.draft.cursor(), columns);
        let target = cursor_at_cell(view.text, columns, x, y);
        let offset = self.draft.cursor() - view.cursor;
        self.draft.move_to(offset + target);
    }

    fn menu_mouse(&mut self, event: &MouseEvent, y: i32, pressed: bool) {
        let choices = self.choices();
        let Some(last) = choices.len().checked_sub(1) else {
            return;
        };
        if event.kind == MouseKind::Wheel {
            self.selected = if event.delta < 0 {
                self.selected.saturating_sub(1)
            } else {
                (self.selected + 1).min(last)
            };
        } else if pressed {
            let row = usize::try_from(y).unwrap_or(0);
            if let Some(choice) = choices.get(self.menu_start() + row) {
                self.draft.replace(choice.accepted());
            }
        }
    }
}
