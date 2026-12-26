//! The list of engagements to open, create or delete, by keyboard or mouse.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use super::workspace::{EngagementEntry, scan_engagements};
use super::{ScopeSummary, engagement_dir};
use crate::internal::platform::go::getenv;
use crate::internal::ui::style::{Border, Position, Style, height, join_vertical};
use crate::internal::ui::tea::{Cmd, Key, Model, MouseButton, Msg, View};
use crate::internal::ui::widget::binding::Binding;
use crate::internal::ui::widget::list::{Item, List};
use crate::internal::ui::{
    BOLD, COLOR_FOCUS, COLOR_MUTED, COLOR_RAISED, COLOR_TEXT, DIM, disable_mouse,
};

/// Two lines of text and a blank one for each entry.
const ROWS_PER_ITEM: usize = 3;
const TEXT_ROWS: usize = 2;

static CONFIRM_BOX: LazyLock<Style> = LazyLock::new(|| {
    Style::new()
        .padding(0, 1)
        .border_style(Border::ROUNDED)
        .border_foreground(COLOR_TEXT)
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PickerItem {
    New,
    /// Without an enforced scope.
    InProgress {
        slug: String,
    },
    Ready {
        slug: String,
        started: bool,
        scope: ScopeSummary,
    },
}

impl PickerItem {
    pub fn slug(&self) -> Option<&str> {
        match self {
            Self::New => None,
            Self::InProgress { slug } | Self::Ready { slug, .. } => Some(slug),
        }
    }
}

impl Item for PickerItem {
    fn title(&self) -> String {
        match self {
            Self::New => "[+] New engagement".to_owned(),
            Self::InProgress { slug } => format!("{slug}  (in progress)"),
            Self::Ready {
                slug,
                started: false,
                ..
            } => format!("{slug}  (draft — scope editable)"),
            Self::Ready { slug, .. } => format!("{slug}  (locked)"),
        }
    }

    fn description(&self) -> String {
        match self {
            Self::New => "Create a new engagement workspace".to_owned(),
            Self::InProgress { .. } => {
                "No enforced scope: create with targets or import plan/roe.json".to_owned()
            }
            Self::Ready { started, scope, .. } => {
                let state = if *started {
                    "locked — scope immutable (new engagement for a different scope)"
                } else {
                    "draft — edit scope before starting"
                };
                let ScopeSummary {
                    in_count,
                    deny_count,
                    target,
                    ..
                } = scope;
                format!(
                    "Red ready · {in_count} in scope · {deny_count} denied · {target} · {state}"
                )
            }
        }
    }
}

fn build_items(entries: Vec<EngagementEntry>) -> Vec<PickerItem> {
    let item = |entry: EngagementEntry| match entry.ready {
        false => PickerItem::InProgress { slug: entry.slug },
        true => PickerItem::Ready {
            slug: entry.slug,
            started: entry.started,
            scope: entry.scope,
        },
    };
    let entries = entries.into_iter().map(item);
    std::iter::once(PickerItem::New).chain(entries).collect()
}

/// How the picker ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Outcome {
    #[default]
    Pending,
    Picked(PickerItem),
    Quit,
}

pub(super) struct Picker {
    home: PathBuf,
    pub(super) list: List<PickerItem>,
    quit: Binding,
    delete: Binding,
    /// The last reported terminal size.
    size: (i64, i64),
    /// The engagement whose deletion waits for a confirmation.
    pub(super) delete_target: Option<String>,
    pub(super) outcome: Outcome,
}

impl Picker {
    pub fn new(home: &Path, entries: Vec<EngagementEntry>) -> Self {
        let title = format!("Decepticon · engagements ({})", entries.len());
        let delete = Binding::new(&["d"], "d", "delete");
        let mut list = List::new(&title, build_items(entries), vec![delete.clone()]);
        let styles = &mut list.styles;
        let selected = |style: &Style, color| {
            style
                .clone()
                .foreground(color)
                .border_foreground(COLOR_FOCUS)
                .background(COLOR_RAISED)
        };
        styles.selected_title = selected(&styles.selected_title, COLOR_FOCUS);
        styles.selected_description = selected(&styles.selected_description, COLOR_TEXT);
        styles.normal_title = styles.normal_title.clone().foreground(COLOR_TEXT);
        styles.normal_description = styles.normal_description.clone().foreground(COLOR_MUTED);
        styles.title = Style::new().bold(true).foreground(COLOR_TEXT);
        Self {
            home: home.to_owned(),
            list,
            // The list's own help already shows this key.
            quit: Binding::new(&["q", "ctrl+c"], "", ""),
            delete,
            size: (0, 0),
            delete_target: None,
            outcome: Outcome::Pending,
        }
    }

    /// Leaves room for the confirmation, whose text wraps on narrow terminals.
    fn resize_list(&mut self) {
        let (width, rows) = self.size;
        if width == 0 || rows == 0 {
            return;
        }
        let overlay = self.confirmation().map_or(0, |text| height(&text) + 1);
        let free = rows - 2 - i64::try_from(overlay).unwrap_or(i64::MAX);
        self.list.set_size(width, free.max(1));
    }

    fn confirmation(&self) -> Option<String> {
        let slug = self.delete_target.as_ref()?;
        let question = BOLD.render(&format!("Permanently delete '{slug}'?"));
        let what = format!("Removes ~/.decepticon/workspace/{slug}/ and all contents.");
        let keys = DIM.render("Press [y] to confirm, [n] / [esc] to cancel.");
        let lines = [&*question, &DIM.render(&what), &keys];
        Some(CONFIRM_BOX.render(&join_vertical(Position::Start, &lines)))
    }

    /// The wheel moves by one entry and stops at both ends.
    fn wheel(&mut self, down: bool) {
        let index = self.list.index();
        let last = self.list.items().len().saturating_sub(1);
        self.list.select(match down {
            true => (index + 1).min(last),
            false => index.saturating_sub(1),
        });
    }

    /// A click only selects; Enter opens.
    fn click(&mut self, y: i64) {
        let row = usize::try_from(y).ok();
        let Some(row) = row.and_then(|y| y.checked_sub(self.list.title_height())) else {
            return;
        };
        let index = self.list.page() * self.list.per_page() + row / ROWS_PER_ITEM;
        if index < self.list.items().len() && row % ROWS_PER_ITEM < TEXT_ROWS {
            self.list.select(index);
        }
    }

    fn mouse(&mut self, msg: &Msg) {
        if self.delete_target.is_some() || !mouse_enabled() {
            return;
        }
        match msg {
            Msg::WheelUp => self.wheel(false),
            Msg::WheelDown => self.wheel(true),
            Msg::Click {
                button: MouseButton::Left,
                y,
                ..
            } => self.click(*y),
            _ => {}
        }
    }

    /// Only an answer to the question counts, not even a key that quits.
    fn answer(&mut self, key: &Key, slug: &str) {
        let answer = key.name().to_lowercase();
        if !matches!(answer.as_str(), "y" | "n" | "esc") {
            return;
        }
        self.delete_target = None;
        self.resize_list();
        if answer != "y" {
            return;
        }
        // What could not be removed is still in the new list.
        let _ = std::fs::remove_dir_all(engagement_dir(&self.home, slug));
        let entries = scan_engagements(&self.home).unwrap_or_default();
        self.list.set_items(build_items(entries));
    }

    fn key(&mut self, key: &Key, msg: &Msg) -> Cmd {
        if let Some(slug) = self.delete_target.clone() {
            self.answer(key, &slug);
            return Cmd::None;
        }
        if self.quit.matches(key) {
            self.outcome = Outcome::Quit;
            return Cmd::quit();
        }
        let selected = self.list.selected_item();
        if self.delete.matches(key) {
            let slug = selected.and_then(PickerItem::slug).map(str::to_owned);
            if slug.is_some() {
                self.delete_target = slug;
                self.resize_list();
            }
            return Cmd::None;
        }
        match selected {
            Some(item) if key.name() == "enter" => {
                self.outcome = Outcome::Picked(item.clone());
                Cmd::quit()
            }
            _ => self.list.update(msg),
        }
    }
}

fn mouse_enabled() -> bool {
    !disable_mouse() && getenv("DECEPTICON_MOUSE") != "0"
}

impl Model for &mut Picker {
    fn update(&mut self, msg: &Msg) -> Cmd {
        match msg {
            Msg::WindowSize { width, height } => {
                self.size = (*width, *height);
                self.resize_list();
                Cmd::None
            }
            Msg::WheelUp | Msg::WheelDown | Msg::Click { .. } => {
                self.mouse(msg);
                Cmd::None
            }
            Msg::Key(key) => self.key(key, msg),
            _ => self.list.update(msg),
        }
    }

    fn view(&mut self) -> View {
        if self.outcome != Outcome::Pending {
            return View::default();
        }
        let mut content = self.list.view();
        if let Some(confirmation) = self.confirmation() {
            content.push('\n');
            content.push_str(&confirmation);
        }
        View {
            content,
            alt_screen: true,
            mouse: mouse_enabled(),
            report_focus: false,
        }
    }
}
