//! A paged list of entries with a title line and a description line each.

use super::binding::Binding;
use super::help::Help;
use crate::internal::ui::ansi::{string_width, truncate};
use crate::internal::ui::style::{Border, Position, Style, height, join_vertical};
use crate::internal::ui::tea::{Cmd, Msg};

/// Two lines of text and one blank line.
const ROWS_PER_ITEM: usize = 3;
const ELLIPSIS: &str = "…";
/// Columns kept free next to the title for a progress indicator.
const INDICATOR_WIDTH: i64 = 1;

pub trait Item {
    fn title(&self) -> String;
    fn description(&self) -> String;
}

#[derive(Clone, Debug)]
pub struct ListStyles {
    pub title_bar: Style,
    pub title: Style,
    pub normal_title: Style,
    pub normal_description: Style,
    pub selected_title: Style,
    pub selected_description: Style,
}

impl Default for ListStyles {
    fn default() -> Self {
        let normal = Style::new().foreground("#dddddd").padding_left(2);
        let selected = Style::new()
            .border_style(Border::NORMAL)
            .border_sides([false, false, false, true])
            .border_foreground("#AD58B4")
            .foreground("#EE6FF8")
            .padding_left(1);
        ListStyles {
            title_bar: Style::new().padding_bottom(1).padding_left(2),
            title: Style::new()
                .background("62")
                .foreground("230")
                .padding(0, 1),
            normal_description: normal.clone().foreground("#777777"),
            normal_title: normal,
            selected_description: selected.clone().foreground("#AD58B4"),
            selected_title: selected,
        }
    }
}

struct KeyMap {
    up: Binding,
    down: Binding,
    next_page: Binding,
    prev_page: Binding,
    start: Binding,
    end: Binding,
    more_help: Binding,
    close_help: Binding,
    quit: Binding,
}

impl Default for KeyMap {
    fn default() -> Self {
        KeyMap {
            up: Binding::new(&["up", "k"], "↑/k", "up"),
            down: Binding::new(&["down", "j"], "↓/j", "down"),
            prev_page: Binding::new(&["left", "h", "pgup", "b", "u"], "←/h/pgup", "prev page"),
            next_page: Binding::new(&["right", "l", "pgdown", "f", "d"], "→/l/pgdn", "next page"),
            start: Binding::new(&["home", "g"], "g/home", "go to start"),
            end: Binding::new(&["end", "G"], "G/end", "go to end"),
            more_help: Binding::new(&["?"], "?", "more"),
            close_help: Binding::new(&["?"], "?", "close help"),
            quit: Binding::new(&["q", "esc"], "q", "quit"),
        }
    }
}

pub struct List<T> {
    pub title: String,
    pub styles: ListStyles,
    items: Vec<T>,
    extra_keys: Vec<Binding>,
    keys: KeyMap,
    help: Help,
    width: i64,
    height: i64,
    page: usize,
    per_page: usize,
    pages: usize,
    /// Position on the current page.
    cursor: usize,
}

impl<T: Item> List<T> {
    /// `extra_keys` appear in the help next to the list's own keys.
    pub fn new(title: &str, items: Vec<T>, extra_keys: Vec<Binding>) -> Self {
        let mut list = List {
            title: title.to_string(),
            styles: ListStyles::default(),
            items,
            extra_keys,
            keys: KeyMap::default(),
            help: Help::default(),
            width: 0,
            height: 0,
            page: 0,
            per_page: 1,
            pages: 1,
            cursor: 0,
        };
        list.update_pages();
        list.update_keys();
        list
    }

    pub fn items(&self) -> &[T] {
        &self.items
    }

    pub fn set_items(&mut self, items: Vec<T>) {
        self.items = items;
        self.update_pages();
        self.update_keys();
    }

    pub fn set_size(&mut self, width: i64, height: i64) {
        self.width = width;
        self.height = height;
        self.help.width = width;
        self.update_pages();
        self.update_keys();
    }

    pub fn index(&self) -> usize {
        self.page * self.per_page + self.cursor
    }

    pub fn page(&self) -> usize {
        self.page
    }

    pub fn per_page(&self) -> usize {
        self.per_page
    }

    pub fn select(&mut self, index: usize) {
        self.page = index / self.per_page;
        self.cursor = index % self.per_page;
    }

    pub fn selected_item(&self) -> Option<&T> {
        self.items.get(self.index())
    }

    /// Rows above the first entry.
    pub fn title_height(&self) -> usize {
        let title = self.styles.title.render(&self.title);
        height(&self.styles.title_bar.render(&title))
    }

    fn update_keys(&mut self) {
        let has_items = !self.items.is_empty();
        let has_pages = self.pages > 1;
        let keys = &mut self.keys;
        for binding in [&mut keys.up, &mut keys.down, &mut keys.start, &mut keys.end] {
            binding.set_enabled(has_items);
        }
        for binding in [&mut keys.next_page, &mut keys.prev_page] {
            binding.set_enabled(has_pages);
        }
        let groups = self.full_help();
        let enabled = groups.iter().flatten().filter(|b| b.enabled()).count();
        let show = self.help.show_all || enabled > 1;
        self.keys.more_help.set_enabled(show);
        self.keys.close_help.set_enabled(show);
    }

    fn update_pages(&mut self) {
        let index = self.index();
        let used = height(&self.title_view())
            + height(&self.pagination_view())
            + height(&self.help_view());
        let free = self.height - used as i64;
        self.per_page = usize::try_from(free / ROWS_PER_ITEM as i64)
            .unwrap_or(0)
            .max(1);
        self.pages = self.items.len().max(1).div_ceil(self.per_page);
        self.select(index);
        self.page = self.page.min(self.pages - 1);
    }

