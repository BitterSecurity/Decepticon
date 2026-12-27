//! Fields that are shown together.

use std::rc::Rc;

use super::theme::theme_charm;
use super::{Field, FieldPosition, KeyMap, Theme, wrap_words};
use crate::internal::ui::style::height;
use crate::internal::ui::tea::{Cmd, Msg};
use crate::internal::ui::widget::help::Help;
use crate::internal::ui::widget::viewport::Viewport;

const DEFAULT_WIDTH: i64 = 80;
const FIELD_GAP: &str = "\n\n";

pub struct Group {
    pub(super) fields: Vec<Box<dyn Field>>,
    pub(super) active: bool,
    current: usize,
    title: String,
    description: String,
    hide: Option<Box<dyn Fn() -> bool>>,
    width: i64,
    viewport: Viewport,
    help: Help,
    theme: Theme,
}

impl Group {
    /// # Panics
    ///
    /// Panics without any field, because there would be nothing to focus.
    pub fn new(fields: Vec<Box<dyn Field>>) -> Self {
        assert!(!fields.is_empty(), "a group needs a field");
        let mut group = Group {
            fields,
            active: false,
            current: 0,
            title: String::new(),
            description: String::new(),
            hide: None,
            width: DEFAULT_WIDTH,
            viewport: Viewport::default(),
            help: Help::default(),
            theme: Rc::new(theme_charm(false)),
        };
        group.viewport.width = DEFAULT_WIDTH;
        group.viewport.height = group.raw_height();
        group
    }

    pub fn title(mut self, title: &str) -> Self {
        self.title = title.to_string();
        self
    }

    pub fn description(mut self, description: &str) -> Self {
        self.description = description.to_string();
        self
    }

    /// The form passes over the group while `hide` returns true.
    pub fn with_hide_func(mut self, hide: impl Fn() -> bool + 'static) -> Self {
        self.hide = Some(Box::new(hide));
        self
    }

    pub(super) fn hidden(&self) -> bool {
        self.hide.as_ref().is_some_and(|hide| hide())
    }

    pub(super) fn set_theme(&mut self, theme: &Theme) {
        self.theme = Rc::clone(theme);
        for field in &mut self.fields {
            field.set_theme(theme);
        }
    }

    pub(super) fn set_keymap(&mut self, keymap: &KeyMap) {
        for field in &mut self.fields {
            field.set_keymap(keymap);
        }
    }

    pub(super) fn set_width(&mut self, width: i64) {
        self.width = width;
        self.viewport.width = width;
        self.help.width = width;
        for field in &mut self.fields {
            field.set_width(width);
        }
    }

    pub(super) fn set_height(&mut self, total: i64) {
        let available = total - self.title_footer_height();
        self.viewport.height = available;
        for field in &mut self.fields {
            if available < height(&field.view()) as i64 {
                field.set_height(available);
            }
        }
    }

    pub(super) fn update_positions(&mut self, first_group: bool, last_group: bool) {
        let passed_over = |field: &dyn Field| field.skip() && self.fields.len() > 1;
        let count = self.fields.len();
        let first = self.fields.iter().position(|f| !passed_over(f.as_ref()));
        let last = self.fields.iter().rposition(|f| !passed_over(f.as_ref()));
        let (first, last) = (first.unwrap_or(count), last.unwrap_or(0));
        for (index, field) in self.fields.iter_mut().enumerate() {
            field.set_position(FieldPosition {
                is_first: first_group && index == first,
                is_last: last_group && index == last,
                is_only: index == first && index == last,
            });
        }
    }

    pub(super) fn has_errors(&self) -> bool {
        self.fields.iter().any(|field| field.error().is_some())
    }

    pub(super) fn init(&mut self) -> Cmd {
        let mut commands = vec![Cmd::Send(Msg::UpdateField)];
        if self.fields[self.current].skip() {
            if self.on_last() {
                commands.push(self.prev_field());
            } else if self.current == 0 {
                commands.push(self.next_field());
            }
            return Cmd::Batch(commands);
        }
        if self.active {
            commands.push(self.fields[self.current].focus());
        }
        self.build_view();
        Cmd::Batch(commands)
    }