    pub fn update(&mut self, msg: &Msg) -> Cmd {
        let Msg::Key(key) = msg else {
            self.cursor = self.cursor.min(self.last_cursor());
            return Cmd::None;
        };
        let keys = &self.keys;
        if key.name() == "ctrl+c" || keys.quit.matches(key) {
            return Cmd::quit();
        }
        if keys.up.matches(key) {
            self.cursor_up();
        } else if keys.down.matches(key) {
            self.cursor_down();
        } else if keys.prev_page.matches(key) {
            self.page = self.page.saturating_sub(1);
        } else if keys.next_page.matches(key) {
            self.page = (self.page + 1).min(self.pages - 1);
        } else if keys.start.matches(key) {
            self.select(0);
        } else if keys.end.matches(key) {
            self.page = self.pages - 1;
            self.cursor = self.last_cursor();
        } else if keys.more_help.matches(key) {
            self.help.show_all = !self.help.show_all;
            self.update_pages();
        }
        self.cursor = self.cursor.min(self.last_cursor());
        Cmd::None
    }

    fn page_items(&self) -> &[T] {
        let start = (self.page * self.per_page).min(self.items.len());
        let end = (start + self.per_page).min(self.items.len());
        &self.items[start..end]
    }

    fn last_cursor(&self) -> usize {
        self.page_items().len().saturating_sub(1)
    }

    fn cursor_up(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        } else if self.page > 0 {
            self.page -= 1;
            self.cursor = self.last_cursor();
        }
    }

    fn cursor_down(&mut self) {
        if self.cursor < self.last_cursor() {
            self.cursor += 1;
        } else if self.page < self.pages - 1 {
            self.page += 1;
            self.cursor = 0;
        }
    }

    pub fn view(&self) -> String {
        let title = self.title_view();
        let pagination = self.pagination_view();
        let help = self.help_view();
        let used = height(&title) + height(&pagination) + height(&help);
        let content = Style::new()
            .height(self.height - used as i64)
            .render(&self.items_view());
        join_vertical(Position::Start, &[&title, &content, &pagination, &help])
    }

    fn title_view(&self) -> String {
        let title = format!("{}  ", self.styles.title.render(&self.title));
        let columns = usize::try_from(self.width - INDICATOR_WIDTH).unwrap_or(0);
        let title = match self.width {
            // Go cuts even the ellipsis when there is no room for it.
            ..1 => String::new(),
            _ => truncate(&title, columns, ELLIPSIS),
        };
        if title.is_empty() {
            return title;
        }
        self.styles.title_bar.render(&title)
    }

    fn pagination_view(&self) -> String {
        if self.pages < 2 {
            return String::new();
        }
        let dot = |color| Style::new().foreground(color).set_string("•").to_string();
        let (active, inactive) = (dot("#979797"), dot("#3C3C3C"));
        let mut pages: String = (0..self.pages)
            .map(|page| match page == self.page {
                true => active.as_str(),
                false => inactive.as_str(),
            })
            .collect();
        if string_width(&pages) as i64 > self.width {
            let numbers = format!("{}/{}", self.page + 1, self.pages);
            pages = Style::new().foreground("#5C5C5C").render(&numbers);
        }
        Style::new().padding_left(2).render(&pages)
    }

    fn items_view(&self) -> String {
        if self.items.is_empty() {
            return Style::new().foreground("#626262").render("No items.");
        }
        let shown = self.page_items();
        let mut out: Vec<String> = shown
            .iter()
            .enumerate()
            .map(|(position, item)| self.item_view(item, position == self.cursor))
            .collect();
        let missing = self.per_page - shown.len();
        if let Some(last) = out.last_mut() {
            last.push_str(&"\n".repeat(missing * ROWS_PER_ITEM));
        }
        out.join("\n\n")
    }

    fn item_view(&self, item: &T, selected: bool) -> String {
        if self.width <= 0 {
            return String::new();
        }
        let styles = &self.styles;
        let columns = usize::try_from(self.width - 2).unwrap_or(0);
        let title = truncate(&item.title(), columns, ELLIPSIS);
        let description = item.description();
        let first_line = description.split('\n').next().unwrap_or_default();
        let description = truncate(first_line, columns, ELLIPSIS);
        let (title_style, description_style) = match selected {
            true => (&styles.selected_title, &styles.selected_description),
            false => (&styles.normal_title, &styles.normal_description),
        };
        format!(
            "{}\n{}",
            title_style.render(&title),
            description_style.render(&description)
        )
    }

    fn short_help(&self) -> Vec<Binding> {
        let mut bindings = vec![self.keys.up.clone(), self.keys.down.clone()];
        bindings.extend(self.extra_keys.iter().cloned());
        bindings.extend([self.keys.quit.clone(), self.keys.more_help.clone()]);
        bindings
    }

    fn full_help(&self) -> Vec<Vec<Binding>> {
        let keys = &self.keys;
        let movement = [
            &keys.up,
            &keys.down,
            &keys.next_page,
            &keys.prev_page,
            &keys.start,
            &keys.end,
        ];
        vec![
            movement.into_iter().cloned().collect(),
            self.extra_keys.clone(),
            vec![keys.quit.clone(), keys.close_help.clone()],
        ]
    }

    fn help_view(&self) -> String {
        let help = if self.help.show_all {
            self.help.full_view(&self.full_help())
        } else {
            self.help.short_view(&self.short_help())
        };
        Style::new().padding_top(1).padding_left(2).render(&help)
    }
}