    fn on_last(&self) -> bool {
        self.current == self.fields.len() - 1
    }

    fn next_field(&mut self) -> Cmd {
        self.fields[self.current].blur();
        loop {
            if self.on_last() {
                return Cmd::Send(Msg::NextGroup);
            }
            self.current += 1;
            if !self.fields[self.current].skip() {
                return self.fields[self.current].focus();
            }
        }
    }

    fn prev_field(&mut self) -> Cmd {
        self.fields[self.current].blur();
        loop {
            if self.current == 0 {
                return Cmd::Send(Msg::PrevGroup);
            }
            self.current -= 1;
            if !self.fields[self.current].skip() {
                return self.fields[self.current].focus();
            }
        }
    }

    pub(super) fn update(&mut self, msg: &Msg) -> Cmd {
        let mut commands = Vec::new();
        let typed = matches!(msg, Msg::Key(_) | Msg::Paste(_));
        for (index, field) in self.fields.iter_mut().enumerate() {
            if !typed {
                commands.push(field.update(msg));
            }
            // The focused field gets such messages twice, as in Go.
            if index == self.current {
                commands.push(field.update(msg));
            }
            commands.push(field.update(&Msg::UpdateField));
        }
        match msg {
            Msg::NextField => commands.push(self.next_field()),
            Msg::PrevField => commands.push(self.prev_field()),
            _ => {}
        }
        self.build_view();
        Cmd::Batch(commands)
    }

    /// The fields below each other, and the line where the focused one starts.
    fn content(&mut self) -> (String, i64) {
        let mut content = String::new();
        let mut offset = 0;
        for (index, field) in self.fields.iter_mut().enumerate() {
            if index > 0 {
                content.push_str(FIELD_GAP);
            }
            let view = field.view();
            content.push_str(&view);
            if index == self.current {
                offset = height(&content) - height(&view);
            }
        }
        (content, offset as i64)
    }

    fn build_view(&mut self) {
        let (content, offset) = self.content();
        self.viewport.set_content(&content);
        self.viewport.set_offset(offset);
    }

    fn header(&self) -> String {
        let parts = [
            (&self.title, &self.theme.group_title),
            (&self.description, &self.theme.group_description),
        ];
        let shown = parts.iter().filter(|(text, _)| !text.is_empty());
        let rendered: Vec<String> = shown
            .map(|(text, style)| style.render(&wrap_words(text, self.width)))
            .collect();
        rendered.join("\n")
    }

    fn footer(&mut self) -> String {
        let errors: Vec<String> = self
            .fields
            .iter()
            .filter_map(|field| field.error())
            .map(|error| {
                let message = self.theme.focused.error_message.render(error);
                wrap_words(&message, self.width)
            })
            .collect();
        let text = if errors.is_empty() {
            let bindings = self.fields[self.current].key_binds();
            self.help.short_view(&bindings)
        } else {
            errors.join("\n")
        };
        self.theme.group_base.render(&text)
    }

    fn title_footer_height(&mut self) -> i64 {
        [self.header(), self.footer()]
            .iter()
            .filter(|text| !text.is_empty())
            .map(|text| height(text) as i64)
            .sum()
    }

    /// Lines the group needs to show everything.
    pub(super) fn raw_height(&mut self) -> i64 {
        let (content, _) = self.content();
        height(&content) as i64 + self.title_footer_height()
    }

    pub(super) fn view(&mut self) -> String {
        let mut parts = Vec::new();
        let header = self.header();
        if !header.is_empty() {
            parts.push(header);
        }
        parts.push(self.viewport.view());
        let footer = self.footer();
        if !footer.is_empty() {
            parts.push(String::new());
            parts.push(footer);
        }
        let mut view = parts.join("\n");
        if view.ends_with(' ') {
            view.pop();
        }
        view
    }
}
